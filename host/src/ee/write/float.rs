//! The FPU's sums, products and comparisons, the same to the bit as the core's ps2float.c. The console's floats have no
//! infinity, no NaN and no denormal, and it cuts what doesn't fit where IEEE would round. A sum or product of two floats
//! is exact in a double, whatever the processor's rounding: what is left is to cut it. What is rare is the core's: zeros,
//! the greatest exponent, results out of range, and the products its multiplier gets wrong.

use super::{Block, FLAGS};
use crate::ee::FPU;
use crate::ee::decode::{Compare, FloatOp};
use crate::ee::plan::Step;
use crate::jit::emit::{Emit, IntOp, LongOp, LongTest};

const SIGN: u32 = 0x8000_0000;
/// A float's mantissa bits, and its exponent once they are shifted out.
const MANTISSA_BITS: u32 = 23;
const EXPONENT: u32 = 0xff;
/// Of a float moved up to where a double has its mantissa: how far that is, and what its exponent lacks there.
const DOUBLE_SHIFT: u64 = 29;
const DOUBLE_BIAS: u64 = (1023 - 127) << MANTISSA_BITS;
/// A difference of exponents from which the lesser number doesn't count.
const FAR: u32 = 25;
/// Of a product as a double, those bits right under what a float keeps of which one set means that the console's
/// multiplier, which may leave out bit 15 of the whole product, gets the float right all the same.
const PRODUCT_SAFE: u64 = 0x7f << 22;
/// A second factor without any of these never has it leave out that bit.
const FACTOR_RECODED: u32 = 0xffff;
const FLAG_OVERFLOW: u32 = 0x8000;
const FLAG_COMPARED_SHIFT: u32 = 23;

/// A float's word, its exponent, and 1 when it isn't for the code here.
struct Number<E: Emit> {
    word: E::Int,
    exponent: E::Int,
    rare: E::Int,
}

