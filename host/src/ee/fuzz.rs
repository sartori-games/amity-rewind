//! Each instruction the compiler writes on registers alone, on random ones, against the core's own function, for a build
//! with the `vu-check` feature: `REWIND_EE_FUZZ=<rounds>` does that in place of the EE's first block, then stops the
//! program. A game uses a part of what the EE can do, and seldom its corners.

use super::abi::Offer;
use super::check::State;
use super::decode::{Op, decode};
use super::plan::{Facts, Program};
use super::write::{Core, SLOTS_COUNT, block, empty_slot};
use crate::jit::emit::Start;
use crate::jit::random::Random;
use crate::jit::{Backend, Care, Slot};
use crate::vu::abi::VI_VPU_STAT;

/// Where the instruction is, for as long as it runs, and the one page of its map with memory.
const CODE_AT: u32 = 0x0010_0000;
const PAGE_BYTES: usize = 4096;
const PAGES: usize = 1 << 20;
const NO_MEMORY: usize = 1 << (usize::BITS - 1);
/// Halves at the ends of what a lane holds, and next to them.
const CORNERS: [u32; 10] = [0, 1, 0x7f, 0x80, 0xff, 0x7fff, 0x8000, 0x8001, 0xfffe, 0xffff];

pub fn rounds_asked() -> Option<u32> { std::env::var("REWIND_EE_FUZZ").ok()?.parse().ok() }

/// Whether `op` touches registers alone.
fn is_inner(op: Op) -> bool {
    matches!(
        op,
        Op::Add { traps: false, .. } | Op::Sub { traps: false, .. } | Op::Long { .. } | Op::Nor { .. } | Op::Test { .. } | Op::Shift { .. }
            | Op::MoveIf { .. } | Op::Multiply { .. } | Op::MoveFrom { .. } | Op::MoveTo { .. } | Op::Quad(_) | Op::FloatBits { .. }
            | Op::Float { .. } | Op::CompareFloats { .. } | Op::IntToFloat { .. } | Op::FloatToInt { .. } | Op::FromFloat { .. }
            | Op::ToFloat { .. } | Op::FromVu(_) | Op::ToVu(_)
    )
}

fn instruction(random: &mut Random) -> u32 {
    loop {
        let fields = random.word() & 0x03ff_ffff;
        let word = match random.below(9) {
            0 => fields,
            6 => 0x11 << 26 | [0x10 << 21 | 0x24, 0x14 << 21 | 0x20][random.below(2) as usize] | fields & 0x001f_ffc0,
            1 => (8 + random.below(18)) << 26 | fields,
            2 => 0x11 << 26 | 0x10 << 21 | fields & 0x001f_ffff,
            3 => 0x11 << 26 | random.below(8) << 21 | fields & 0x001f_ffff,
            4 => 0x1c << 26 | fields,
            5 => 0x12 << 26 | random.below(8) << 21 | fields & 0x001f_ffff,
            _ => 0x1c << 26 | fields & !63 | [0x08, 0x28, 0x09, 0x29][random.below(4) as usize],
        };
        if is_inner(decode(word)) {
            return word;
        }
    }
}

fn value(random: &mut Random) -> u32 {
    let mut half = || if random.one_in(2) { CORNERS[random.below(CORNERS.len() as u32) as usize] } else { random.below(1 << 16) };
    half() << 16 | half()
}

/// # Safety
/// Called where the core calls `EeCompiler::run`, on its offer: the EE's registers are overwritten.
pub unsafe fn fuzz(offer: &Offer, core: &Core, rounds: u32) -> ! {
    let mut backend = Backend::new(Care::Quick).expect("a processor it writes for");
    let mut code = Box::new([0u32; PAGE_BYTES / size_of::<u32>()]);
    let mut pages = vec![NO_MEMORY; PAGES];
    pages[CODE_AT as usize / PAGE_BYTES] = (code.as_ptr() as usize).wrapping_sub(CODE_AT as usize);
    let mut slots: Vec<Slot> = (0..SLOTS_COUNT as usize).map(empty_slot).collect();
    for seed in 0..rounds {
        let mut random = Random(u64::from(seed));
        let word = instruction(&mut random);
        let mut interpret = None;
        // SAFETY: the caller's, for all of it.
        let regs = unsafe {
            (offer.describe)(word, &mut interpret);
            &mut *offer.regs
        };
        for reg in regs.gpr[1..].iter_mut().chain([&mut regs.hi, &mut regs.lo]) {
            *reg = std::array::from_fn(|_| value(&mut random));
        }
        // SAFETY: as above.
        let fpu = unsafe { &mut *offer.fpu };
        fpu.fpr = std::array::from_fn(|_| value(&mut random));
        fpu.acc = value(&mut random);
        // SAFETY: as above.
        let vu = unsafe { &mut *offer.vu0 };
        for reg in &mut vu.vf[1..] {
            *reg = std::array::from_fn(|_| value(&mut random));
        }
        for reg in 1..VI_VPU_STAT {
            vu.vi[reg][0] = value(&mut random);
        }
        // Not running.
        vu.vi[VI_VPU_STAT][0] = 0;
        (regs.pc, regs.code) = (CODE_AT, word);
        // SAFETY: as above.
        let before = unsafe { State::of(offer) };
        // SAFETY: the core's own function for the instruction, on its thread.
        unsafe { interpret.expect("the core knows it")() };
        // SAFETY: as above.
        let expected = unsafe { State::of(offer) };
        // SAFETY: as above.
        unsafe { before.put_back(offer) };

        code[0] = word;
        let program = Program { word: &|at| (at == CODE_AT).then_some(word), describe: &|_| Facts { cost: 0, interpret }, is_idle: &|_| false };
        let plan = program.plan(CODE_AT);
        let written = backend.write(1, Start::Number, |e| block(e, core, &plan, 0, 0, |_| None)).expect("it writes every plan");
        // SAFETY: the code takes these and stays within them.
        unsafe { written.run([offer.regs.cast(), pages.as_mut_ptr().cast(), slots.as_mut_ptr().cast(), offer.fpu.cast()], 0) };
        // SAFETY: as above.
        unsafe { (*offer.regs).pc = CODE_AT };
        // SAFETY: as above.
        let now = unsafe { State::of(offer) };
        let differs: Vec<_> = expected.words().into_iter().zip(now.words()).filter(|(then, now)| then.1 != now.1).collect();
        if !differs.is_empty() {
            eprintln!("EE {word:08x} {:?}, round {seed}: {differs:x?}", decode(word));
            std::process::exit(1);
        }
    }
    eprintln!("{rounds} instructions of the EE computed the same compiled and interpreted");
    std::process::exit(0);
}
