//! What the PS2 core offers a compiler for its vector units, byte for byte (pcsx2/VUcompiled.h, VU.h).

use std::ffi::c_void;

/// `VU_COMPILER_VERSION`: this file and the core's agree on everything below.
pub const VERSION: u32 = 2;

/// `run`'s answer when the program ran its last pair; otherwise the pairs to step before asking again.
pub const RAN_TO_THE_END: u32 = 0x8000_0000;

/// The integer registers that are not general ones, by their place among `VuRegs::vi`.
pub const VI_STATUS: usize = 16;
pub const VI_MAC: usize = 17;
pub const VI_CLIP: usize = 18;
pub const VI_I: usize = 21;
pub const VI_Q: usize = 22;
pub const VI_P: usize = 23;
pub const VI_TPC: usize = 26;
/// VU0's has both units' status.
pub const VI_VPU_STAT: usize = 29;

/// Bytes of VU0's and VU1's data memories, and of their micro memories, whose addresses wrap.
pub const DATA_BYTES: [u32; 2] = [0x1000, 0x4000];
pub const MICRO_BYTES: [u32; 2] = [0x1000, 0x4000];

/// Set in `VuRegs::flags` by a VU0 pair that hands over to the EE.
pub const FLAG_M: u32 = 2;

/// The pipelines, as the core numbers them (`VUPipeState`).
pub mod pipe {
    pub const FMAC: u32 = 1;
    pub const FDIV: u32 = 2;
    pub const EFU: u32 = 3;
    pub const IALU: u32 = 4;
    pub const BRANCH: u32 = 5;
}

/// An FMAC's result on its way (`fmacPipe`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FmacEntry {
    pub reg_upper: u32,
    pub reg_lower: u32,
    /// The flag registers it writes besides MAC and the status' summary: a bit each, by VI number.
    pub flag_regs: u32,
    pub lanes_upper: u32,
    pub lanes_lower: u32,
    pub issued: u64,
    pub cycles: u32,
    pub mac: u32,
    pub status: u32,
    pub clip: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FdivEntry {
    pub enable: u32,
    pub result: [u32; 4],
    pub issued: u64,
    pub cycles: u32,
    pub status: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct EfuEntry {
    pub enable: u32,
    pub result: [u32; 4],
    pub issued: u64,
    pub cycles: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct IaluEntry {
    pub regs: u32,
    pub issued: u64,
    pub cycles: u32,
}

#[repr(C, align(16))]
#[derive(Clone, Copy)]
pub struct Aligned([u32; 4]);

/// A vector unit's registers and pipelines (`VURegs`).
#[repr(C, align(16))]
#[derive(Clone, Copy)]
pub struct VuRegs {
    pub vf: [[u32; 4]; 32],
    pub vi: [[u32; 4]; 32],
    pub acc: [u32; 4],
    pub q: [u32; 4],
    pub p: [u32; 4],
    pub idx: u32,
    pub cycle: u64,
    pub flags: u32,
    pub code: u32,
    pub start_pc: u32,
    pub branch: u32,
    pub branch_pc: u32,
    pub delay_branch_pc: u32,
    pub take_delay_branch: u8,
    pub ebit: u32,
    pub pending_q: u32,
    pub pending_p: u32,
    pub micro_mac: Aligned,
    pub micro_clip: Aligned,
    pub micro_status: Aligned,
    pub mac: u32,
    pub status: u32,
    pub clip: u32,
    pub next_block_cycles: i64,
    pub mem: *mut u8,
    pub micro: *mut u8,
    pub kick_addr: u32,
    pub kick_diff: u32,
    pub kick_left: u32,
    pub kick_last_cycle: u64,
    pub kick_cycles: u32,
    /// VU1 has a transfer to the GIF under way, which its every pair moves on.
    pub kicking: u32,
    pub kick_end: u32,
    /// How many cycles a branch still reads the register an integer instruction wrote as it was before.
    pub vi_backup_cycles: u8,
    pub vi_old: u32,
    pub vi_old_reg: u32,
    pub fmac: [FmacEntry; 4],
    pub fmac_read: u32,
    pub fmac_write: u32,
    pub fmac_count: u32,
    pub fdiv: FdivEntry,
    pub efu: EfuEntry,
    pub ialu: [IaluEntry; 4],
    pub ialu_read: u32,
    pub ialu_write: u32,
    pub ialu_count: u32,
}

/// One half of a pair of instructions (`VuHalfFacts`): what it reads and writes, and what runs it.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct HalfFacts {
    pub pipe: u32,
    pub vf_write: u32,
    pub vf_write_lanes: u32,
    pub vf_read: [u32; 2],
    pub vf_read_lanes: [u32; 2],
    pub vi_write: u32,
    pub vi_read: u32,
    pub cycles: u32,
    pub run: Option<unsafe extern "C" fn()>,
}

/// The core's offer (`VuCompiler`).
#[repr(C)]
pub struct Offer {
    pub version: u32,
    pub unit_bytes: u32,
    pub pipes_at: u32,
    pub last_field_at: u32,
    pub units: *mut VuRegs,
    pub describe: unsafe extern "C" fn(unit: i32, upper: i32, code: u32, facts: *mut HalfFacts),
    pub move_transfer: unsafe extern "C" fn(),
    pub rounds_toward_zero: unsafe extern "C" fn() -> i32,
    pub step_until: unsafe extern "C" fn(unit: i32, cycle: u64),
    pub finish: unsafe extern "C" fn(unit: i32),
    pub settle: unsafe extern "C" fn(unit: i32),
    pub wait_for_vu1: unsafe extern "C" fn(),
    pub run: Option<unsafe extern "C" fn(unit: i32, until: u64) -> u32>,
    pub forget: Option<unsafe extern "C" fn(unit: i32)>,
}

impl Offer {
    /// The offer at `data`, when it is one this build understands.
    ///
    /// # Safety
    /// `data` is what the core passes with [`crate::libretro::ENV_VU_COMPILER`]: a `VuCompiler` that lives as long as
    /// the core.
    pub unsafe fn at<'a>(data: *mut c_void) -> Option<&'a mut Offer> {
        // SAFETY: the version comes first in every version of the struct.
        let offer = unsafe { data.cast::<Offer>().as_mut()? };
        let same_layout = offer.unit_bytes as usize == size_of::<VuRegs>()
            && offer.pipes_at as usize == std::mem::offset_of!(VuRegs, fmac)
            && offer.last_field_at as usize == std::mem::offset_of!(VuRegs, ialu_count);
        (offer.version == VERSION && same_layout).then_some(offer)
    }
}
