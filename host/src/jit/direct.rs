//! `Emit` that carries the operations out as they come, one by one: what the back ends' code is tested against, on
//! whatever processor the tests run on.

use super::emit::{ClampedOp, Emit, FloatOp, IntOp, LaneOp, Lanes, LongOp, LongTest, POINTERS, Pointer, ShiftOp, Target, VecOp};

const SIGN: u32 = 0x8000_0000;
const EXPONENT: u32 = 0x7f80_0000;
const MAX_FLOAT: u32 = 0x7f7f_ffff;

/// After the block is left, and in the arm of a split not taken, nothing happens.
pub struct Direct {
    pub pointers: [*mut u8; POINTERS],
    pub number: u64,
    pub left: Option<Target>,
    /// Of the splits being written: whether the rare arm is the one taken, whether it is the one written, and its value.
    arms: Vec<(bool, bool, Option<u64>)>,
}

impl Direct {
    pub fn new(pointers: [*mut u8; POINTERS], number: u64) -> Direct { Direct { pointers, number, left: None, arms: Vec::new() } }

    fn runs(&self) -> bool { self.left.is_none() && self.arms.iter().all(|(rare, in_rare, _)| rare == in_rare) }

    fn read<T: Copy + Default>(&self, from: *mut u8, at: usize) -> T {
        if !self.runs() {
            return T::default();
        }
        // SAFETY: what the test gave, by offsets within it.
        unsafe { from.add(at).cast::<T>().read_unaligned() }
    }
    fn write<T>(&mut self, to: *mut u8, at: usize, value: T) {
        if self.runs() {
            // SAFETY: as `read`.
            unsafe { to.add(at).cast::<T>().write_unaligned(value) }
        }
    }
}

/// `value`, exact, as a float toward zero, denormals as zero.
fn chop(value: f64) -> u32 {
    let nearest = value as f32;
    let bits = if f64::from(nearest).abs() > value.abs() { nearest.to_bits() - 1 } else { nearest.to_bits() };
    let sign = if value.is_sign_negative() { SIGN } else { 0 };
    match bits & !SIGN {
        magnitude if magnitude >= EXPONENT => sign | MAX_FLOAT,
        magnitude if magnitude & EXPONENT == 0 => sign,
        _ => bits,
    }
}

/// `op` on each pair of lanes of so many bits, sign-extended; its low bits are the result's.
fn by_lanes(bits: u32, a: [u32; 4], b: [u32; 4], op: impl Fn(i64, i64) -> i64) -> [u32; 4] {
    let lane = |word: u32, at: u32| i64::from((word << (32 - bits - at)) as i32 >> (32 - bits));
    let kept = (1u64 << bits) - 1;
    std::array::from_fn(|i| (0..32 / bits).map(|n| n * bits).fold(0, |word, at| word | ((op(lane(a[i], at), lane(b[i], at)) as u64 & kept) as u32) << at))
}

fn flushed(word: u32) -> f64 { f64::from(f32::from_bits(if word & EXPONENT == 0 { word & SIGN } else { word })) }

fn add(a: u32, b: u32) -> u32 {
    let (a, b) = (flushed(a), flushed(b));
    let sum = a + b;
    // What double's rounding left out, by which it may have passed a float's boundary.
    let b_in_sum = sum - a;
    let error = (a - (sum - b_in_sum)) + (b - b_in_sum);
    let toward_zero = error != 0.0 && (error < 0.0) != (sum < 0.0);
    chop(if toward_zero { f64::from_bits(sum.to_bits() - 1) } else { sum })
}

impl Emit for Direct {
    type Vec = [u32; 4];
    type Int = u32;
    type Long = u64;
    type Ptr = *mut u8;

