//! A compiler for the PS2's vector units, in place of the portable machine's interpreter.
//!
//! The core keeps the units and their interpreter (pcsx2/VUstep.h); this offers it code that computes the same, cycles
//! and flags included, for the stretches of a program worth writing (pcsx2/VUcompiled.h). Whatever it doesn't write,
//! the interpreter steps: computers with and without it, and with different ones, play one match.

mod abi;
mod decode;
mod emit;
#[cfg_attr(target_os = "emscripten", path = "wasm.rs")]
#[cfg_attr(not(target_os = "emscripten"), path = "native.rs")]
mod backend;
#[cfg(feature = "vu-check")]
mod check;
#[cfg(feature = "vu-check")]
mod fuzz;
mod pipes;
mod plan;
#[cfg(any(test, feature = "vu-check"))]
mod random;
mod run;
#[cfg(all(test, not(target_os = "emscripten")))]
mod tests;
mod write;

use std::ffi::c_void;

use abi::VuRegs;
use pipes::Carry;

/// A function of the compiled code (`emit::Pointer`): the unit, its carry, its data memory, the other unit, the cycle
/// to stop before; which way it left.
type Code = unsafe extern "C" fn(*mut VuRegs, *mut Carry, *mut u8, *mut VuRegs, u64) -> u32;

/// Takes the core's offer: false when this computer has no compiler or the core's is another version's.
///
/// # Safety
/// `data` is what the core passes with [`crate::libretro::ENV_VU_COMPILER`], alive as long as the core.
pub unsafe fn offer(data: *mut c_void) -> bool {
    // SAFETY: the caller's.
    unsafe { run::offer(data) }
}
