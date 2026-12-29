//! The instructions on all 128 bits of a register.

use super::{Block, gpr_at};
use crate::ee::REGS;
use crate::ee::decode::Word;
use crate::ee::quad::QuadOp;
use crate::jit::emit::{Emit, VecOp};

impl<E: Emit> Block<'_, E> {
    pub(super) fn quad(&mut self, op: QuadOp, word: Word) {
        let regs = self.e.pointer(REGS);
        let value = match op {
            QuadOp::MoveTo(at) => {
                let value = self.quad_of(word.rs());
                return self.e.store(regs, at, value);
            }
            QuadOp::MoveFrom(at) => self.e.load(regs, at),
            QuadOp::Shift { op, halves, by } => {
                let value = self.quad_of(word.rt());
                self.e.shifted(op, halves, value, by)
            }
            QuadOp::Bits(op) => {
                let (a, b) = self.quads(word);
                self.e.vec_op(op, a, b)
            }
            QuadOp::Nor => {
                let (a, b) = self.quads(word);
                let (either, ones) = (self.e.vec_op(VecOp::Or, a, b), self.e.vec([u32::MAX; 4]));
                self.e.vec_op(VecOp::Xor, either, ones)
            }
            QuadOp::Lanes(op, lanes) => {
                let (a, b) = self.quads(word);
                self.e.lane_op(op, lanes, a, b)
            }
            QuadOp::Clamped { op, bytes } => {
                let (a, b) = self.quads(word);
                self.e.clamped(op, bytes, a, b)
            }
            QuadOp::Bytes(order) => {
                let (a, b) = self.quads(word);
                self.e.bytes(b, a, order)
            }
        };
        self.set_quad(word.rd(), value);
    }

    fn quads(&mut self, word: Word) -> (E::Vec, E::Vec) { (self.quad_of(word.rs()), self.quad_of(word.rt())) }

    pub(super) fn quad_of(&mut self, reg: usize) -> E::Vec {
        if reg == 0 {
            return self.e.vec([0; 4]);
        }
        if let Some(value) = self.gprs[reg].quad {
            return value;
        }
        let regs = self.e.pointer(REGS);
        let value = self.e.load(regs, gpr_at(reg));
        self.gprs[reg].quad = Some(value);
        value
    }

    fn set_quad(&mut self, reg: usize, value: E::Vec) {
        if reg != 0 {
            let regs = self.e.pointer(REGS);
            self.e.store(regs, gpr_at(reg), value);
            self.forget(reg);
            self.gprs[reg].quad = Some(value);
        }
    }
}
