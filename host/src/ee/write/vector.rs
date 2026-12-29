//! What the EE hands VU0's registers and takes from them. While the unit runs a program it has to come as far as the EE
//! first, which is the core's to see to.

use std::mem::offset_of;

use super::memory::QUAD_BYTES;
use super::{Block, Retry, gpr_at};
use crate::ee::REGS;
use crate::ee::decode::{Op, VuReg};
use crate::ee::plan::Step;
use crate::jit::emit::{Emit, IntOp};
use crate::vu::abi::{VI_VPU_STAT, VuRegs};

/// In the units' status: VU0 runs a program.
pub const VU0_RUNS: u32 = 1;

fn vf_at(reg: usize) -> usize { offset_of!(VuRegs, vf) + reg * 16 }
fn vi_at(reg: usize) -> usize { offset_of!(VuRegs, vi) + reg * 16 }

impl<E: Emit> Block<'_, E> {
    pub(super) fn vector_memory(&mut self, step: &Step, retry: Retry) {
        let word = step.word;
        let (at, odd) = self.place(word, 1);
        let vu = self.core_at(self.core.vu0);
        // Only in the one piece they always are.
        let (runs, address) = (self.vu0_runs(vu), self.address(word));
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

    /// QMFC2 and CFC2.
    pub(super) fn from_vu(&mut self, step: &Step, reg: VuReg) {
        let to = step.word.rt();
        let vu = self.core_at(self.core.vu0);
        let regs = self.e.pointer(REGS);
        let runs = self.vu0_runs(vu);
        self.e.split(runs);
        self.call_core_in_step(step);
        self.e.usually(None);
        match reg {
            _ if to == 0 => {}
            VuReg::Vector(reg) => {
                let value = self.e.load(vu, vf_at(reg));
                self.e.store(regs, gpr_at(to), value);
            }
            VuReg::Word(reg) => {
                let value = self.e.load_word(vu, vi_at(reg));
                let value = self.e.widen(value, true);
                self.e.store_long(regs, gpr_at(to), value);
            }
        }
        self.e.join(None);
        self.forget(to);
    }

    /// QMTC2 and CTC2. VF0 and VI0 stay what they are.
    pub(super) fn to_vu(&mut self, step: &Step, reg: VuReg) {
        let from = step.word.rt();
        let vu = self.core_at(self.core.vu0);
        let runs = self.vu0_runs(vu);
        match reg {
            VuReg::Vector(0) | VuReg::Word(0) => {
                self.e.split(runs);
                self.call_core_in_step(step);
                self.e.usually(None);
            }
            VuReg::Vector(reg) => {
                let value = self.quad_of(from);
                self.e.split(runs);
                self.call_core_in_step(step);
                self.e.usually(None);
                self.e.store(vu, vf_at(reg), value);
            }
            VuReg::Word(reg) => {
                let value = self.low(from);
                self.e.split(runs);
                self.call_core_in_step(step);
                self.e.usually(None);
                self.e.store_word(vu, vi_at(reg), value);
            }
        }
        self.e.join(None);
    }

    fn vu0_runs(&mut self, vu: E::Ptr) -> E::Int {
        let status = self.e.load_word(vu, vi_at(VI_VPU_STAT));
        self.and(status, VU0_RUNS)
    }

    /// Has the core's function do it with the cycles gone by counted, so that the unit comes as far.
    fn call_core_in_step(&mut self, step: &Step) {
        self.add_block_cycles(self.unpaid);
        self.call_core(step);
        self.add_block_cycles(self.unpaid.wrapping_neg());
    }
}
