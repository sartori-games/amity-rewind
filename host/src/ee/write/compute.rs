//! The instructions that only compute, on registers.

use std::mem::offset_of;

use super::{Block, FLAGS, Retry};
use crate::ee::abi::EeRegs;
use crate::ee::decode::{Op, Operand, fpr_at};
use crate::ee::{FPU, REGS};
use crate::jit::emit::{Emit, IntOp, LongOp, LongTest};

/// Of the FPU's flags, overflow and underflow, which some instructions clear.
const FLAGS_CLEARED: u32 = 0x0000_c000;

impl<E: Emit> Block<'_, E> {
    /// Whether `op` was one of these. One that would trap is left for `Block::reach_out` to have interpreted.
    pub(super) fn compute(&mut self, op: Op) -> bool {
        match op {
            Op::Nothing => {}
            Op::Add { to, a, b, traps: false } => match (self.constant(a), self.constant_of(b)) {
                (Some(a), Some(b)) => self.set_constant(to, i64::from((a as i32).wrapping_add(b as i32)) as u64),
                // A copy, sign-extended.
                (_, Some(0)) => {
                    let a = self.low(a);
                    self.set_low(to, a);
                }
                _ => {
                    let (a, b) = (self.low(a), self.low_operand(b));
                    let sum = self.e.int_op(IntOp::Add, a, b);
                    self.set_low(to, sum);
                }
            },
            Op::Sub { to, a, b, traps: false } => {
                let (a, b) = (self.low(a), self.low(b));
                let difference = self.e.int_op(IntOp::Sub, a, b);
                self.set_low(to, difference);
            }
            Op::Long { op, to, a, b } => match (self.constant(a), self.constant_of(b), op) {
                (Some(a), Some(b), LongOp::Or) => self.set_constant(to, a | b),
                (Some(a), Some(b), LongOp::Add) => self.set_constant(to, a.wrapping_add(b)),
                (None, Some(0), LongOp::Or | LongOp::Add) => {
                    let a = self.long(a);
                    self.set(to, a);
                }
                _ => {
                    let (a, b) = (self.long(a), self.operand(b));
                    let value = self.e.long_op(op, a, b);
                    self.set(to, value);
                }
            },
            Op::Nor { to, a, b } => {
                let (a, b, ones) = (self.long(a), self.long(b), self.e.long(u64::MAX));
                let either = self.e.long_op(LongOp::Or, a, b);
                let neither = self.e.long_op(LongOp::Xor, either, ones);
                self.set(to, neither);
            }
            Op::Test { test, to, a, b } => {
                let (a, b) = (self.long(a), self.operand(b));
                let holds = self.e.long_test(test, a, b);
                self.set_low(to, holds);
            }
            Op::Shift { op, to, a, by } => {
                let a = self.low(a);
                let value = match by {
                    Operand::Const(0) => a,
                    by => {
                        let by = self.low_operand(by);
                        self.e.int_op(op, a, by)
                    }
                };
                self.set_low(to, value);
            }
            Op::MoveIf { to, from, when, zero } => {
                let (value, when, before, none) = (self.long(from), self.long(when), self.long(to), self.e.long(0));
                let moves = self.e.long_test(if zero { LongTest::Equal } else { LongTest::NotEqual }, when, none);
                let value = self.e.long_pick(moves, value, before);
                self.set(to, value);
            }
            Op::Multiply { to, a, b, signed, second } => {
                let (a, b) = (self.low(a), self.low(b));
                let (a, b, half) = (self.e.widen(a, signed), self.e.widen(b, signed), self.e.long(32));
                let product = self.e.long_op(LongOp::Mul, a, b);
                let low = self.e.low(product);
                let high = self.e.long_op(LongOp::Sar, product, half);
                let high = self.e.low(high);
                let (low, high) = (self.e.widen(low, true), self.e.widen(high, true));
                let regs = self.e.pointer(REGS);
                let at = if second { 8 } else { 0 };
                self.e.store_long(regs, offset_of!(EeRegs, lo) + at, low);
                self.e.store_long(regs, offset_of!(EeRegs, hi) + at, high);
                self.set(to, low);
            }
            Op::MoveFrom { to, at } => {
                let regs = self.e.pointer(REGS);
                let value = self.e.load_long(regs, at);
                self.set(to, value);
            }
            Op::MoveTo { at, from } => {
                let value = self.long(from);
                let regs = self.e.pointer(REGS);
                self.e.store_long(regs, at, value);
            }
            Op::FloatBits { to, from, keep, flip, clears_flags } => {
                let fpu = self.e.pointer(FPU);
                let mut value = self.e.load_word(fpu, from);
                if keep != u32::MAX {
                    let keep = self.e.int(keep);
                    value = self.e.int_op(IntOp::And, value, keep);
                }
                if flip != 0 {
                    // Adding a sign bit flips it.
                    let flip = self.e.int(flip);
                    value = self.e.int_op(IntOp::Add, value, flip);
                }
                self.e.store_word(fpu, to, value);
                if clears_flags {
                    let flags = self.e.load_word(fpu, FLAGS);
                    let kept = self.e.int(!FLAGS_CLEARED);
                    let flags = self.e.int_op(IntOp::And, flags, kept);
                    self.e.store_word(fpu, FLAGS, flags);
                }
            }
            Op::IntToFloat { to, from } => self.convert(to, from, |e, word| e.int_to_float(word)),
            Op::FloatToInt { to, from } => self.convert(to, from, |e, word| {
                let word = e.operand(word);
                e.float_to_int(word)
            }),
            Op::FromFloat { to, from } => {
                let fpu = self.e.pointer(FPU);
                let value = self.e.load_word(fpu, from);
                self.set_low(to, value);
            }
            Op::ToFloat { to, from } => {
                let value = self.low(from);
                let fpu = self.e.pointer(FPU);
                self.e.store_word(fpu, to, value);
            }
            _ => return false,
        }
        true
    }

    /// Between words of `FpuRegs`.
    fn convert(&mut self, to: usize, from: usize, of: impl FnOnce(&mut E, E::Vec) -> E::Vec) {
        let fpu = self.e.pointer(FPU);
        let word = self.e.load_word(fpu, from);
        let word = self.e.splat(word);
        let value = of(self.e, word);
        let value = self.e.lane(value, 0);
        self.e.store_word(fpu, to, value);
    }

    /// ADD, ADDI and SUB: the sum, or the interpreter's exception when it overflows.
    pub(super) fn add_or_trap(&mut self, to: usize, a: usize, b: Operand, subtracts: bool, retry: Retry) {
        let (a, mut b) = (self.low(a), self.low_operand(b));
        if subtracts {
            // The interpreter's: the least integer's opposite is itself.
            let zero = self.e.int(0);
            b = self.e.int_op(IntOp::Sub, zero, b);
        }
        let sum = self.e.int_op(IntOp::Add, a, b);
        let (a, b) = (self.e.widen(a, true), self.e.widen(b, true));
        let (exact, wide) = (self.e.long_op(LongOp::Add, a, b), self.e.widen(sum, true));
        let overflows = self.e.long_test(LongTest::NotEqual, exact, wide);
        self.refuse_when(overflows, retry);
        self.set_low(to, sum);
    }

    fn constant_of(&self, operand: Operand) -> Option<u64> {
        match operand {
            Operand::Reg(reg) => self.constant(reg),
            Operand::Const(value) => Some(value),
        }
    }

    fn low_operand(&mut self, operand: Operand) -> E::Int {
        match operand {
            Operand::Reg(reg) => self.low(reg),
            Operand::Const(value) => self.e.int(value as u32),
        }
    }

    /// Where a float register is.
    pub(super) fn float_place(&mut self, reg: usize) -> (E::Ptr, usize) { (self.e.pointer(FPU), fpr_at(reg)) }
}