    fn start_block(&mut self, _index: usize) { self.left = None; }
    fn leave_when(&mut self, when: u32, exit: u32) {
        if when != 0 && self.runs() {
            self.left = Some(Target::Exit(exit));
        }
    }
    fn split(&mut self, rare: u32) { self.arms.push((rare != 0, true, None)); }
    fn usually(&mut self, rare: Option<u64>) {
        let arm = self.arms.last_mut().expect("after a split");
        (arm.1, arm.2) = (false, rare);
    }
    fn join(&mut self, usual: Option<u64>) -> Option<u64> {
        let (rare, _, given) = self.arms.pop().expect("after a split");
        if rare { given } else { usual }
    }
    fn go(&mut self, to: Target) {
        if self.runs() {
            self.left = Some(to);
        }
    }
    fn go_either(&mut self, when: u32, then: Target, otherwise: Target) { self.go(if when != 0 { then } else { otherwise }) }
    /// Never the one there: tests give empty slots.
    fn go_through(&mut self, _slot: *mut u8, _key: u32, exit: u32) { self.go(Target::Exit(exit)) }
    fn call_when(&mut self, when: u32, function: unsafe extern "C" fn()) {
        if when != 0 {
            self.call(function);
        }
    }
    fn call(&mut self, function: unsafe extern "C" fn()) {
        if self.runs() {
            // SAFETY: the test's own.
            unsafe { function() }
        }
    }
    fn pointer(&mut self, of: Pointer) -> *mut u8 { self.pointers[of.0] }
    fn number(&mut self) -> u64 { self.number }
    fn fixed(&mut self, address: usize) -> *mut u8 { address as *mut u8 }
    fn near(&mut self, of: Pointer, base: usize, address: usize) -> *mut u8 { self.pointers[of.0].wrapping_add(address.wrapping_sub(base)) }
    fn through(&mut self, map: *mut u8, address: u32) -> *mut u8 {
        let bias: usize = self.read(map, (address >> 12) as usize * size_of::<usize>());
        bias.wrapping_add(address as usize) as *mut u8
    }
    fn is_nowhere(&mut self, place: *mut u8) -> u32 { ((place as isize) < 0).into() }
    fn offset(&mut self, from: *mut u8, bytes: u32) -> *mut u8 { from.wrapping_add(bytes as usize) }
    fn choose(&mut self, when: u32, then: *mut u8, otherwise: *mut u8) -> *mut u8 { if when != 0 { then } else { otherwise } }
    fn load(&mut self, from: *mut u8, at: usize) -> [u32; 4] { self.read(from, at) }
    fn store(&mut self, to: *mut u8, at: usize, value: [u32; 4]) { self.write(to, at, value) }
    fn load_words(&mut self, from: *mut u8, at: usize) -> [u32; 4] { self.read(from, at) }
    fn load_long(&mut self, from: *mut u8, at: usize) -> u64 { self.read(from, at) }
    fn store_long(&mut self, to: *mut u8, at: usize, value: u64) { self.write(to, at, value) }
    fn load_word(&mut self, from: *mut u8, at: usize) -> u32 { self.read(from, at) }
    fn store_word(&mut self, to: *mut u8, at: usize, value: u32) { self.write(to, at, value) }
    fn load_half(&mut self, from: *mut u8, at: usize) -> u32 { self.read::<u16>(from, at).into() }
    fn store_half(&mut self, to: *mut u8, at: usize, value: u32) { self.write(to, at, value as u16) }
    fn load_byte(&mut self, from: *mut u8, at: usize) -> u32 { self.read::<u8>(from, at).into() }
    fn store_byte(&mut self, to: *mut u8, at: usize, value: u32) { self.write(to, at, value as u8) }
    fn int(&mut self, value: u32) -> u32 { value }
    fn int_op(&mut self, op: IntOp, a: u32, b: u32) -> u32 {
        match op {
            IntOp::Add => a.wrapping_add(b),
            IntOp::Sub => a.wrapping_sub(b),
            IntOp::And => a & b,
            IntOp::Or => a | b,
            IntOp::Shl => a.wrapping_shl(b),
            IntOp::Shr => a.wrapping_shr(b),
            IntOp::Sar => (a as i32).wrapping_shr(b) as u32,
            IntOp::Equal => (a == b).into(),
            IntOp::NotEqual => (a != b).into(),
            IntOp::Less => ((a as i32) < b as i32).into(),
        }
    }
    fn long(&mut self, value: u64) -> u64 { value }
    fn long_op(&mut self, op: LongOp, a: u64, b: u64) -> u64 {
        match op {
            LongOp::Add => a.wrapping_add(b),
            LongOp::Sub => a.wrapping_sub(b),
            LongOp::And => a & b,
            LongOp::Or => a | b,
            LongOp::Xor => a ^ b,
            LongOp::Shl => a.wrapping_shl(b as u32),
            LongOp::Shr => a.wrapping_shr(b as u32),
            LongOp::Sar => (a as i64).wrapping_shr(b as u32) as u64,
            LongOp::Mul => a.wrapping_mul(b),
            LongOp::AddDoubles => (f64::from_bits(a) + f64::from_bits(b)).to_bits(),
            LongOp::MulDoubles => (f64::from_bits(a) * f64::from_bits(b)).to_bits(),
        }
    }
    fn long_test(&mut self, test: LongTest, a: u64, b: u64) -> u32 {
        let holds = match test {
            LongTest::Equal => a == b,
            LongTest::NotEqual => a != b,
            LongTest::Less => (a as i64) < b as i64,
            LongTest::AtLeast => a as i64 >= b as i64,
            LongTest::LessUnsigned => a < b,
            LongTest::AtLeastUnsigned => a >= b,
        };
        holds.into()
    }
    fn long_pick(&mut self, when: u32, a: u64, b: u64) -> u64 { if when != 0 { a } else { b } }
    fn low(&mut self, of: u64) -> u32 { of as u32 }
    fn widen(&mut self, value: u32, signed: bool) -> u64 { if signed { i64::from(value as i32) as u64 } else { value.into() } }
    fn float_to_double(&mut self, word: u32) -> u64 { f64::from(f32::from_bits(word)).to_bits() }
    fn vec(&mut self, lanes: [u32; 4]) -> [u32; 4] { lanes }
    fn splat(&mut self, value: u32) -> [u32; 4] { [value; 4] }
    fn lane(&mut self, from: [u32; 4], lane: u8) -> u32 { from[lane as usize] }
    fn lanes(&mut self, from: [u32; 4], order: [u8; 4]) -> [u32; 4] { order.map(|lane| from[lane as usize]) }
    fn blend(&mut self, lanes: u8, a: [u32; 4], b: [u32; 4]) -> [u32; 4] { std::array::from_fn(|i| if lanes >> (3 - i) & 1 != 0 { a[i] } else { b[i] }) }
    fn pick(&mut self, mask: [u32; 4], a: [u32; 4], b: [u32; 4]) -> [u32; 4] { std::array::from_fn(|i| mask[i] & a[i] | !mask[i] & b[i]) }
    fn vec_op(&mut self, op: VecOp, a: [u32; 4], b: [u32; 4]) -> [u32; 4] {
        std::array::from_fn(|i| match op {
            VecOp::And => a[i] & b[i],
            VecOp::Or => a[i] | b[i],
            VecOp::Xor => a[i] ^ b[i],
        })
    }
    fn lane_op(&mut self, op: LaneOp, lanes: Lanes, a: [u32; 4], b: [u32; 4]) -> [u32; 4] {
        let bits = match lanes {
            Lanes::Bytes => 8,
            Lanes::Halves => 16,
            Lanes::Words => 32,
        };
        let all = (1 << bits) - 1;
        by_lanes(bits, a, b, |a, b| match op {
            LaneOp::Add => a + b,
            LaneOp::Sub => a - b,
            LaneOp::Equal => -i64::from(a == b),
            LaneOp::Greater => -i64::from(a > b),
            LaneOp::Min => a.min(b),
            LaneOp::Max => a.max(b),
            LaneOp::MinUnsigned => (a & all).min(b & all),
        })
    }
    fn clamped(&mut self, op: ClampedOp, bytes: bool, a: [u32; 4], b: [u32; 4]) -> [u32; 4] {
        let bits = if bytes { 8 } else { 16 };
        let (end, all) = (1 << (bits - 1), (1 << bits) - 1);
        by_lanes(bits, a, b, |a, b| match op {
            ClampedOp::Add => (a + b).clamp(-end, end - 1),
            ClampedOp::Sub => (a - b).clamp(-end, end - 1),
            ClampedOp::AddUnsigned => ((a & all) + (b & all)).min(all),
            ClampedOp::SubUnsigned => ((a & all) - (b & all)).max(0),
        })
    }
    fn shifted(&mut self, op: ShiftOp, halves: bool, a: [u32; 4], by: u32) -> [u32; 4] {
        let bits = if halves { 16 } else { 32 };
        by_lanes(bits, a, a, |a, _| match op {
            ShiftOp::Left => a << by,
            ShiftOp::Right => (a & ((1 << bits) - 1)) >> by,
            ShiftOp::RightSigned => a >> by,
        })
    }
    fn bytes(&mut self, a: [u32; 4], b: [u32; 4], order: [u8; 16]) -> [u32; 4] {
        let byte = |at: u8| {
            let from = if at < 16 { a } else { b };
            from[(at % 16 / 4) as usize] >> (at % 4 * 8) & 0xff
        };
        std::array::from_fn(|i| (0..4).fold(0, |word, k| word | byte(order[i * 4 + k]) << (k * 8)))
    }
    fn signs(&mut self, of: [u32; 4]) -> [u32; 4] { of.map(|w| (w as i32 >> 31) as u32) }
    fn any(&mut self, of: [u32; 4]) -> u32 { of.iter().any(|w| *w != 0).into() }
    fn sign_bits(&mut self, of: [u32; 4]) -> u32 { of.iter().enumerate().fold(0, |bits, (i, w)| bits | (w >> 31) << i) }
    fn operand(&mut self, word: [u32; 4]) -> [u32; 4] { word.map(|w| if w & EXPONENT == EXPONENT { w & SIGN | MAX_FLOAT } else { w }) }
    fn float(&mut self, op: FloatOp, a: [u32; 4], b: [u32; 4]) -> [u32; 4] {
        std::array::from_fn(|i| match op {
            FloatOp::Add => add(a[i], b[i]),
            FloatOp::Sub => add(a[i], b[i] ^ SIGN),
            FloatOp::Mul => chop(flushed(a[i]) * flushed(b[i])),
        })
    }
    fn scale(&mut self, a: [u32; 4], by: f32) -> [u32; 4] { a.map(|w| chop(flushed(w) * f64::from(by))) }
    fn int_to_float(&mut self, a: [u32; 4]) -> [u32; 4] { a.map(|w| chop(f64::from(w as i32))) }
    fn float_to_int(&mut self, a: [u32; 4]) -> [u32; 4] { a.map(|w| flushed(w) as i32 as u32) }
}

