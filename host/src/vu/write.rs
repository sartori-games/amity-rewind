//! Writes a plan's code: what each pair computes, on an `Emit`. A block keeps the registers it touches in values and
//! puts back the ones it changed at its end; MAC flags stay the results they come from until an instruction reads them.

use std::mem::offset_of;

use super::abi::{self, FdivEntry, VuRegs};
use super::decode::Fields;
use super::{CARRY, UNIT};
use crate::jit::emit::{Emit, IntOp, LaneOp, Lanes, LongOp, LongTest, Target, VecOp};
use super::pipes::{CLIP_SLOTS, Carry, FLAG_SLOTS};
use super::plan::{Landing, Plan, Step};

mod lower;
mod registers;
mod upper;

/// All four lanes.
const XYZW: u8 = 0b1111;
/// A unit's register file and its general integer registers.
const VFS: usize = 32;
const VIS: usize = 16;

const fn vf_at(reg: usize) -> usize { offset_of!(VuRegs, vf) + reg * 16 }
const fn vi_at(reg: usize) -> usize { offset_of!(VuRegs, vi) + reg * 16 }
const fn flag_at(slot: usize) -> usize { offset_of!(Carry, flags) + slot * 16 }
const fn clip_at(slot: usize) -> usize { offset_of!(Carry, clips) + slot * 4 }

/// What the program counter's wrap and the core's functions add to a plan.
pub struct Unit {
    /// 0 or 1.
    pub number: usize,
    pub move_transfer: unsafe extern "C" fn(),
    pub wait_for_vu1: unsafe extern "C" fn(),
}

/// How a block's ways out are told apart in a function's answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Way {
    /// Before its first pair: the cycles left don't reach its last one.
    Late,
    /// To its `next`, or that of its branch taken.
    Next,
    Fallen,
}

/// How many `Way`s there are.
pub const WAYS: usize = 3;

impl Way {
    pub const ALL: [Way; WAYS] = [Way::Late, Way::Next, Way::Fallen];
    pub fn exit(self, block: usize) -> u32 { (block * WAYS) as u32 + self as u32 }
    pub fn of(exit: u32) -> (usize, Way) {
        let exit = exit as usize;
        (exit / WAYS, Way::ALL[exit % WAYS])
    }
}

/// A register as the block has it.
#[derive(Clone, Copy)]
struct Held<T> {
    value: T,
    /// Not in memory yet.
    dirty: bool,
}

/// A block's values.
struct Block<'a, E: Emit> {
    e: &'a mut E,
    unit: &'a Unit,
    /// `Carry::cycle` where it started.
    cycle: E::Long,
    vf: [Option<Held<E::Vec>>; VFS],
    /// The registers as `Emit::float` takes them, once one was.
    operands: [Option<E::Vec>; VFS],
    acc: Option<Held<E::Vec>>,
    acc_operand: Option<E::Vec>,
    vi: [Option<Held<E::Int>>; VIS],
    /// By the plan's numbers; None for one still in its slot of the carry.
    flags: Vec<Option<E::Vec>>,
    clips: Vec<Option<E::Int>>,
    latest: usize,
    landed: usize,
    latest_clip: usize,
    /// The sticky flags, once one landed.
    sticky: Option<(E::Vec, E::Vec)>,
    /// The divider's status bits, once computed.
    divider: Option<E::Int>,
    clip_landed: Option<E::Int>,
    i: Option<E::Vec>,
    q: Option<E::Vec>,
    /// What a branch reads of the last integer register written, before that.
    old: Option<Held<E::Int>>,
    branch: Option<Decided<E>>,
}

/// What the block's branch settles before its last pair runs.
enum Decided<E: Emit> {
    When(E::Int),
    To(E::Int),
}

/// What an upper half computed, not written yet: the lower half reads the registers as they were.
struct Pending<E: Emit> {
    to: Option<Written>,
    value: E::Vec,
    lanes: u8,
    /// It is a result, so `Emit::float` takes it as it is.
    is_operand: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Written {
    Vf(usize),
    Acc,
}

/// Writes `plan` as block `index`, each of its ways out going to `target(way)`.
pub fn block<E: Emit>(e: &mut E, unit: &Unit, plan: &Plan, index: usize, target: impl Fn(Way) -> Target) {
    e.start_block(index);
    let carry = e.pointer(CARRY);
    let cycle = e.load_long(carry, offset_of!(Carry, cycle));
    let (until, last_start) = (e.number(), e.long(plan.last_start.into()));
    let last = e.long_op(LongOp::Add, cycle, last_start);
    let late = e.long_test(LongTest::AtLeastUnsigned, last, until);
    e.leave_when(late, Way::Late.exit(index));
    let p = &plan.key.pipes;
    let mut b = Block {
        e,
        unit,
        cycle,
        vf: [None; VFS],
        operands: [None; VFS],
        acc: None,
        acc_operand: None,
        vi: [None; VIS],
        flags: vec![None; usize::from(p.latest) + 1],
        clips: vec![None; usize::from(p.latest_clip) + 1],
        latest: p.latest.into(),
        landed: p.landed.into(),
        latest_clip: p.latest_clip.into(),
        sticky: None,
        divider: None,
        clip_landed: None,
        i: None,
        q: None,
        old: None,
        branch: None,
    };
    for step in &plan.steps {
        b.step(step);
    }
    b.finish(plan);
    match b.branch.take() {
        None => b.e.go(target(Way::Next)),
        Some(Decided::When(taken)) => b.e.go_either(taken, target(Way::Next), target(Way::Fallen)),
        Some(Decided::To(pc)) => {
            let carry = b.e.pointer(CARRY);
            b.e.store_word(carry, offset_of!(Carry, pc), pc);
            b.e.go(target(Way::Next));
        }
    }
}

impl<E: Emit> Block<'_, E> {
    fn step(&mut self, step: &Step) {
        for landing in &step.lands {
            self.land(*landing);
        }
        let upper = self.upper(step.upper, Fields(step.upper_code));
        if let Some(op) = step.lower {
            self.lower(op, step);
        }
        if let Some(pending) = upper {
            self.commit(pending);
        }
        if let Some(word) = step.immediate {
            let value = self.e.int(word);
            let unit = self.e.pointer(UNIT);
            self.e.store_word(unit, vi_at(abi::VI_I), value);
            self.i = Some(self.e.vec([word; 4]));
        }
    }

