//! Checks compiled code against the interpreter, for a build with the `vu-check` feature: every stretch run is run again
//! from the same state by the core's interpreter, and the first that differs stops the program saying where. Slow, and
//! thorough: a few seconds of a game go through millions.

use super::abi::{self, DATA_BYTES, Offer, VuRegs};
use super::decode::{self, Fields};

/// Runs `run`, which goes on with `number`'s program and answers like `VuCompiler::run`, and checks it.
pub fn checked(offer: &Offer, number: usize, run: impl FnOnce() -> u32) -> u32 {
    let settle = |number: usize| {
        // SAFETY: the core's own functions, on the thread they are called from.
        unsafe { (offer.settle)(number as i32) }
    };
    // SAFETY: the core's units and their memories, which nothing else touches while one runs.
    let (vu, other, data) = unsafe {
        let vu = offer.units.add(number);
        (vu, offer.units.add(1 - number), std::slice::from_raw_parts_mut((*vu).mem, DATA_BYTES[number] as usize))
    };
    // SAFETY: as above, for these copies and all below.
    let before = unsafe { *vu };
    if before.kicking != 0 {
        // What it sends to the GIF can't be sent twice.
        return run();
    }
    // VU0 reaches VU1's registers, which stay as they are once it has run what it was given: only the thread this is
    // on gives it more. VU1 reaches nothing of VU0's, which another thread may be running.
    let reached = (number == 0).then(|| {
        unsafe { (offer.wait_for_vu1)() };
        unsafe { *other }
    });
    let data_before = data.to_vec();
    let answer = run();
    let cycle = unsafe { (*vu).cycle };
    if cycle == before.cycle {
        return answer;
    }
    if answer & abi::RAN_TO_THE_END != 0 {
        unsafe { (offer.finish)(number as i32) };
    }
    settle(number);
    let compiled = unsafe { *vu };
    let data_compiled = data.to_vec();
    let other_compiled = unsafe { *other };

    unsafe { *vu = before };
    if let Some(before) = reached {
        unsafe { *other = before };
    }
    data.copy_from_slice(&data_before);
    unsafe { (offer.step_until)(number as i32, cycle) };
    settle(number);
    let stepped = unsafe { *vu };
    let mut differences = differences(&compiled, &stepped);
    if reached.is_some() {
        differences.extend(self::differences(&other_compiled, unsafe { &*other }).into_iter().map(|line| format!("the other unit's {line}")));
    }
    let memory = data.iter().zip(&data_compiled).position(|(a, b)| a != b);
    if !differences.is_empty() || memory.is_some() {
        eprintln!("vu{number} from pc {:#x} at cycle {} to {}: compiled, stepped", before.vi[abi::VI_TPC][0], before.cycle, cycle);
        for line in differences {
            eprintln!("  {line}");
        }
        if let Some(at) = memory {
            eprintln!("  memory from {at:#x}");
        }
        // SAFETY: as above.
        list(number, before.vi[abi::VI_TPC][0], unsafe { std::slice::from_raw_parts(before.micro, abi::MICRO_BYTES[number] as usize) });
        std::process::exit(1);
    }
    answer
}

/// Prints the pairs from `pc` on, enough of them to follow what ran.
fn list(number: usize, pc: u32, micro: &[u8]) {
    const PAIRS: usize = 40;
    for (pair, at) in micro[pc as usize..].chunks_exact(8).take(PAIRS).zip((pc..).step_by(8)) {
        let [lower, upper] = [0, 4].map(|at| u32::from_le_bytes([pair[at], pair[at + 1], pair[at + 2], pair[at + 3]]));
        let names = |code: u32| {
            let f = Fields(code);
            format!("t{} s{} d{} lanes {:04b}", f.ft(), f.fs(), f.fd(), f.lanes())
        };
        let lower = if upper >> 31 != 0 { format!("I = {lower:08x}") } else { format!("{:?} {} {}", decode::lower(number, lower), names(lower), Fields(lower).imm11()) };
        eprintln!("  {at:04x} {:x} {:?} {} | {lower}", upper >> 27, decode::upper(upper), names(upper));
    }
}

fn differences(a: &VuRegs, b: &VuRegs) -> Vec<String> {
    let mut found = Vec::new();
    for (reg, (a, b)) in a.vf.iter().zip(&b.vf).enumerate() {
        if a != b {
            found.push(format!("vf{reg}: {a:08x?} {b:08x?}"));
        }
    }
    for (reg, (a, b)) in a.vi.iter().zip(&b.vi).enumerate() {
        if a != b {
            found.push(format!("vi{reg}: {a:x?} {b:x?}"));
        }
    }
    macro_rules! compare {
        ($($field:ident),*) => {$(
            if a.$field != b.$field {
                found.push(format!(concat!(stringify!($field), ": {:x?} {:x?}"), a.$field, b.$field));
            }
        )*};
    }
    compare!(acc, q, p, cycle, flags, branch, ebit, take_delay_branch, mac, status, clip, vi_backup_cycles, vi_old, vi_old_reg, fmac, fmac_read, fmac_write, fmac_count, fdiv, efu, ialu, ialu_read, ialu_write, ialu_count);
    found
}