/// The units' rounding on this thread while it lives: toward zero, denormals as zero.
pub struct UnitRounding(u64);

impl UnitRounding {
    #[cfg(target_arch = "x86_64")]
    fn set(control: u64) -> u64 {
        let (mut before, new) = (0u32, control as u32);
        // SAFETY: reads and writes MXCSR; the tests' floats between are the written code's alone, or exact.
        unsafe { std::arch::asm!("stmxcsr [{}]", "ldmxcsr [{}]", in(reg) &mut before, in(reg) &new) };
        before.into()
    }
    #[cfg(target_arch = "aarch64")]
    fn set(control: u64) -> u64 {
        let before: u64;
        // SAFETY: as x86-64's, of FPCR.
        unsafe { std::arch::asm!("mrs {}, fpcr", "msr fpcr, {}", out(reg) before, in(reg) control) };
        before
    }

    pub fn new() -> UnitRounding {
        // Exceptions masked, rounding toward zero, results and operands flushed; FPCR's rounding and flush.
        UnitRounding(Self::set(if cfg!(target_arch = "x86_64") { 0x1f80 | 3 << 13 | 1 << 15 | 1 << 6 } else { 3 << 22 | 1 << 24 }))
    }
}

impl Drop for UnitRounding {
    fn drop(&mut self) { Self::set(self.0); }
}

