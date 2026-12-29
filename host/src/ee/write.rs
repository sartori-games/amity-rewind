//! Writes a plan's code on an `Emit`. Every result goes to the core's own registers at once, so the code can be left at
//! any instruction; what is kept in values is only what was read or written already.

use std::mem::offset_of;

use super::abi::{EeRegs, FpuRegs};
use super::decode::{Condition, Op, Operand, Word};
use super::plan::{Branch, CYCLE, End, INSTRUCTION_BYTES, Plan, Step, tests_when_not_taken};
use super::{FPU, PAGES, REGS, SLOTS};
use crate::jit::Slot;
use crate::jit::emit::{Emit, IntOp, LongOp, LongTest, Target, VecOp};

mod compute;
mod float;
mod memory;
mod quad;
mod vector;

#[cfg(feature = "vu-check")]
pub use vector::VU0_RUNS;

const GPRS: usize = 32;
/// The register a call puts its way back in.
const RETURN: usize = 31;
/// The FPU's control register with the flags, and its comparison's.
pub const FLAGS: usize = offset_of!(FpuRegs, control) + 31 * 4;
const FLAG_COMPARED: u32 = 0x0080_0000;

const fn gpr_at(reg: usize) -> usize { offset_of!(EeRegs, gpr) + reg * 16 }

/// The core's variables and functions the code uses, where they are.
pub struct Core {
    /// The `EeRegs`.
    pub regs: usize,
    /// VU0's `VuRegs`.
    pub vu0: usize,
    pub block_cycles: usize,
    pub last_branch_to: usize,
    pub refused: usize,
    pub access: unsafe extern "C" fn(),
    pub idle_round: unsafe extern "C" fn(),
    /// None when a cycle is `CYCLE`, at least one a branch.
    pub update_cycles: Option<unsafe extern "C" fn()>,
}

/// To check each (check.rs).
const ONE_BLOCK_AT_A_TIME: bool = cfg!(feature = "vu-check");

/// The slots the functions go on by, by address, more than a program has places it goes on at: a power of two.
pub const SLOTS_COUNT: u32 = 1 << 16;

/// Where among them the function at `pc` is.
pub fn slot_of(pc: u32) -> usize { (pc / INSTRUCTION_BYTES % SLOTS_COUNT) as usize }

/// What slot `index` holds without a function: the key of another slot's, which nothing looks for in this one.
pub fn empty_slot(index: usize) -> Slot { Slot { key: (index as u32 ^ 1) * INSTRUCTION_BYTES, number: 0, code: None } }

/// How a block is left when its function doesn't go on, for whoever called it; pc is not stored but where it says so.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Way {
    /// Before anything: its words are no longer the ones it was made from.
    Changed,
    /// To the target of its branch; the same with events due.
    Taken,
    TakenDue,
    /// To its `next`; the same with events due.
    Next,
    NextDue,
    /// To where pc says; the same with events due.
    Stored,
    StoredDue,
    /// pc is at an instruction for the interpreter.
    Refused,
}

/// How many `Way`s there are.
pub const WAYS: usize = 8;

impl Way {
    const ALL: [Way; WAYS] = [Way::Changed, Way::Taken, Way::TakenDue, Way::Next, Way::NextDue, Way::Stored, Way::StoredDue, Way::Refused];
    fn exit(self, block: usize) -> u32 { (block * WAYS) as u32 + self as u32 }
    pub fn of(exit: u32) -> (usize, Way) {
        let exit = exit as usize;
        (exit / WAYS, Way::ALL[exit % WAYS])
    }
}

/// What is known of a register, in the forms it was needed in.
struct Known<E: Emit> {
    constant: Option<u64>,
    long: Option<E::Long>,
    low: Option<E::Int>,
    quad: Option<E::Vec>,
}

impl<E: Emit> Known<E> {
    const NOTHING: Known<E> = Known { constant: None, long: None, low: None, quad: None };
}

struct Block<'a, E: Emit> {
    e: &'a mut E,
    core: &'a Core,
    /// The number its exits have.
    exits: usize,
    gprs: [Known<E>; GPRS],
    /// The cost of what ran and isn't in the core's `block_cycles` yet.
    unpaid: u32,
}

/// Where the interpreter takes over from an instruction that raises an exception: at `pc`, with `unpaid` to pay.
#[derive(Clone, Copy)]
struct Retry {
    pc: u32,
    unpaid: u32,
}

