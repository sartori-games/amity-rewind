//! The core's structs the compiled code reads and writes, laid out as its C has them (pcsx2/EEcompiled.h, R5900.h).

use std::ffi::c_void;

/// `EE_COMPILER_VERSION`.
const VERSION: u32 = 1;

/// `run`'s answers: the interpreter runs the instruction at pc; events are due; it runs to the next branch taken.
pub const STEP: u32 = 0;
pub const TEST_EVENTS: u32 = 1;
pub const TO_NEXT_BRANCH: u32 = 2;

/// In `EeRegs::cp0`.
pub const CP0_ENTRY_HI: usize = 10;
pub const CP0_CONFIG: usize = 16;

/// `cpuRegisters`.
#[repr(C)]
pub struct EeRegs {
    /// 128 bits each, of which most instructions see the low 64.
    pub gpr: [[u32; 4]; 32],
    pub hi: [u32; 4],
    pub lo: [u32; 4],
    pub cp0: [u32; 32],
    /// In bytes.
    pub shift_amount: u32,
    pub pc: u32,
    /// The instruction being interpreted.
    pub code: u32,
    pub perf: [u32; 4],
    pub event_cycles: [u32; 32],
    pub event_starts: [u64; 32],
    pub cycle: u64,
    pub interrupt: u32,
    pub branch: i32,
    pub mode: i32,
    pub scratch: [u32; 3],
    pub next_event: u64,
    pub last_event: u64,
    pub last_cop0: u64,
    pub last_perf: [u64; 2],
}

/// `fpuRegisters`.
#[repr(C)]
pub struct FpuRegs {
    pub fpr: [u32; 32],
    /// The last is the one with the flags.
    pub control: [u32; 32],
    pub acc: u32,
    pub acc_flag: u32,
}

/// The core's offer (`EeCompiler`).
#[repr(C)]
pub struct Offer {
    version: u32,
    regs_bytes: u32,
    cycle_at: u32,
    next_event_at: u32,
    pub regs: *mut EeRegs,
    pub fpu: *mut FpuRegs,
    pub vu0: *mut crate::vu::VuRegs,
    pub pages: *const *const usize,
    pub block_cycles: *mut u32,
    pub last_branch_to: *mut u32,
    pub cycle_rate: *const i32,
    pub describe: unsafe extern "C" fn(code: u32, interpret: *mut Option<unsafe extern "C" fn()>) -> u32,
    pub update_cycles: unsafe extern "C" fn(),
    pub is_idle: unsafe extern "C" fn(code: u32) -> i32,
    pub idle_round: unsafe extern "C" fn(),
    pub access: unsafe extern "C" fn(),
    pub refused: u32,
    pub step: unsafe extern "C" fn(),
    pub run: Option<unsafe extern "C" fn() -> u32>,
}

impl Offer {
    /// The offer at `data`, when it is one this build understands.
    ///
    /// # Safety
    /// `data` is what the core passes with [`crate::libretro::ENV_EE_COMPILER`]: an `EeCompiler` that lives as long as
    /// the core.
    pub unsafe fn at<'a>(data: *mut c_void) -> Option<&'a mut Offer> {
        // SAFETY: the version comes first in every version of the struct.
        let offer = unsafe { data.cast::<Offer>().as_mut()? };
        let same_layout = offer.regs_bytes as usize == size_of::<EeRegs>()
            && offer.cycle_at as usize == std::mem::offset_of!(EeRegs, cycle)
            && offer.next_event_at as usize == std::mem::offset_of!(EeRegs, next_event);
        (offer.version == VERSION && same_layout).then_some(offer)
    }
}
