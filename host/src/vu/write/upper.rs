//! The upper half of a pair: vector arithmetic and its flags.

use crate::vu::decode::{Against, Fields, Sum, Upper};
use crate::jit::emit::{Emit, FloatOp, IntOp, LaneOp, Lanes, VecOp};
use crate::vu::pipes::NO_FLAG_LANE;

use super::{Block, Pending, Written, XYZW};

const SIGN: u32 = 0x8000_0000;
/// The lanes an outer product gives.
const XYZ: u8 = 0b1110;

impl<E: Emit> Block<'_, E> {
    pub(super) fn upper(&mut self, op: Upper, f: Fields) -> Option<Pending<E>> {
        match op {
            Upper::Nop => None,
            Upper::Fmac { sum, against, to_acc } => {
                let ft = self.against_operand(against, f);
                let fs = self.vf_operand(f.fs());
                let value = self.sum(sum, fs, ft);
                let nothing = self.e.vec([NO_FLAG_LANE; 4]);
                let flag = if f.lanes() == XYZW { value } else { self.e.blend(f.lanes(), value, nothing) };
                self.raise(flag);
                Some(Pending { to: Some(if to_acc { Written::Acc } else { Written::Vf(f.fd()) }), value, lanes: f.lanes(), is_operand: true })
            }
            Upper::Outer { sum, to_acc } => {
                let (fs, ft) = (self.vf_operand(f.fs()), self.vf_operand(f.ft()));
                let (fs, ft) = (self.e.lanes(fs, [1, 2, 0, 3]), self.e.lanes(ft, [2, 0, 1, 3]));
                let value = self.sum(sum, fs, ft);
                // The flags of w stay the last result's.
                let before = self.flag(self.latest);
                let flag = self.e.blend(XYZ, value, before);
                self.raise(flag);
                Some(Pending { to: Some(if to_acc { Written::Acc } else { Written::Vf(f.fd()) }), value, lanes: XYZ, is_operand: true })
            }
            Upper::Larger(against) => self.ordered(against, f, LaneOp::Max, LaneOp::Min),
            Upper::Smaller(against) => self.ordered(against, f, LaneOp::Min, LaneOp::Max),
            Upper::Abs => {
                let fs = self.vf(f.fs());
                let magnitude = self.e.vec([!SIGN; 4]);
                let value = self.e.vec_op(VecOp::And, fs, magnitude);
                self.to_ft(f, value)
            }
            Upper::Itof(fraction) => {
                let fs = self.vf(f.fs());
                let value = self.e.int_to_float(fs);
                let value = if fraction == 0 { value } else { self.e.scale(value, 1.0 / (1u32 << fraction) as f32) };
                self.to_ft(f, value)
            }
            Upper::Ftoi(fraction) => {
                let fs = self.vf_operand(f.fs());
                let scaled = if fraction == 0 { fs } else { self.e.scale(fs, (1u32 << fraction) as f32) };
                let value = self.e.float_to_int(scaled);
                self.to_ft(f, value)
            }
            Upper::Clip => {
                self.judge_clip(f);
                None
            }
        }
    }

    pub(super) fn to_ft(&self, f: Fields, value: E::Vec) -> Option<Pending<E>> {
        Some(Pending { to: Some(Written::Vf(f.ft())), value, lanes: f.lanes(), is_operand: false })
    }

    /// The second operand as `Emit::float` takes it.
    pub(super) fn against_operand(&mut self, against: Against, f: Fields) -> E::Vec {
        match against {
            Against::Ft => self.vf_operand(f.ft()),
            Against::FtLane(lane) => {
                let ft = self.vf_operand(f.ft());
                self.e.lanes(ft, [lane; 4])
            }
            Against::I => {
                let i = self.i();
                self.e.operand(i)
            }
            Against::Q => {
                let q = self.q();
                self.e.operand(q)
            }
        }
    }

    pub(super) fn sum(&mut self, sum: Sum, fs: E::Vec, ft: E::Vec) -> E::Vec {
        match sum {
            Sum::Add => self.e.float(FloatOp::Add, fs, ft),
            Sum::Sub => self.e.float(FloatOp::Sub, fs, ft),
            Sum::Mul => self.e.float(FloatOp::Mul, fs, ft),
            Sum::Madd | Sum::Msub => {
                let product = self.e.float(FloatOp::Mul, fs, ft);
                let acc = self.acc_operand();
                self.e.float(if sum == Sum::Madd { FloatOp::Add } else { FloatOp::Sub }, acc, product)
            }
        }
    }

    /// A result's flags are the last computed; computing any clears the divider's.
    pub(super) fn raise(&mut self, flag: E::Vec) {
        self.latest = self.flags.len();
        self.flags.push(Some(flag));
        self.divider = Some(self.e.int(0));
    }

    /// Floats order as the integers their words are, two negative ones the other way round.
    pub(super) fn ordered(&mut self, against: Against, f: Fields, op: LaneOp, of_negatives: LaneOp) -> Option<Pending<E>> {
        let a = self.vf(f.fs());
        let b = match against {
            Against::Ft => self.vf(f.ft()),
            Against::FtLane(lane) => {
                let ft = self.vf(f.ft());
                self.e.lanes(ft, [lane; 4])
            }
            Against::I => self.i(),
            Against::Q => self.q(),
        };
        let both = self.e.vec_op(VecOp::And, a, b);
        let negative = self.e.signs(both);
        let (value, negatives) = (self.e.lane_op(op, Lanes::Words, a, b), self.e.lane_op(of_negatives, Lanes::Words, a, b));
        let value = self.e.pick(negative, negatives, value);
        Some(Pending { to: Some(Written::Vf(f.fd())), value, lanes: f.lanes(), is_operand: false })
    }

    /// CLIP: which of x, y and z lie beyond ±|w|. A denormal w counts as the largest one.
    pub(super) fn judge_clip(&mut self, f: Fields) {
        let ft = self.vf(f.ft());
        let w = self.e.lanes(ft, [3; 4]);
        let magnitude = self.e.vec([!SIGN; 4]);
        let w = self.e.vec_op(VecOp::And, w, magnitude);
        let largest_denormal = self.e.vec([0x007f_ffff; 4]);
        let bound = self.e.lane_op(LaneOp::Max, Lanes::Words, w, largest_denormal);
        let fs = self.vf(f.fs());
        let above = self.e.lane_op(LaneOp::Greater, Lanes::Words, fs, bound);
        let sign = self.e.vec([SIGN; 4]);
        let opposite = self.e.vec_op(VecOp::Xor, fs, sign);
        let below = self.e.lane_op(LaneOp::Greater, Lanes::Words, opposite, bound);
        // Bits +x, -x, +y, -y, +z, -z: each lane's own two, gathered by adding the lanes up.
        let above_bits = self.e.vec([0x01, 0x04, 0x10, 0]);
        let below_bits = self.e.vec([0x02, 0x08, 0x20, 0]);
        let above = self.e.vec_op(VecOp::And, above, above_bits);
        let below = self.e.vec_op(VecOp::And, below, below_bits);
        let bits = self.e.vec_op(VecOp::Or, above, below);
        let swapped = self.e.lanes(bits, [2, 3, 0, 1]);
        let bits = self.e.vec_op(VecOp::Or, bits, swapped);
        let swapped = self.e.lanes(bits, [1, 0, 3, 2]);
        let bits = self.e.vec_op(VecOp::Or, bits, swapped);
        let bits = self.e.lane(bits, 0);
        let before = self.clip(self.latest_clip);
        let shifted = self.shl(before, 6);
        let shifted = self.and(shifted, 0xff_ffff);
        let value = self.e.int_op(IntOp::Or, shifted, bits);
        self.latest_clip = self.clips.len();
        self.clips.push(Some(value));
    }
}
