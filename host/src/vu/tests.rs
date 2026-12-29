//! The computer's code against the same blocks carried out one operation at a time: the back end's part of
//! computing what the interpreter does, on whatever processor the tests run on. The rest, that the blocks themselves
//! compute it, takes the core (check.rs).

use std::sync::atomic::{AtomicU32, Ordering};

use super::abi::{self, HalfFacts, VuRegs, pipe};
use super::backend::Backend;
use super::decode::{self, Fields, Lower, Upper};
use super::emit::{Emit, FloatOp, IntOp, POINTERS, Pointer, Target, VecOp};
use super::pipes::{Carry, NO_FLAG_LANE, Pipes};
use super::plan::{Key, Program};
use super::random::Random;
use super::run::{following, region};
use super::write::{Unit, block};

const PROGRAMS: u64 = 1500;
const CYCLES_MAX: u32 = 300;
const DATA_WORDS: usize = 0x1000;

const SIGN: u32 = 0x8000_0000;
const EXPONENT: u32 = 0x7f80_0000;
const MAX_FLOAT: u32 = 0x7f7f_ffff;

/// What the written code called.
static CALLS: AtomicU32 = AtomicU32::new(0);

unsafe extern "C" fn called() { CALLS.fetch_add(1, Ordering::Relaxed); }

/// Carries operations out as they come. After the block is left, nothing more happens.
struct Direct {
    pointers: [*mut u8; POINTERS],
    until: u64,
    cycle: u64,
    left: Option<Target>,
}

