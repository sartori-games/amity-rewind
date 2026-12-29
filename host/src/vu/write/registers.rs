//! A block's registers and flags: read from memory once, kept in values, and put back where something needs them.

use std::mem::offset_of;

use crate::vu::abi::{self, VuRegs};
use crate::vu::emit::{Emit, IntOp, Pointer, VecOp};
use crate::vu::pipes::{Carry, STATUS_KEPT};
use crate::vu::plan::Step;

use super::{Block, Held, Pending, Written, XYZW, clip_at, flag_at, vf_at, vi_at};

impl<E: Emit> Block<'_, E> {
    pub(super) fn vf(&mut self, reg: usize) -> E::Vec {
        if let Some(held) = self.vf[reg] {
            return held.value;
        }
        let unit = self.e.pointer(Pointer::Unit);
        let value = self.e.load(unit, vf_at(reg));
        self.vf[reg] = Some(Held { value, dirty: false });
        value
    }

    pub(super) fn vf_operand(&mut self, reg: usize) -> E::Vec {
        if let Some(value) = self.operands[reg] {
            return value;
        }
        let word = self.vf(reg);
        let value = self.e.operand(word);
        self.operands[reg] = Some(value);
        value
    }

    pub(super) fn acc(&mut self) -> E::Vec {
        if let Some(held) = self.acc {
            return held.value;
        }
        let unit = self.e.pointer(Pointer::Unit);
        let value = self.e.load(unit, offset_of!(VuRegs, acc));
        self.acc = Some(Held { value, dirty: false });
        value
    }

    pub(super) fn acc_operand(&mut self) -> E::Vec {
        if let Some(value) = self.acc_operand {
            return value;
        }
        let word = self.acc();
        let value = self.e.operand(word);
        self.acc_operand = Some(value);
        value
    }

    /// Writes `lanes` of a vector register. VF0 never changes.
    pub(super) fn write_vf(&mut self, reg: usize, lanes: u8, value: E::Vec) {
        self.commit(Pending { to: Some(Written::Vf(reg)), value, lanes, is_operand: false });
    }

    pub(super) fn commit(&mut self, p: Pending<E>) {
        let Some(to) = p.to else { return };
        if to == Written::Vf(0) || p.lanes == 0 {
            return;
        }
        let whole = p.lanes == XYZW;
        let value = if whole {
            p.value
        } else {
            let before = match to {
                Written::Vf(reg) => self.vf(reg),
                Written::Acc => self.acc(),
            };
            self.e.blend(p.lanes, p.value, before)
        };
        let operand_before = match to {
            Written::Vf(reg) => self.operands[reg],
            Written::Acc => self.acc_operand,
        };
        // A register known to hold operands alone goes on doing so when the lanes written are ones.
        let operand = match operand_before {
            _ if !p.is_operand => None,
            _ if whole => Some(value),
            Some(before) => Some(self.e.blend(p.lanes, p.value, before)),
            None => None,
        };
        let held = Some(Held { value, dirty: true });
        match to {
            Written::Vf(reg) => (self.vf[reg], self.operands[reg]) = (held, operand),
            Written::Acc => (self.acc, self.acc_operand) = (held, operand),
        }
    }

    /// Unsigned, 16 bits.
    pub(super) fn vi(&mut self, reg: usize) -> E::Int {
        if let Some(held) = self.vi[reg] {
            return held.value;
        }
        let unit = self.e.pointer(Pointer::Unit);
        let value = self.e.load_half(unit, vi_at(reg));
        self.vi[reg] = Some(Held { value, dirty: false });
        value
    }

    /// Writes the low half of `value`. VI0 never changes.
    pub(super) fn write_vi(&mut self, reg: usize, value: E::Int) {
        if reg == 0 {
            return;
        }
        let half = self.e.int(0xffff);
        let value = self.e.int_op(IntOp::And, value, half);
        self.vi[reg] = Some(Held { value, dirty: true });
    }

    /// What a branch reads: the register as it was, when it was written right before.
    pub(super) fn vi_of_branch(&mut self, reg: usize, step: &Step) -> E::Int {
        if step.reads_old.map(usize::from) == Some(reg) { self.old_value() } else { self.vi(reg) }
    }

    pub(super) fn old_value(&mut self) -> E::Int {
        if let Some(held) = self.old {
            return held.value;
        }
        let unit = self.e.pointer(Pointer::Unit);
        let value = self.e.load_word(unit, offset_of!(VuRegs, vi_old));
        self.old = Some(Held { value, dirty: false });
        value
    }

    pub(super) fn i(&mut self) -> E::Vec {
        if let Some(value) = self.i {
            return value;
        }
        let value = self.splat_vi(abi::VI_I);
        self.i = Some(value);
        value
    }

    pub(super) fn q(&mut self) -> E::Vec {
        if let Some(value) = self.q {
            return value;
        }
        let value = self.splat_vi(abi::VI_Q);
        self.q = Some(value);
        value
    }

    pub(super) fn splat_vi(&mut self, reg: usize) -> E::Vec {
        let unit = self.e.pointer(Pointer::Unit);
        let word = self.e.load_word(unit, vi_at(reg));
        self.e.splat(word)
    }

    // Flags.

    pub(super) fn flag(&mut self, id: usize) -> E::Vec {
        if let Some(value) = self.flags[id] {
            return value;
        }
        let carry = self.e.pointer(Pointer::Carry);
        let value = self.e.load(carry, flag_at(id));
        self.flags[id] = Some(value);
        value
    }

    pub(super) fn clip(&mut self, id: usize) -> E::Int {
        if let Some(value) = self.clips[id] {
            return value;
        }
        let carry = self.e.pointer(Pointer::Carry);
        let value = self.e.load_word(carry, clip_at(id));
        self.clips[id] = Some(value);
        value
    }

    /// The signs of every flag landed so far, and the least of them doubled.
    pub(super) fn sticky(&mut self) -> (E::Vec, E::Vec) {
        if let Some(both) = self.sticky {
            return both;
        }
        let carry = self.e.pointer(Pointer::Carry);
        let both = (self.e.load(carry, offset_of!(Carry, signs)), self.e.load(carry, offset_of!(Carry, least)));
        self.sticky = Some(both);
        both
    }

    /// Clears a unit's `enable`, its first word.
    pub(super) fn disable(&mut self, entry: usize) {
        let unit = self.e.pointer(Pointer::Unit);
        let zero = self.e.int(0);
        self.e.store_word(unit, entry, zero);
    }

    pub(super) fn and(&mut self, value: E::Int, mask: u32) -> E::Int {
        let mask = self.e.int(mask);
        self.e.int_op(IntOp::And, value, mask)
    }

    pub(super) fn shl(&mut self, value: E::Int, by: u32) -> E::Int {
        let by = self.e.int(by);
        self.e.int_op(IntOp::Shl, value, by)
    }

    /// 1 when any of the lanes, doubled, is zero.
    pub(super) fn any_zero(&mut self, doubled: E::Vec) -> E::Int {
        let zero = self.e.vec([0; 4]);
        let zeros = self.e.vec_op(VecOp::Equal, doubled, zero);
        self.any_sign(zeros)
    }

    pub(super) fn any_sign(&mut self, of: E::Vec) -> E::Int {
        let bits = self.e.sign_bits(of);
        let none = self.e.int(0);
        self.e.int_op(IntOp::NotEqual, bits, none)
    }

    /// The MAC flags programs read: a lane each, x highest, of zeros and above them of signs.
    pub(super) fn mac(&mut self) -> E::Int {
        let flag = self.flag(self.landed);
        let backwards = self.e.lanes(flag, [3, 2, 1, 0]);
        let doubled = self.e.vec_op(VecOp::Add, backwards, backwards);
        let zero = self.e.vec([0; 4]);
        let zeros = self.e.vec_op(VecOp::Equal, doubled, zero);
        let zeros = self.e.sign_bits(zeros);
        let signs = self.e.sign_bits(backwards);
        let signs = self.shl(signs, 4);
        self.e.int_op(IntOp::Or, zeros, signs)
    }

    /// The status flags programs read: the last landed result's zero and sign, the divider's, and the sticky ones.
    pub(super) fn status(&mut self) -> E::Int {
        let flag = self.flag(self.landed);
        let (signs, least) = self.sticky();
        let doubled = self.e.vec_op(VecOp::Add, flag, flag);
        let bits = [(self.any_zero(doubled), 0), (self.any_sign(flag), 1), (self.any_zero(least), 6), (self.any_sign(signs), 7)];
        let unit = self.e.pointer(Pointer::Unit);
        let kept = self.e.load_word(unit, vi_at(abi::VI_STATUS));
        let mut status = self.and(kept, STATUS_KEPT);
        for (bit, at) in bits {
            let bit = self.shl(bit, at);
            status = self.e.int_op(IntOp::Or, status, bit);
        }
        status
    }

    pub(super) fn put_back_vf(&mut self, reg: usize) {
        if let Some(Held { value, dirty: true }) = self.vf[reg] {
            let unit = self.e.pointer(Pointer::Unit);
            self.e.store(unit, vf_at(reg), value);
            self.vf[reg] = Some(Held { value, dirty: false });
        }
    }

    pub(super) fn put_back_vi(&mut self, reg: usize) {
        if let Some(Held { value, dirty: true }) = self.vi[reg] {
            let unit = self.e.pointer(Pointer::Unit);
            self.e.store_half(unit, vi_at(reg), value);
            self.vi[reg] = Some(Held { value, dirty: false });
        }
    }
}