    fn land(&mut self, landing: Landing) {
        let unit = self.e.pointer(UNIT);
        match landing {
            Landing::Fmac { flag, clip } => {
                // The one that landed last is among the sticky ones already.
                if flag != self.landed {
                    let value = self.flag(flag);
                    let (signs, least) = self.sticky();
                    let doubled = self.e.lane_op(LaneOp::Add, Lanes::Words, value, value);
                    self.sticky = Some((self.e.vec_op(VecOp::Or, signs, value), self.e.lane_op(LaneOp::MinUnsigned, Lanes::Words, least, doubled)));
                    self.landed = flag;
                }
                if let Some(clip) = clip {
                    let value = self.clip(clip);
                    self.e.store_word(unit, vi_at(abi::VI_CLIP), value);
                    self.clip_landed = Some(value);
                }
            }
            Landing::Fdiv => {
                let at = offset_of!(VuRegs, fdiv);
                let result = self.e.load_word(unit, at + offset_of!(FdivEntry, result));
                self.e.store_word(unit, vi_at(abi::VI_Q), result);
                self.q = Some(self.e.splat(result));
                let raised = self.e.load_word(unit, at + offset_of!(FdivEntry, status));
                let raised = self.and(raised, 0x30);
                let status = self.e.load_word(unit, vi_at(abi::VI_STATUS));
                let status = self.and(status, !0x30);
                let status = self.e.int_op(IntOp::Or, status, raised);
                self.e.store_word(unit, vi_at(abi::VI_STATUS), status);
                self.disable(offset_of!(VuRegs, fdiv));
            }
            Landing::Efu => {
                let result = self.e.load_word(unit, offset_of!(VuRegs, efu) + offset_of!(abi::EfuEntry, result));
                self.e.store_word(unit, vi_at(abi::VI_P), result);
                self.disable(offset_of!(VuRegs, efu));
            }
        }
    }

    /// Everything the block changed goes back to memory, and the flags in flight to the slots the next one finds
    /// them in.
    fn finish(&mut self, plan: &Plan) {
        (0..VFS).for_each(|reg| self.put_back_vf(reg));
        (0..VIS).for_each(|reg| self.put_back_vi(reg));
        let (unit, carry) = (self.e.pointer(UNIT), self.e.pointer(CARRY));
        if let Some(Held { value, dirty: true }) = self.acc {
            self.e.store(unit, offset_of!(VuRegs, acc), value);
        }
        if let (Some(Held { value, dirty: true }), true) = (self.old, plan.out.backup_cycles != 0) {
            self.e.store_word(unit, offset_of!(VuRegs, vi_old), value);
        }

        debug_assert!(plan.out_flags.len() <= FLAG_SLOTS && plan.out_clips.len() <= CLIP_SLOTS);
        // The first numbers are the slots the block was entered with: those stay. All are read before any is written,
        // since a slot may hold what another is to.
        let p = &plan.key.pipes;
        let moved = |ids: &[usize], latest: u8| ids.iter().copied().enumerate().filter(|&(slot, id)| slot != id || id > latest.into()).collect::<Vec<_>>();
        let flags: Vec<_> = moved(&plan.out_flags, p.latest).into_iter().map(|(slot, id)| (slot, self.flag(id))).collect();
        let clips: Vec<_> = moved(&plan.out_clips, p.latest_clip).into_iter().map(|(slot, id)| (slot, self.clip(id))).collect();
        for (slot, value) in flags {
            self.e.store(carry, flag_at(slot), value);
        }
        for (slot, value) in clips {
            self.e.store_word(carry, clip_at(slot), value);
        }
        if let Some((signs, least)) = self.sticky {
            self.e.store(carry, offset_of!(Carry, signs), signs);
            self.e.store(carry, offset_of!(Carry, least), least);
        }
        if let Some(divider) = self.divider {
            self.e.store_word(carry, offset_of!(Carry, divider), divider);
        }
        self.store_cycle(carry, offset_of!(Carry, cycle), plan.cycles);
    }
}
