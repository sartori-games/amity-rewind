//! A compiler for the PS2's vector units, in place of the portable machine's interpreter.
//!
//! The core keeps the units and their interpreter (pcsx2/VUstep.h); this offers it code that computes the same, cycles
//! and flags included, for the stretches of a program worth writing (pcsx2/VUcompiled.h). Whatever it doesn't write,
//! the interpreter steps: computers with and without it, and with different ones, play one match.

pub mod abi;
mod decode;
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

use crate::jit::emit::Pointer;
pub use abi::VuRegs;

/// What the units' code is called with: the unit's `VuRegs`, its `Carry`, its data memory, and the other unit's
/// `VuRegs`, whose registers VU0 sees above its memory. The number is the cycle to stop before.
const UNIT: Pointer = Pointer(0);
const CARRY: Pointer = Pointer(1);
const DATA: Pointer = Pointer(2);
const OTHER: Pointer = Pointer(3);

/// Takes the core's offer: false when this computer has no compiler or the core's is another version's.
///
/// # Safety
/// `data` is what the core passes with [`crate::libretro::ENV_VU_COMPILER`], alive as long as the core.
pub unsafe fn offer(data: *mut c_void) -> bool {
    // SAFETY: the caller's.
    unsafe { run::offer(data) }
}
