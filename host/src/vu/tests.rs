//! The computer's code against the same blocks carried out one operation at a time: the back end's part of
//! computing what the interpreter does, on whatever processor the tests run on. The rest, that the blocks themselves
//! compute it, takes the core (check.rs).

use std::sync::atomic::{AtomicU32, Ordering};

use super::abi::{self, HalfFacts, VuRegs, pipe};
use super::decode::{self, Fields, Lower, Upper};
use crate::jit::{Backend, Care};
use crate::jit::direct::{Direct, UnitRounding};
use crate::jit::emit::{POINTERS, Start, Target};
use super::pipes::{Carry, NO_FLAG_LANE, Pipes};
use super::plan::{Key, Program};
use super::random::Random;
use super::run::{following, region};
use super::write::{Unit, block};

const PROGRAMS: u64 = 1500;
const CYCLES_MAX: u32 = 300;
const DATA_WORDS: usize = 0x1000;

/// What the written code called.
static CALLS: AtomicU32 = AtomicU32::new(0);

unsafe extern "C" fn called() { CALLS.fetch_add(1, Ordering::Relaxed); }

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
    let Some(mut backend) = Backend::new(Care::Careful) else { return };
    for seed in 0..PROGRAMS {
        let mut random = Random(seed);
        let number = random.below(2) as usize;
        let mut micro = random.program(number);
        micro.resize(abi::MICRO_BYTES[number] as usize, 0);
        let program = Program { unit: number, micro: &micro, describe: &|upper, code| facts(number, upper, code) };
        let plans = region(&program, &Key { pc: 0, pipes: Pipes::default(), cut: 0 });
        let unit = Unit { number, move_transfer: called, wait_for_vu1: called };
        let target = |plan: usize, way: super::write::Way| {
            let within = following(&program, &plans[plan], way).and_then(|key| plans.iter().position(|p| p.key == key));
            within.map_or(Target::Exit(way.exit(plan)), Target::Block)
        };
        let code = backend.write(plans.len(), Start::First, |e| {
            for (index, plan) in plans.iter().enumerate() {
                block(e, &unit, plan, index, |way| target(index, way));
            }
        });
        let code = code.expect("a processor it writes for takes every program");

        for run in 0..4 {
            let (mut written, mut direct) = (Machine::new(seed << 8 | run), Machine::new(seed << 8 | run));
            let until = written.carry.cycle + u64::from(random.below(CYCLES_MAX));
            CALLS.store(0, Ordering::Relaxed);
            let pointers = written.pointers(number);
            let exit = {
                let _rounding = UnitRounding::new();
                // SAFETY: the code takes these, and stays within them.
                unsafe { code.run(pointers, until) }
            };
            let calls = CALLS.swap(0, Ordering::Relaxed);

            let mut e = Direct::new(direct.pointers(number), until);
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