impl<E: Emit> Block<'_, E> {
    /// `op` of the registers at `a` and `b`, after which the accumulator may be added to a product, to `to`.
    pub(super) fn float(&mut self, step: &Step, op: FloatOp, to: usize, a: usize, b: usize) {
        let fpu = self.e.pointer(FPU);
        let (a, b) = (self.e.load_word(fpu, a), self.e.load_word(fpu, b));
        let (a, b) = (self.number(a), self.number(b));
        let (value, rare) = match op {
            FloatOp::Add => self.sum(a, b),
            FloatOp::Sub => {
                let b = self.negative(b);
                self.sum(a, b)
            }
            FloatOp::Mul => self.product(a, b),
            FloatOp::AddProduct { accumulator, subtracts } => {
                let accumulator = self.e.load_word(fpu, accumulator);
                let accumulator = self.number(accumulator);
                let (product, rare) = self.product(a, b);
                let mut product = self.number(product);
                if subtracts {
                    product = self.negative(product);
                }
                let (value, also_rare) = self.sum(accumulator, product);
                (value, self.e.int_op(IntOp::Or, rare, also_rare))
            }
        };
        self.e.split(rare);
        self.call_core(step);
        self.e.usually(None);
        self.e.store_word(fpu, to, value);
        let flags = self.e.load_word(fpu, FLAGS);
        let flags = self.and(flags, !FLAG_OVERFLOW);
        self.e.store_word(fpu, FLAGS, flags);
        self.e.join(None);
    }

    /// The comparison's flag, of the registers at `a` and `b`.
    pub(super) fn compare_floats(&mut self, compare: Compare, a: usize, b: usize) {
        let fpu = self.e.pointer(FPU);
        let (a, b) = (self.e.load_word(fpu, a), self.e.load_word(fpu, b));
        let (a, b) = (self.in_order(a), self.in_order(b));
        let holds = match compare {
            Compare::Equal => self.e.long_test(LongTest::Equal, a, b),
            Compare::Less => self.e.long_test(LongTest::Less, a, b),
            Compare::LessOrEqual => self.e.long_test(LongTest::AtLeast, b, a),
        };
        let shift = self.e.int(FLAG_COMPARED_SHIFT);
        let flag = self.e.int_op(IntOp::Shl, holds, shift);
        let flags = self.e.load_word(fpu, FLAGS);
        let flags = self.and(flags, !(1 << FLAG_COMPARED_SHIFT));
        let flags = self.e.int_op(IntOp::Or, flags, flag);
        self.e.store_word(fpu, FLAGS, flags);
    }

    /// A float as an integer that compares as it does, denormals as zero.
    fn in_order(&mut self, word: E::Int) -> E::Long {
        let exponent = self.and(word, EXPONENT << MANTISSA_BITS);
        let none = self.e.int(0);
        let is_zero = self.e.int_op(IntOp::Equal, exponent, none);
        let (zero, bits, signed) = (self.e.long(0), self.e.long(63), self.e.widen(word, true));
        let signs = self.e.long_op(LongOp::Sar, signed, bits);
        let magnitude = self.e.long((!SIGN).into());
        let flips = self.e.long_op(LongOp::And, signs, magnitude);
        let ordered = self.e.long_op(LongOp::Xor, signed, flips);
        self.e.long_pick(is_zero, zero, ordered)
    }

    fn number(&mut self, word: E::Int) -> Number<E> {
        let shift = self.e.int(MANTISSA_BITS);
        let exponent = self.e.int_op(IntOp::Shr, word, shift);
        let exponent = self.and(exponent, EXPONENT);
        // The least and the greatest exponent, and no other, have none of these bits after one is added.
        let one = self.e.int(1);
        let next = self.e.int_op(IntOp::Add, exponent, one);
        let within = self.and(next, EXPONENT - 1);
        let none = self.e.int(0);
        let rare = self.e.int_op(IntOp::Equal, within, none);
        Number { word, exponent, rare }
    }

    /// Adding a sign bit flips it.
    fn negative(&mut self, of: Number<E>) -> Number<E> {
        let sign = self.e.int(SIGN);
        Number { word: self.e.int_op(IntOp::Add, of.word, sign), ..of }
    }

    /// The sum, and whether it is the core's to do. The console aligns the lesser number with a single bit more than
    /// the greater one has.
    fn sum(&mut self, a: Number<E>, b: Number<E>) -> (E::Int, E::Int) {
        let ahead = self.e.int_op(IntOp::Sub, a.exponent, b.exponent);
        let behind = self.e.int_op(IntOp::Sub, b.exponent, a.exponent);
        let (a_word, b_word) = (self.aligned(a.word, behind), self.aligned(b.word, ahead));
        let (a_wide, b_wide) = (self.e.float_to_double(a_word), self.e.float_to_double(b_word));
        let sum = self.e.long_op(LongOp::AddDoubles, a_wide, b_wide);
        let (sum, out) = self.cut(sum);
        let far = self.e.int(FAR - 1);
        let (a_far, b_far) = (self.e.int_op(IntOp::Less, far, ahead), self.e.int_op(IntOp::Less, far, behind));
        (sum, self.either(&[a.rare, b.rare, a_far, b_far, out]))
    }

    /// `word` without the bits that fall off when its exponent is `behind` the other's by more than one.
    fn aligned(&mut self, word: E::Int, behind: E::Int) -> E::Int {
        let (one, sign_shift) = (self.e.int(1), self.e.int(31));
        let off = self.e.int_op(IntOp::Sub, behind, one);
        let signs = self.e.int_op(IntOp::Sar, off, sign_shift);
        let kept = self.e.int(u32::MAX);
        let kept = self.e.int_op(IntOp::Shl, kept, off);
        let kept = self.e.int_op(IntOp::Or, kept, signs);
        self.e.int_op(IntOp::And, word, kept)
    }

    /// The product, and whether it is the core's to do.
    fn product(&mut self, a: Number<E>, b: Number<E>) -> (E::Int, E::Int) {
        let (a_wide, b_wide) = (self.e.float_to_double(a.word), self.e.float_to_double(b.word));
        let product = self.e.long_op(LongOp::MulDoubles, a_wide, b_wide);
        let (safe, zero) = (self.e.long(PRODUCT_SAFE), self.e.long(0));
        let under = self.e.long_op(LongOp::And, product, safe);
        let unsafe_product = self.e.long_test(LongTest::Equal, under, zero);
        let recoded = self.and(b.word, FACTOR_RECODED);
        let none = self.e.int(0);
        let recoded = self.e.int_op(IntOp::NotEqual, recoded, none);
        let wrong = self.e.int_op(IntOp::And, unsafe_product, recoded);
        let (product, out) = self.cut(product);
        (product, self.either(&[a.rare, b.rare, wrong, out]))
    }

    /// A double as a float, cut, and whether it is out of the floats' range.
    fn cut(&mut self, double: E::Long) -> (E::Int, E::Int) {
        let half = self.e.long(32);
        let high = self.e.long_op(LongOp::Shr, double, half);
        let high = self.e.low(high);
        let sign = self.and(high, SIGN);
        let (one, shift) = (self.e.long(1), self.e.long(DOUBLE_SHIFT + 1));
        let magnitude = self.e.long_op(LongOp::Shl, double, one);
        let magnitude = self.e.long_op(LongOp::Shr, magnitude, shift);
        let bias = self.e.long(DOUBLE_BIAS);
        let magnitude = self.e.long_op(LongOp::Sub, magnitude, bias);
        // Exponents 1 to 255, whatever is below them wrapping round.
        let least = self.e.long(1 << MANTISSA_BITS);
        let above = self.e.long_op(LongOp::Sub, magnitude, least);
        let range = self.e.long(u64::from(EXPONENT) << MANTISSA_BITS);
        let out = self.e.long_test(LongTest::AtLeastUnsigned, above, range);
        let magnitude = self.e.low(magnitude);
        (self.e.int_op(IntOp::Or, magnitude, sign), out)
    }

    fn either(&mut self, of: &[E::Int]) -> E::Int {
        of.iter().copied().reduce(|a, b| self.e.int_op(IntOp::Or, a, b)).expect("one at least")
    }
}