/// Writes `plan` as block `index` of a function, whose exits have the number `exits`; `within` says which block of the
/// same function is at an address.
pub fn block<E: Emit>(e: &mut E, core: &Core, plan: &Plan, index: usize, exits: usize, within: impl Fn(u32) -> Option<usize>) {
    e.start_block(index);
    let mut b = Block { e, core, exits, gprs: [Known::NOTHING; GPRS], unpaid: 0 };
    b.check_words(plan);
    for step in &plan.steps {
        let retry = Retry { pc: step.pc, unpaid: b.unpaid };
        b.step(step, retry);
    }
    match (&plan.end, &plan.branch) {
        (End::Branches, Some(branch)) => b.branch(branch, plan.next, within),
        (End::Stepped, _) => {
            b.pay();
            b.store_pc(plan.next);
            b.leave(Way::Refused);
        }
        (End::Leaves, _) => {
            let regs = b.e.pointer(REGS);
            let pc = b.e.load_word(regs, offset_of!(EeRegs, pc));
            b.go_on_at(pc);
        }
        _ => {
            b.pay();
            b.go_on(plan.next, Way::Next, within);
        }
    }
}

impl<E: Emit> Block<'_, E> {
    /// Leaves when the block is no longer what the plan was made from: programs load over each other, and nothing tells.
    fn check_words(&mut self, plan: &Plan) {
        let pages = self.e.pointer(PAGES);
        let from = self.e.int(plan.from);
        let code = self.e.through(pages, from);
        let nowhere = self.e.is_nowhere(code);
        self.e.leave_when(nowhere, Way::Changed.exit(self.exits));
        let mut differs = None;
        let (fours, rest) = plan.words.split_at(plan.words.len() & !3);
        let mut note = |b: &mut Self, difference: E::Vec| {
            differs = Some(match differs {
                Some(before) => b.e.vec_op(VecOp::Or, before, difference),
                None => difference,
            });
        };
        for (i, four) in fours.chunks(4).enumerate() {
            let now = self.e.load_words(code, i * 16);
            let then = self.e.vec([four[0], four[1], four[2], four[3]]);
            let difference = self.e.vec_op(VecOp::Xor, now, then);
            note(self, difference);
        }
        for (i, word) in rest.iter().enumerate() {
            let now = self.e.load_word(code, (fours.len() + i) * 4);
            let now = self.e.splat(now);
            let then = self.e.vec([*word; 4]);
            let difference = self.e.vec_op(VecOp::Xor, now, then);
            note(self, difference);
        }
        if let Some(differs) = differs {
            let differs = self.e.any(differs);
            self.e.leave_when(differs, Way::Changed.exit(self.exits));
        }
    }

    fn step(&mut self, step: &Step, retry: Retry) {
        self.unpaid += step.facts.cost;
        if !self.compute(step.op) {
            self.reach_out(step, retry);
        }
    }

    /// Leaves an instruction to the interpreter when `when` isn't 0.
    fn refuse_when(&mut self, when: E::Int, retry: Retry) {
        self.e.split(when);
        self.refuse(retry);
        self.e.usually(None);
        self.e.join(None);
    }

    fn refuse(&mut self, retry: Retry) {
        self.add_block_cycles(retry.unpaid);
        self.store_pc(retry.pc);
        self.leave(Way::Refused);
    }

    // Registers.

    fn long(&mut self, reg: usize) -> E::Long {
        if let Some(constant) = self.constant(reg) {
            return self.e.long(constant);
        }
        if let Some(value) = self.gprs[reg].long {
            return value;
        }
        let regs = self.e.pointer(REGS);
        let value = self.e.load_long(regs, gpr_at(reg));
        self.gprs[reg].long = Some(value);
        value
    }

    /// The low 32 bits.
    fn low(&mut self, reg: usize) -> E::Int {
        if let Some(constant) = self.constant(reg) {
            return self.e.int(constant as u32);
        }
        if let Some(value) = self.gprs[reg].low {
            return value;
        }
        let value = match self.gprs[reg].long {
            Some(long) => self.e.low(long),
            None => {
                let regs = self.e.pointer(REGS);
                self.e.load_word(regs, gpr_at(reg))
            }
        };
        self.gprs[reg].low = Some(value);
        value
    }

    fn constant(&self, reg: usize) -> Option<u64> { if reg == 0 { Some(0) } else { self.gprs[reg].constant } }

    fn operand(&mut self, of: Operand) -> E::Long {
        match of {
            Operand::Reg(reg) => self.long(reg),
            Operand::Const(value) => self.e.long(value),
        }
    }

    /// Writes the low 64 bits. Register 0 stays 0.
    fn set(&mut self, reg: usize, value: E::Long) {
        if reg != 0 {
            let regs = self.e.pointer(REGS);
            self.e.store_long(regs, gpr_at(reg), value);
            self.gprs[reg] = Known { long: Some(value), ..Known::NOTHING };
        }
    }

    /// Writes 32 bits, sign-extended.
    fn set_low(&mut self, reg: usize, value: E::Int) {
        if reg != 0 {
            let long = self.e.widen(value, true);
            self.set(reg, long);
            self.gprs[reg].low = Some(value);
        }
    }

    fn set_constant(&mut self, reg: usize, constant: u64) {
        let value = self.e.long(constant);
        self.set(reg, value);
        self.gprs[reg] = Known { constant: Some(constant), ..Known::NOTHING };
    }

    /// Something else wrote it.
    fn forget(&mut self, reg: usize) { self.gprs[reg] = Known::NOTHING; }

    // The clock.

    fn add_block_cycles(&mut self, cost: u32) {
        if cost == 0 {
            return;
        }
        let at = self.core_at(self.core.block_cycles);
        let before = self.e.load_word(at, 0);
        let cost = self.e.int(cost);
        let after = self.e.int_op(IntOp::Add, before, cost);
        self.e.store_word(at, 0, after);
    }

    fn pay(&mut self) {
        let unpaid = std::mem::take(&mut self.unpaid);
        self.add_block_cycles(unpaid);
    }

    /// Moves the clock on by the cycles gone by, one at least, at a branch taken; whether events are due.
    fn move_clock(&mut self) -> E::Int {
        let regs = self.e.pointer(REGS);
        if let Some(update) = self.core.update_cycles {
            self.pay();
            self.e.call(update);
            return self.is_due();
        }
        let at = self.core_at(self.core.block_cycles);
        let before = self.e.load_word(at, 0);
        let (unpaid, shift, part) = (self.e.int(self.unpaid), self.e.int(CYCLE.trailing_zeros()), self.e.int(CYCLE - 1));
        let all = self.e.int_op(IntOp::Add, before, unpaid);
        let mut cycles = self.e.int_op(IntOp::Shr, all, shift);
        if self.unpaid < CYCLE {
            let none = self.e.int(0);
            let is_none = self.e.int_op(IntOp::Equal, cycles, none);
            cycles = self.e.int_op(IntOp::Or, cycles, is_none);
        }
        let rest = self.e.int_op(IntOp::And, all, part);
        self.e.store_word(at, 0, rest);
        self.unpaid = 0;
        let clock = self.e.load_long(regs, offset_of!(EeRegs, cycle));
        let cycles = self.e.widen(cycles, false);
        let clock = self.e.long_op(LongOp::Add, clock, cycles);
        self.e.store_long(regs, offset_of!(EeRegs, cycle), clock);
        self.reaches_event(clock)
    }

    fn is_due(&mut self) -> E::Int {
        let regs = self.e.pointer(REGS);
        let clock = self.e.load_long(regs, offset_of!(EeRegs, cycle));
        self.reaches_event(clock)
    }

    fn reaches_event(&mut self, clock: E::Long) -> E::Int {
        let regs = self.e.pointer(REGS);
        let event = self.e.load_long(regs, offset_of!(EeRegs, next_event));
        let ahead = self.e.long_op(LongOp::Sub, clock, event);
        let zero = self.e.long(0);
        self.e.long_test(LongTest::AtLeast, ahead, zero)
    }

    // Ways out.

    fn store_pc(&mut self, pc: u32) {
        let pc = self.e.int(pc);
        self.store_pc_value(pc);
    }

    fn store_pc_value(&mut self, pc: E::Int) {
        let regs = self.e.pointer(REGS);
        self.e.store_word(regs, offset_of!(EeRegs, pc), pc);
    }

    /// Something of the core's at `address`.
    fn core_at(&mut self, address: usize) -> E::Ptr { self.e.near(REGS, self.core.regs, address) }

    fn leave(&mut self, way: Way) { self.e.go(Target::Exit(way.exit(self.exits))) }

    /// At `pc`, in this function or another; by `way` when it has none yet.
    fn go_on(&mut self, pc: u32, way: Way, within: impl Fn(u32) -> Option<usize>) {
        if let Some(block) = within(pc) {
            self.e.go(Target::Block(block));
        } else if ONE_BLOCK_AT_A_TIME {
            self.leave(way);
        } else {
            let slots = self.e.pointer(SLOTS);
            let (at, pc) = (self.e.int((slot_of(pc) * Slot::BYTES) as u32), self.e.int(pc));
            let slot = self.e.offset(slots, at);
            self.e.go_through(slot, pc, way.exit(self.exits));
        }
    }

    /// The same at an address that isn't known, by `Way::Stored`.
    fn go_on_at(&mut self, pc: E::Int) {
        if ONE_BLOCK_AT_A_TIME {
            return self.leave(Way::Stored);
        }
        let slots = self.e.pointer(SLOTS);
        let (which, shift) = (self.e.int((SLOTS_COUNT - 1) * INSTRUCTION_BYTES), self.e.int((Slot::BYTES as u32 / INSTRUCTION_BYTES).trailing_zeros()));
        let at = self.e.int_op(IntOp::And, pc, which);
        let at = self.e.int_op(IntOp::Shl, at, shift);
        let slot = self.e.offset(slots, at);
        self.e.go_through(slot, pc, Way::Stored.exit(self.exits));
    }

    fn branch(&mut self, branch: &Branch, next: u32, within: impl Fn(u32) -> Option<usize>) {
        let (op, word) = (branch.step.op, branch.step.word);
        let linked = u64::from(branch.delay.pc.wrapping_add(4));
        let retry = Retry { pc: branch.step.pc, unpaid: self.unpaid };
        self.unpaid += branch.step.facts.cost;
        match op {
            Op::Branch { condition, likely, links } => {
                if links {
                    self.set_constant(RETURN, linked);
                }
                let taken = self.condition(condition, word);
                let none = self.e.int(0);
                let not_taken = self.e.int_op(IntOp::Equal, taken, none);
                self.e.split(not_taken);
                let unpaid = self.unpaid;
                self.pay();
                self.unpaid = unpaid;
                if tests_when_not_taken(condition, likely) {
                    let due = self.is_due();
                    self.e.leave_when(due, Way::NextDue.exit(self.exits));
                }
                self.go_on(next, Way::Next, &within);
                self.e.usually(None);
                if branch.taken_is_stepped {
                    self.refuse(retry);
                } else {
                    self.take(branch, None, retry, &within);
                }
                self.e.join(None);
            }
            Op::JumpToReg { link } => {
                let to = self.low(word.rs());
                if link != 0 {
                    self.set_constant(link, linked);
                }
                self.take(branch, Some(to), retry, &within);
            }
            _ => {
                if matches!(op, Op::Jump { links: true }) {
                    self.set_constant(RETURN, linked);
                }
                self.take(branch, None, retry, &within);
            }
        }
    }

    /// The instruction after the branch, then the branch itself, `to` a register's value or to its target.
    fn take(&mut self, branch: &Branch, to: Option<E::Int>, retry: Retry, within: impl Fn(u32) -> Option<usize>) {
        self.step(&branch.delay, retry);
        let last = self.core_at(self.core.last_branch_to);
        let to_value = match (to, branch.target) {
            (Some(to), _) => to,
            (None, target) => self.e.int(target.unwrap_or_default()),
        };
        if branch.may_idle {
            self.pay();
            self.store_pc(branch.delay.pc.wrapping_add(4));
            let before = self.e.load_word(last, 0);
            let again = self.e.int_op(IntOp::Equal, before, to_value);
            self.e.call_when(again, self.core.idle_round);
        }
        self.e.store_word(last, 0, to_value);
        let due = self.move_clock();
        match branch.target {
            Some(target) => {
                self.e.leave_when(due, Way::TakenDue.exit(self.exits));
                self.go_on(target, Way::Taken, &within);
            }
            None => {
                self.store_pc_value(to_value);
                self.e.leave_when(due, Way::StoredDue.exit(self.exits));
                self.go_on_at(to_value);
            }
        }
    }

    fn condition(&mut self, condition: Condition, word: Word) -> E::Int {
        let zero = self.e.long(0);
        match condition {
            Condition::Equal | Condition::NotEqual => {
                let (a, b) = (self.long(word.rs()), self.long(word.rt()));
                self.e.long_test(if condition == Condition::Equal { LongTest::Equal } else { LongTest::NotEqual }, a, b)
            }
            Condition::Less | Condition::GreaterOrEqual => {
                let a = self.long(word.rs());
                self.e.long_test(if condition == Condition::Less { LongTest::Less } else { LongTest::AtLeast }, a, zero)
            }
            Condition::Greater | Condition::LessOrEqual => {
                let a = self.long(word.rs());
                self.e.long_test(if condition == Condition::Greater { LongTest::Less } else { LongTest::AtLeast }, zero, a)
            }
            Condition::Float(set) => {
                let fpu = self.e.pointer(FPU);
                let flags = self.e.load_word(fpu, FLAGS);
                let compared = self.e.int(FLAG_COMPARED);
                let flag = self.e.int_op(IntOp::And, flags, compared);
                let none = self.e.int(0);
                self.e.int_op(if set { IntOp::NotEqual } else { IntOp::Equal }, flag, none)
            }
        }
    }
}
