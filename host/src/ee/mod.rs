//! A compiler for the PS2's EE, in place of the portable machine's interpreter.
//!
//! The core keeps the EE and its interpreter (pcsx2/Interpreter.c); this offers it code that computes the same, cycles
//! included (pcsx2/EEcompiled.h). Exceptions, events and the instructions it doesn't write are the interpreter's:
//! computers with and without it play one match.

mod abi;
#[cfg(feature = "vu-check")]
mod check;
mod decode;
#[cfg(feature = "vu-check")]
mod fuzz;
mod plan;
mod quad;
mod run;
#[cfg(test)]
mod tests;
mod write;

use std::ffi::c_void;

use crate::jit::emit::Pointer;

/// What the EE's code is called with: its `EeRegs`, its map of pages, the `jit::Slot`s of the functions by address, and
/// its `FpuRegs`. The number is the block to begin at.
const REGS: Pointer = Pointer(0);
const PAGES: Pointer = Pointer(1);
const SLOTS: Pointer = Pointer(2);
const FPU: Pointer = Pointer(3);

/// Takes the core's offer: false when this computer has no compiler or the core's is another version's.
///
/// # Safety
/// `data` is what the core passes with [`crate::libretro::ENV_EE_COMPILER`], alive as long as the core.
pub unsafe fn offer(data: *mut c_void) -> bool {
    // SAFETY: the caller's.
    unsafe { run::offer(data) }
}