impl Direct {
    fn read<T: Copy>(&self, from: *mut u8, at: usize) -> T {
        // SAFETY: the test's own structs, by offsets of their fields or within their memory; checked by Miri's rules of
        // alignment, as the units' memories are aligned.
        unsafe { from.add(at).cast::<T>().read() }
    }
    fn write<T>(&mut self, to: *mut u8, at: usize, value: T) {
        if self.left.is_none() {
            // SAFETY: as `read`.
            unsafe { to.add(at).cast::<T>().write(value) }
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
    type Ptr = *mut u8;

    fn start_block(&mut self, _index: usize) {
        self.left = None;
        self.cycle = self.read(self.pointers[Pointer::Carry as usize], std::mem::offset_of!(Carry, cycle));
    }
    fn leave_when_late(&mut self, cycles: u32, exit: u32) {
        if self.cycle + u64::from(cycles) >= self.until {
            self.left = Some(Target::Exit(exit));
        }
    }
    fn go(&mut self, to: Target) { self.left = self.left.or(Some(to)) }
    fn go_either(&mut self, when: u32, then: Target, otherwise: Target) { self.go(if when != 0 { then } else { otherwise }) }
    fn call_when(&mut self, when: u32, function: unsafe extern "C" fn()) {
        if when != 0 {
            self.call(function);
        }
    }
    fn call(&mut self, function: unsafe extern "C" fn()) {
        if self.left.is_none() {
            // SAFETY: `called`.
            unsafe { function() }
        }
    }
    fn pointer(&mut self, of: Pointer) -> *mut u8 { self.pointers[of as usize] }
    fn offset(&mut self, from: *mut u8, bytes: u32) -> *mut u8 { from.wrapping_add(bytes as usize) }
    fn choose(&mut self, when: u32, then: *mut u8, otherwise: *mut u8) -> *mut u8 { if when != 0 { then } else { otherwise } }
    fn store_cycle(&mut self, to: *mut u8, at: usize, cycles: u32) { self.write(to, at, self.cycle + u64::from(cycles)) }
    fn load(&mut self, from: *mut u8, at: usize) -> [u32; 4] { self.read(from, at) }
    fn store(&mut self, to: *mut u8, at: usize, value: [u32; 4]) { self.write(to, at, value) }
    fn load_word(&mut self, from: *mut u8, at: usize) -> u32 { self.read(from, at) }
    fn store_word(&mut self, to: *mut u8, at: usize, value: u32) { self.write(to, at, value) }
    fn load_half(&mut self, from: *mut u8, at: usize) -> u32 { self.read::<u16>(from, at).into() }
    fn store_half(&mut self, to: *mut u8, at: usize, value: u32) { self.write(to, at, value as u16) }
    fn int(&mut self, value: u32) -> u32 { value }
    fn int_op(&mut self, op: IntOp, a: u32, b: u32) -> u32 {
        match op {
            IntOp::Add => a.wrapping_add(b),
            IntOp::Sub => a.wrapping_sub(b),
            IntOp::And => a & b,
            IntOp::Or => a | b,
            IntOp::Shl => a << b,
            IntOp::Equal => (a == b).into(),
            IntOp::NotEqual => (a != b).into(),
            IntOp::Less => ((a as i32) < b as i32).into(),
        }
    }
    fn vec(&mut self, lanes: [u32; 4]) -> [u32; 4] { lanes }
    fn splat(&mut self, value: u32) -> [u32; 4] { [value; 4] }
    fn lane(&mut self, from: [u32; 4], lane: u8) -> u32 { from[lane as usize] }
    fn lanes(&mut self, from: [u32; 4], order: [u8; 4]) -> [u32; 4] { order.map(|lane| from[lane as usize]) }
    fn blend(&mut self, lanes: u8, a: [u32; 4], b: [u32; 4]) -> [u32; 4] { std::array::from_fn(|i| if lanes >> (3 - i) & 1 != 0 { a[i] } else { b[i] }) }
    fn pick(&mut self, mask: [u32; 4], a: [u32; 4], b: [u32; 4]) -> [u32; 4] { std::array::from_fn(|i| mask[i] & a[i] | !mask[i] & b[i]) }
    fn vec_op(&mut self, op: VecOp, a: [u32; 4], b: [u32; 4]) -> [u32; 4] {
        std::array::from_fn(|i| {
            let (a, b) = (a[i], b[i]);
            let all = |set: bool| if set { u32::MAX } else { 0 };
            match op {
                VecOp::And => a & b,
                VecOp::Or => a | b,
                VecOp::Xor => a ^ b,
                VecOp::Add => a.wrapping_add(b),
                VecOp::Equal => all(a == b),
                VecOp::Greater => all(a as i32 > b as i32),
                VecOp::Min => (a as i32).min(b as i32) as u32,
                VecOp::Max => (a as i32).max(b as i32) as u32,
                VecOp::MinUnsigned => a.min(b),
            }
        })
    }
    fn signs(&mut self, of: [u32; 4]) -> [u32; 4] { of.map(|w| (w as i32 >> 31) as u32) }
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
struct UnitRounding(u64);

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

    fn new() -> UnitRounding {
        // Exceptions masked, rounding toward zero, results and operands flushed; FPCR's rounding and flush.
        UnitRounding(Self::set(if cfg!(target_arch = "x86_64") { 0x1f80 | 3 << 13 | 1 << 15 | 1 << 6 } else { 3 << 22 | 1 << 24 }))
    }
}

impl Drop for UnitRounding {
    fn drop(&mut self) { Self::set(self.0); }
}

/// What the core says of an instruction, near enough to keep every pipeline busy.
fn facts(unit: usize, upper: bool, code: u32) -> HalfFacts {
    let f = Fields(code);
    let lanes = f.lanes().into();
    let vector = |to: usize, reads: [usize; 2]| HalfFacts {
        pipe: pipe::FMAC,
        vf_write: to as u32,
        vf_write_lanes: lanes,
        vf_read: reads.map(|r| r as u32),
        vf_read_lanes: [lanes, 15],
        ..HalfFacts::default()
    };
    if upper {
        return match decode::upper(code).expect("random programs have none it can't") {
            Upper::Nop => HalfFacts::default(),
            Upper::Fmac { to_acc: true, .. } | Upper::Outer { to_acc: true, .. } => vector(0, [f.fs(), f.ft()]),
            Upper::Fmac { .. } | Upper::Outer { .. } | Upper::Larger(_) | Upper::Smaller(_) => vector(f.fd(), [f.fs(), f.ft()]),
            Upper::Abs | Upper::Itof(_) | Upper::Ftoi(_) => vector(f.ft(), [f.fs(), 0]),
            Upper::Clip => HalfFacts { vi_write: 1 << abi::VI_CLIP, ..vector(0, [f.fs(), f.ft()]) },
        };
    }
    let run: Option<unsafe extern "C" fn()> = Some(called);
    match decode::lower(unit, code).expect("random programs have none it can't") {
        Lower::Load(_) | Lower::Move | Lower::Rotate | Lower::IntToLanes | Lower::ReadP => vector(f.ft(), [f.fs(), 0]),
        Lower::Store(_) | Lower::LaneToInt => vector(0, [f.fs(), 0]),
        Lower::SetClip => HalfFacts { vi_write: 1 << abi::VI_CLIP, ..vector(0, [0, 0]) },
        Lower::LoadInt(_) => HalfFacts { pipe: pipe::IALU, vi_write: 1 << f.ft(), cycles: 4, ..HalfFacts::default() },
        Lower::Branch(_) | Lower::JumpToInt { .. } | Lower::Jump { .. } => HalfFacts { pipe: pipe::BRANCH, vi_read: 1 << f.fs() | 1 << f.ft(), ..HalfFacts::default() },
        Lower::Wait => HalfFacts { pipe: if code & 0x400 == 0 { pipe::FDIV } else { pipe::EFU }, ..HalfFacts::default() },
        Lower::Called if code & 0x400 == 0 => HalfFacts { vi_write: 1 << abi::VI_Q, cycles: 7, run, pipe: pipe::FDIV, ..vector(0, [f.fs(), f.ft()]) },
        Lower::Called => HalfFacts { vi_write: 1 << abi::VI_P, cycles: 12, run, pipe: pipe::EFU, ..vector(0, [f.fs(), 0]) },
        _ => HalfFacts { pipe: pipe::IALU, ..HalfFacts::default() },
    }
}

#[repr(C, align(16))]
struct Data([u32; DATA_WORDS]);

/// A unit with what a block touches, twice the same from the same seed.
struct Machine {
    units: Box<[VuRegs; 2]>,
    data: Box<Data>,
    carry: Carry,
}

impl Machine {
    fn new(seed: u64) -> Machine {
        let mut random = Random(seed);
        // SAFETY: all of its fields are numbers, or pointers nothing follows here.
        let mut units: Box<[VuRegs; 2]> = Box::new(unsafe { std::mem::zeroed() });
        for vu in units.iter_mut() {
            random.registers(vu);
            vu.kicking = random.below(2);
        }
        let data = Box::new(Data(std::array::from_fn(|_| random.word())));
        let mut carry = Carry { least: [u32::MAX; 4], cycle: 1000, ..Carry::default() };
        carry.flags = carry.flags.map(|_| [NO_FLAG_LANE; 4]);
        Machine { units, data, carry }
    }

    fn pointers(&mut self, unit: usize) -> [*mut u8; POINTERS] {
        let units = self.units.as_mut_ptr();
        // SAFETY: within the two units.
        let (this, other) = unsafe { (units.add(unit), units.add(1 - unit)) };
        [this.cast(), (&raw mut self.carry).cast(), self.data.0.as_mut_ptr().cast(), other.cast()]
    }

    /// All of it, to compare.
    fn words(&self) -> Vec<u32> {
        // SAFETY: made of zeroed memory, in which only whole fields were written.
        let words = |of: *const u8, bytes: usize| unsafe { std::slice::from_raw_parts(of.cast::<u32>(), bytes / 4) }.to_vec();
        let mut all = words(self.units.as_ptr().cast(), size_of::<[VuRegs; 2]>());
        all.extend_from_slice(&self.data.0);
        let c = &self.carry;
        all.extend(c.flags.as_flattened());
        all.extend(c.signs.iter().chain(&c.least).chain(&c.clips));
        all.extend([c.divider, c.cycle as u32, c.pc]);
        all
    }
}

#[test]
fn the_computers_code_computes_what_its_operations_say() {
    let Some(mut backend) = Backend::new() else { return };
    for seed in 0..PROGRAMS {
        let mut random = Random(seed);
        let number = random.below(2) as usize;
        let mut micro = random.program(number);
        micro.resize(abi::MICRO_BYTES[number] as usize, 0);
        let program = Program { unit: number, micro: &micro, describe: &|upper, code| facts(number, upper, code) };
        let plans = region(&program, &Key { pc: 0, pipes: Pipes::default(), cut: 0 });
        let unit = Unit { number, move_transfer: called };
        let target = |plan: usize, way: super::write::Way| {
            let within = following(&program, &plans[plan], way).and_then(|key| plans.iter().position(|p| p.key == key));
            within.map_or(Target::Exit(way.exit(plan)), Target::Block)
        };
        let code = backend.write(plans.len(), |e| {
            for (index, plan) in plans.iter().enumerate() {
                block(e, &unit, plan, index, |way| target(index, way));
            }
        });
        let code = code.expect("a processor it writes for takes every program");

        for run in 0..4 {
            let (mut written, mut direct) = (Machine::new(seed << 8 | run), Machine::new(seed << 8 | run));
            let until = written.carry.cycle + u64::from(random.below(CYCLES_MAX));
            CALLS.store(0, Ordering::Relaxed);
            let [vu, carry, data, other] = written.pointers(number);
            let exit = {
                let _rounding = UnitRounding::new();
                // SAFETY: the code takes these, and stays within them.
                unsafe { code(vu.cast(), carry.cast(), data, other.cast(), until) }
            };
            let calls = CALLS.swap(0, Ordering::Relaxed);

            let mut e = Direct { pointers: direct.pointers(number), until, cycle: 0, left: None };
            let mut at = 0;
            let expected = loop {
                block(&mut e, &unit, &plans[at], at, |way| target(at, way));
                match e.left {
                    Some(Target::Block(next)) => at = next,
                    Some(Target::Exit(exit)) => break exit,
                    None => unreachable!("a block ends somewhere"),
                }
            };
            assert_eq!((exit, calls), (expected, CALLS.load(Ordering::Relaxed)), "program {seed}, run {run}");
            let differs = written.words().iter().zip(&direct.words()).position(|(a, b)| a != b);
            assert_eq!(differs, None, "program {seed}, run {run}: the first word that differs");
        }
    }
}
