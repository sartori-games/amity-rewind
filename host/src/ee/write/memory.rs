//! The instructions that reach beyond the registers: memory, and what the core's own functions run.

use std::mem::offset_of;

use super::{Block, Retry, gpr_at};
use crate::ee::abi::EeRegs;
use crate::ee::decode::{Op, Operand, Word};
use crate::ee::plan::Step;
use crate::ee::{PAGES, REGS};
use crate::jit::emit::{Emit, IntOp};
use crate::vu::VuRegs;

/// What an address must be a multiple of for a load or store of a vector.
const QUAD_BYTES: u32 = 16;
/// VU0's status, among its integer registers.
const VPU_STAT: usize = 29;
/// In it: a program is running.
const VU0_RUNS: u32 = 1;

fn vf_at(reg: usize) -> usize { offset_of!(VuRegs, vf) + reg * 16 }

impl<E: Emit> Block<'_, E> {
    /// The instructions `Block::compute` doesn't do.
    pub(super) fn reach_out(&mut self, step: &Step, retry: Retry) {
        let word = step.word;
        match step.op {
            Op::Add { to, a, b, .. } => self.add_or_trap(to, a, b, false, retry),
            Op::Sub { to, a, b, .. } => self.add_or_trap(to, a, Operand::Reg(b), true, retry),
            Op::Load { bytes, signed } => {
                let (at, odd) = self.place(word, bytes);
                self.e.split(odd);
                self.through_core(step, retry);
                let regs = self.e.pointer(REGS);
                let loaded = (word.rt() != 0).then(|| self.e.load_long(regs, gpr_at(word.rt())));
                self.e.usually(loaded);
                let loaded = (word.rt() != 0).then(|| {
                    let value = self.load(at, bytes, signed);
                    self.e.store_long(regs, gpr_at(word.rt()), value);
                    value
                });
                let loaded = self.e.join(loaded);
                self.forget(word.rt());
                self.gprs[word.rt()].long = loaded;
            }
            Op::Store { bytes } => {
                let (at, odd) = self.place(word, bytes);
                let (long, low) = if bytes == 8 { (Some(self.long(word.rt())), None) } else { (None, Some(self.low(word.rt()))) };
                self.e.split(odd);
                self.through_core(step, retry);
                self.e.usually(None);
                match (bytes, long, low) {
                    (1, _, Some(value)) => self.e.store_byte(at, 0, value),
                    (2, _, Some(value)) => self.e.store_half(at, 0, value),
                    (_, _, Some(value)) => self.e.store_word(at, 0, value),
                    (_, Some(value), None) => self.e.store_long(at, 0, value),
                    (_, None, None) => unreachable!("one or the other"),
                }
                self.e.join(None);
            }
            Op::LoadQuad => {
                let (at, odd) = self.place(word, QUAD_BYTES);
                self.e.split(odd);
                self.through_core(step, retry);
                self.e.usually(None);
                if word.rt() != 0 {
                    let value = self.e.load(at, 0);
                    let regs = self.e.pointer(REGS);
                    self.e.store(regs, gpr_at(word.rt()), value);
                }
                self.e.join(None);
                self.forget(word.rt());
            }
            Op::StoreQuad => {
                let (at, odd) = self.place(word, QUAD_BYTES);
                self.e.split(odd);
                self.through_core(step, retry);
                self.e.usually(None);
                let regs = self.e.pointer(REGS);
                let value = self.e.load(regs, gpr_at(word.rt()));
                self.e.store(at, 0, value);
                self.e.join(None);
            }
            Op::LoadFloat | Op::StoreFloat => {
                let (at, odd) = self.place(word, 4);
                self.e.split(odd);
                self.through_core(step, retry);
                self.e.usually(None);
                let (fpu, reg) = self.float_place(word.rt());
                if matches!(step.op, Op::LoadFloat) {
                    let value = self.e.load_word(at, 0);
                    self.e.store_word(fpu, reg, value);
                } else {
                    let value = self.e.load_word(fpu, reg);
                    self.e.store_word(at, 0, value);
                }
                self.e.join(None);
            }
            Op::LoadVector | Op::StoreVector => {
                let (at, odd) = self.place(word, 1);
                let vu = self.core_at(self.core.vu0);
                // Not while VU0 runs, which has to come this far first, and only in the one piece they always are.
                let status = self.e.load_word(vu, offset_of!(VuRegs, vi) + VPU_STAT * 16);
                let runs = self.and(status, VU0_RUNS);
                let address = self.address(word);
                let within = self.and(address, QUAD_BYTES - 1);
                let odd = self.e.int_op(IntOp::Or, odd, runs);
                let odd = self.e.int_op(IntOp::Or, odd, within);
                self.e.split(odd);
                self.through_core(step, retry);
                self.e.usually(None);
                if matches!(step.op, Op::StoreVector) {
                    let value = self.e.load(vu, vf_at(word.rt()));
                    self.e.store(at, 0, value);
                } else if word.rt() != 0 {
                    let value = self.e.load(at, 0);
                    self.e.store(vu, vf_at(word.rt()), value);
                }
                self.e.join(None);
            }
            Op::Access => {
                self.through_core(step, retry);
                self.forget(word.rt());
            }
            Op::Called { moves_clock } => {
                if moves_clock {
                    self.pay();
                }
                self.call_core(step);
                // The only two fields that name a register it may write.
                self.forget(word.rt());
                self.forget(word.rd());
            }
            Op::Float { op, to, a, b } => self.float(step, op, to, a, b),
            Op::CompareFloats { compare, a, b } => self.compare_floats(compare, a, b),
            _ => unreachable!("computed, or a branch, or not in a block"),
        }
    }

    /// Has the core's function do an instruction.
    pub(super) fn call_core(&mut self, step: &Step) {
        let regs = self.e.pointer(REGS);
        let code = self.e.int(step.word.0);
        self.e.store_word(regs, offset_of!(EeRegs, code), code);
        if let Some(interpret) = step.facts.interpret {
            self.e.call(interpret);
        }
    }

    /// The address of a load or store.
    fn address(&mut self, word: Word) -> E::Int {
        let offset = word.signed() as u32;
        if let Some(base) = self.constant(word.rs()) {
            return self.e.int((base as u32).wrapping_add(offset));
        }
        let base = self.low(word.rs());
        if offset == 0 {
            return base;
        }
        let offset = self.e.int(offset);
        self.e.int_op(IntOp::Add, base, offset)
    }

    /// Where in memory it is, and whether it isn't: hardware, no memory at all or, but for vectors, which are taken
    /// from the multiple below, an address that isn't a multiple of `bytes`.
    fn place(&mut self, word: Word, bytes: u32) -> (E::Ptr, E::Int) {
        let mut address = self.address(word);
        if bytes == QUAD_BYTES {
            address = self.and(address, !(QUAD_BYTES - 1));
        }
        let pages = self.e.pointer(PAGES);
        let at = self.e.through(pages, address);
        let mut odd = self.e.is_nowhere(at);
        if matches!(bytes, 2 | 4 | 8) {
            let within = self.and(address, bytes - 1);
            odd = self.e.int_op(IntOp::Or, odd, within);
        }
        (at, odd)
    }

    fn load(&mut self, at: E::Ptr, bytes: u32, signed: bool) -> E::Long {
        let value = match bytes {
            1 => self.e.load_byte(at, 0),
            2 => self.e.load_half(at, 0),
            4 => self.e.load_word(at, 0),
            _ => return self.e.load_long(at, 0),
        };
        if !signed || bytes == 4 {
            return self.e.widen(value, signed);
        }
        let by = self.e.int(32 - bytes * 8);
        let value = self.e.int_op(IntOp::Shl, value, by);
        let value = self.e.int_op(IntOp::Sar, value, by);
        self.e.widen(value, true)
    }

    /// Has the core do a load or store, or leaves for the interpreter to raise its exception.
    fn through_core(&mut self, &Step { op, word, .. }: &Step, retry: Retry) {
        let regs = self.e.pointer(REGS);
        let code = self.e.int(word.0);
        self.e.store_word(regs, offset_of!(EeRegs, code), code);
        // VU0 may have to catch up, for which the cycles gone by are counted.
        let gone_by = if matches!(op, Op::LoadVector | Op::StoreVector) { self.unpaid } else { 0 };
        self.add_block_cycles(gone_by);
        self.e.call(self.core.access);
        self.add_block_cycles(gone_by.wrapping_neg());
        let at = self.core_at(self.core.refused);
        let refused = self.e.load_word(at, 0);
        self.refuse_when(refused, retry);
    }

    pub(super) fn and(&mut self, value: E::Int, mask: u32) -> E::Int {
        let mask = self.e.int(mask);
        self.e.int_op(IntOp::And, value, mask)
    }
}
