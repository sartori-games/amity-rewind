//! Random programs run compiled and interpreted (check.rs), for a build with the `vu-check` feature:
//! `REWIND_VU_FUZZ=<unit>:<programs>` runs so many in place of the unit's first one, then stops the program.

use super::abi::{self, Offer};
use super::random::{PAIRS, Random};

/// How often each is run, from other registers: past the visits a stretch is only interpreted for.
const RUNS: u32 = 12;
/// The most cycles of a run.
const CYCLES_MAX: u32 = 400;
/// What `REWIND_VU_FUZZ` asks of `unit`.
pub fn programs_asked(unit: usize) -> Option<u32> {
    let asked = std::env::var("REWIND_VU_FUZZ").ok()?;
    let (of, programs) = asked.split_once(':')?;
    (of.parse() == Ok(unit)).then(|| programs.parse().ok())?
}

/// Runs `programs` programs on unit `number` with `run`, which checks what it runs and stops the program where it differs.
///
/// # Safety
/// Called where the core calls `VuCompiler::run`, on its offer: the unit's registers and memories are overwritten.
pub unsafe fn fuzz(offer: &Offer, number: usize, programs: u32, mut run: impl FnMut(u64) -> u32) -> ! {
    for seed in 0..programs {
        let mut random = Random(u64::from(seed));
        // SAFETY: the caller's; the slices end before anything else touches the unit.
        let vu = unsafe { &mut *offer.units.add(number) };
        let program = random.program(number);
        unsafe { std::slice::from_raw_parts_mut(vu.micro, program.len()) }.copy_from_slice(&program);
        for byte in unsafe { std::slice::from_raw_parts_mut(vu.mem.cast::<u32>(), 0x400) } {
            *byte = random.word();
        }
        super::run::written(number);
        for _ in 0..RUNS {
            random.registers(vu);
            vu.vi[abi::VI_TPC][0] = 0;
            // The core moves it on behind this function's back.
            let clock = &raw const vu.cycle;
            // SAFETY: a field of the core's own unit, on the thread that runs it.
            let now = || unsafe { clock.read_volatile() };
            let end = now() + u64::from(random.below(CYCLES_MAX));
            while now() < end {
                // Often in pieces, as the EE runs VU0.
                let until = if random.one_in(2) { end } else { end.min(now() + 1 + u64::from(random.below(40))) };
                let answer = run(until);
                if answer == abi::RAN_TO_THE_END {
                    break;
                }
                for _ in 0..answer.min(PAIRS) {
                    if now() < until {
                        // SAFETY: the core's own function, on its thread.
                        unsafe { (offer.step_until)(number as i32, now() + 1) };
                    }
                }
            }
            // What is in flight, a branch or an end half done, is not the next run's.
            // SAFETY: as above.
            unsafe { (offer.finish)(number as i32) };
            (vu.branch, vu.ebit, vu.take_delay_branch) = (0, 0, 0);
        }
    }
    eprintln!("{programs} programs of unit {number} ran the same compiled and interpreted");
    std::process::exit(0);
}
