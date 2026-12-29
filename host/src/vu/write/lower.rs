//! The lower half of a pair: memory, integers, branches, and what the core's own functions run.

use std::mem::offset_of;

use crate::vu::abi::{self, DATA_BYTES, FdivEntry, MICRO_BYTES, VuRegs};
use crate::vu::decode::{Condition, Fields, FlagTest, Lower, Place};
use crate::jit::emit::{Emit, IntOp, LongOp};
use crate::vu::{DATA, OTHER, UNIT};
use crate::vu::plan::{Step, backed_up};

use super::{Block, Decided, Held, VIS, XYZW, vi_at};

/// In a VU0 address: it means VU1's registers, whose first are its vectors, in this many bytes.
const VU1_REGISTERS: u32 = 0x4000;
const VU1_REGISTERS_BYTES: u32 = 0x400;
/// `log2` of a register's bytes, by which addresses count.
const QUADWORD_SHIFT: u32 = 4;

impl<E: Emit> Block<'_, E> {
    pub(super) fn lower(&mut self, op: Lower, step: &Step) {
        let f = Fields(step.lower_code);
        if let Some(reg) = backed_up(op, f)
            && step.reads_old != Some(reg)
        {
            // Written twice in a row, it is still read as it was before the first.
            let value = self.vi(reg.into());
            self.old = Some(Held { value, dirty: true });
        }
        match op {
            Lower::Load(place) => {
                let at = self.place(place, f.fs(), f);
                if f.ft() != 0 {
                    let value = self.e.load(at, 0);
                    self.write_vf(f.ft(), f.lanes(), value);
                }
            }
            Lower::Store(place) => {
                let value = self.vf(f.fs());
                let at = self.place(place, f.ft(), f);
                self.catch_up_transfer(step);
                let value = if f.lanes() == XYZW {
                    value
                } else {
                    let before = self.e.load(at, 0);
                    self.e.blend(f.lanes(), value, before)
                };
                self.e.store(at, 0, value);
            }
            Lower::LoadInt(place) => {
                let at = self.place(place, f.fs(), f);
                // The last of the lanes it names.
                if f.ft() != 0 && f.lanes() != 0 {
                    let lane = 3 - f.lanes().trailing_zeros() as usize;
                    let value = self.e.load_half(at, lane * 4);
                    self.write_vi(f.ft(), value);
                }
            }
            Lower::StoreInt(place) => {
                let value = self.vi(f.ft());
                let at = self.place(place, f.fs(), f);
                self.catch_up_transfer(step);
                for lane in (0..4).filter(|lane| f.lanes() >> (3 - lane) & 1 != 0) {
                    self.e.store_word(at, lane * 4, value);
                }
            }
            Lower::IntAdd => self.int_result(IntOp::Add, f),
            Lower::IntSub => self.int_result(IntOp::Sub, f),
            Lower::IntAnd => self.int_result(IntOp::And, f),
            Lower::IntOr => self.int_result(IntOp::Or, f),
            Lower::IntAddConst(by) => {
                let is = self.vi(f.fs());
                let by = self.e.int(by as u32);
                let value = self.e.int_op(IntOp::Add, is, by);
                self.write_vi(f.ft(), value);
            }
            Lower::Move => {
                let value = self.vf(f.fs());
                self.write_vf(f.ft(), f.lanes(), value);
            }
            Lower::Rotate => {
                let value = self.vf(f.fs());
                let value = self.e.lanes(value, [1, 2, 3, 0]);
                self.write_vf(f.ft(), f.lanes(), value);
            }
            Lower::IntToLanes => {
                // Its sign extended.
                let is = self.vi(f.fs());
                let sign = self.e.int(0x8000);
                let flipped = self.and(is, 0x7fff);
                let sign = self.e.int_op(IntOp::And, is, sign);
                let value = self.e.int_op(IntOp::Sub, flipped, sign);
                let value = self.e.splat(value);
                self.write_vf(f.ft(), f.lanes(), value);
            }
            Lower::LaneToInt => {
                let fs = self.vf(f.fs());
                let value = self.e.lane(fs, f.fsf());
                self.write_vi(f.ft(), value);
            }
            Lower::ReadP => {
                let value = self.splat_vi(abi::VI_P);
                self.write_vf(f.ft(), f.lanes(), value);
            }
            Lower::SetClip => {
                let value = self.e.int(f.imm24());
                self.latest_clip = self.clips.len();
                self.clips.push(Some(value));
            }
            Lower::ClipTest(test) => {
                let clip = self.landed_clip();
                let value = self.test_clip(test, clip, f.imm24());
                self.write_vi(1, value);
            }
            Lower::ReadClip => {
                let clip = self.landed_clip();
                let value = self.and(clip, 0xfff);
                self.write_vi(f.ft(), value);
            }
            Lower::StatusTest(test) => {
                let status = self.status();
                let constant = self.e.int(f.imm12());
                self.write_test(test, f, status, constant);
            }
            Lower::MacTest(test) => {
                let mac = self.mac();
                let is = self.vi(f.fs());
                self.write_test(test, f, mac, is);
            }
            Lower::Branch(condition) => {
                let taken = self.condition(condition, step, f);
                self.branch = Some(Decided::When(taken));
            }
            Lower::Jump { link } => self.link(link, step, f),
            Lower::JumpToInt { link } => {
                let to = self.vi(f.fs());
                let to = self.shl(to, 3);
                let to = self.and(to, MICRO_BYTES[self.unit.number] - 1);
                self.branch = Some(Decided::To(to));
                self.link(link, step, f);
            }
            Lower::Wait => {}
            Lower::Called => self.call(step),
        }
    }

    pub(super) fn int_result(&mut self, op: IntOp, f: Fields) {
        let (is, it) = (self.vi(f.fs()), self.vi(f.ft()));
        let value = self.e.int_op(op, is, it);
        self.write_vi(f.fd(), value);
    }

    pub(super) fn write_test(&mut self, test: FlagTest, f: Fields, a: E::Int, b: E::Int) {
        let op = match test {
            FlagTest::And => IntOp::And,
            FlagTest::Equal => IntOp::Equal,
            FlagTest::Or => IntOp::Or,
        };
        let value = self.e.int_op(op, a, b);
        self.write_vi(f.ft(), value);
    }

    /// FCAND, FCEQ and FCOR: any of the constant's bits set, just those, or the rest all set.
    pub(super) fn test_clip(&mut self, test: FlagTest, clip: E::Int, constant: u32) -> E::Int {
        let (bits, op, against) = match test {
            FlagTest::And => (self.and(clip, constant), IntOp::NotEqual, 0),
            FlagTest::Equal => (self.and(clip, 0xff_ffff), IntOp::Equal, constant),
            FlagTest::Or => (self.and(clip, !constant & 0xff_ffff), IntOp::Equal, !constant & 0xff_ffff),
        };
        let against = self.e.int(against);
        self.e.int_op(op, bits, against)
    }

    pub(super) fn landed_clip(&mut self) -> E::Int {
        if let Some(value) = self.clip_landed {
            return value;
        }
        let unit = self.e.pointer(UNIT);
        let value = self.e.load_word(unit, vi_at(abi::VI_CLIP));
        self.clip_landed = Some(value);
        value
    }

    pub(super) fn condition(&mut self, condition: Condition, step: &Step, f: Fields) -> E::Int {
        let is = self.vi_of_branch(f.fs(), step);
        let zero = self.e.int(0);
        // Up in the high half, a signed comparison sees the register's own sign.
        match condition {
            Condition::Equal | Condition::NotEqual => {
                let it = self.vi_of_branch(f.ft(), step);
                self.e.int_op(if condition == Condition::Equal { IntOp::Equal } else { IntOp::NotEqual }, is, it)
            }
            Condition::Less => {
                let is = self.shl(is, 16);
                self.e.int_op(IntOp::Less, is, zero)
            }
            Condition::Greater => {
                let is = self.shl(is, 16);
                self.e.int_op(IntOp::Less, zero, is)
            }
            Condition::LessOrEqual => {
                let greater = self.condition(Condition::Greater, step, f);
                self.e.int_op(IntOp::Equal, greater, zero)
            }
            Condition::GreaterOrEqual => {
                let less = self.condition(Condition::Less, step, f);
                self.e.int_op(IntOp::Equal, less, zero)
            }
        }
    }

    /// The pair after the branch's last one, for a program to come back to.
    pub(super) fn link(&mut self, link: bool, step: &Step, f: Fields) {
        if link {
            let value = self.e.int((step.pc + 16) / 8);
            self.write_vi(f.ft(), value);
        }
    }

    /// Where in memory `base` leads, moving it on as `place` says.
    pub(super) fn place(&mut self, place: Place, base: usize, f: Fields) -> E::Ptr {
        let mut at = self.vi(base);
        let moved = |b: &mut Self, by: u32| {
            let by = b.e.int(by);
            let value = b.e.int_op(IntOp::Add, at, by);
            b.write_vi(base, value);
        };
        match place {
            Place::Offset => {
                let by = self.e.int(f.imm11() as u32);
                at = self.e.int_op(IntOp::Add, at, by);
            }
            Place::Base => {}
            Place::ThenIncrement => moved(self, 1),
            Place::DecrementFirst => {
                moved(self, u32::MAX);
                at = self.vi(base);
            }
        }
        let at = self.shl(at, QUADWORD_SHIFT);
        let within = self.and(at, DATA_BYTES[self.unit.number] - 16);
        let data = self.e.pointer(DATA);
        let in_data = self.e.offset(data, within);
        if self.unit.number == 1 {
            return in_data;
        }
        let is_register = self.and(at, VU1_REGISTERS);
        self.e.call_when(is_register, self.unit.wait_for_vu1);
        let within = self.and(at, VU1_REGISTERS_BYTES - 16);
        let registers = self.e.pointer(OTHER);
        let in_registers = self.e.offset(registers, within);
        self.e.choose(is_register, in_registers, in_data)
    }

    /// A transfer to the GIF reads what a store is about to change: it moves on to this pair first.
    pub(super) fn catch_up_transfer(&mut self, step: &Step) {
        if self.unit.number == 0 {
            return;
        }
        let unit = self.e.pointer(UNIT);
        self.store_cycle(unit, offset_of!(VuRegs, cycle), step.cycle);
        let kicking = self.e.load_word(unit, offset_of!(VuRegs, kicking));
        self.e.call_when(kicking, self.unit.move_transfer);
    }

    /// Stores the cycle that is so many after the block's start.
    pub(super) fn store_cycle(&mut self, to: E::Ptr, at: usize, cycles: u32) {
        let cycles = self.e.long(cycles.into());
        let cycle = self.e.long_op(LongOp::Add, self.cycle, cycles);
        self.e.store_long(to, at, cycle);
    }

    /// Has the core's function run the instruction, on the registers in memory.
    pub(super) fn call(&mut self, step: &Step) {
        let facts = &step.lower_facts;
        let Some(run) = facts.run else { return };
        for reg in [facts.vf_read[0], facts.vf_read[1], facts.vf_write] {
            self.put_back_vf(reg as usize);
        }
        for reg in (0..VIS).filter(|reg| (facts.vi_read | facts.vi_write) >> reg & 1 != 0) {
            self.put_back_vi(reg);
        }
        let unit = self.e.pointer(UNIT);
        let code = self.e.int(step.lower_code);
        self.e.store_word(unit, offset_of!(VuRegs, code), code);
        self.e.call(run);
        if facts.vf_write != 0 {
            self.vf[facts.vf_write as usize] = None;
            self.operands[facts.vf_write as usize] = None;
        }
        for reg in (0..VIS).filter(|reg| facts.vi_write >> reg & 1 != 0) {
            self.vi[reg] = None;
        }
        if facts.vi_write >> abi::VI_Q & 1 != 0 {
            let status = self.e.load_word(unit, offset_of!(VuRegs, status));
            let status = self.and(status, 0x30);
            self.divider = Some(status);
            let entry = offset_of!(VuRegs, fdiv);
            self.e.store_word(unit, entry + offset_of!(FdivEntry, status), status);
            self.issue(step, entry, offset_of!(VuRegs, q));
        }
        if facts.vi_write >> abi::VI_P & 1 != 0 {
            self.issue(step, offset_of!(VuRegs, efu), offset_of!(VuRegs, p));
        }
    }

    /// Sends a result on its way in the divider's or the EFU's entry, whose first fields are the same.
    pub(super) fn issue(&mut self, step: &Step, entry: usize, result: usize) {
        let unit = self.e.pointer(UNIT);
        let (enable, cycles) = (self.e.int(1), self.e.int(step.lower_facts.cycles));
        let result = self.e.load_word(unit, result);
        self.e.store_word(unit, entry + offset_of!(FdivEntry, enable), enable);
        self.e.store_word(unit, entry + offset_of!(FdivEntry, result), result);
        self.store_cycle(unit, entry + offset_of!(FdivEntry, issued), step.cycle);
        self.e.store_word(unit, entry + offset_of!(FdivEntry, cycles), cycles);
    }
}
