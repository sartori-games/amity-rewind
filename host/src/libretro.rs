//! The slice of the libretro C API (`libretro.h`, API version 1) that Rewind's frontend speaks.
//! Values are copied from the header; only what the hosted cores ask for is declared.

use std::ffi::{c_char, c_int, c_uint, c_void};

pub const API_VERSION: c_uint = 1;

pub const ENV_GET_CAN_DUPE: c_uint = 3;
pub const ENV_GET_SYSTEM_DIRECTORY: c_uint = 9;
pub const ENV_SET_PIXEL_FORMAT: c_uint = 10;
pub const ENV_SET_HW_RENDER: c_uint = 14;
pub const ENV_GET_VARIABLE: c_uint = 15;
pub const ENV_GET_VARIABLE_UPDATE: c_uint = 17;
pub const ENV_GET_RUMBLE_INTERFACE: c_uint = 23;
pub const ENV_GET_SAVE_DIRECTORY: c_uint = 31;
/// How fast the console runs, and its picture's shape, changed.
pub const ENV_SET_SYSTEM_AV_INFO: c_uint = 32;
pub const ENV_SET_GEOMETRY: c_uint = 37;
pub const ENV_GET_CORE_OPTIONS_VERSION: c_uint = 52;
/// `RETRO_ENVIRONMENT_EXPERIMENTAL` is or'ed into the experimental commands.
const ENV_EXPERIMENTAL: c_uint = 0x10000;
pub const ENV_GET_HW_RENDER_INTERFACE: c_uint = 41 | ENV_EXPERIMENTAL;
pub const ENV_SET_HW_RENDER_NEGOTIATION: c_uint = 43 | ENV_EXPERIMENTAL;
/// What a state being saved or loaded is for: answered only while a rollback puts one back.
pub const ENV_GET_SAVESTATE_CONTEXT: c_uint = 72 | ENV_EXPERIMENTAL;
pub const SAVESTATE_CONTEXT_ROLLBACK: c_int = 3;
pub const ENV_GET_HW_RENDER_NEGOTIATION_SUPPORT: c_uint = 73 | ENV_EXPERIMENTAL;
pub const ENV_GET_AUDIO_VIDEO_ENABLE: c_uint = 47 | ENV_EXPERIMENTAL;
pub const ENV_GET_INPUT_BITMASKS: c_uint = 51 | ENV_EXPERIMENTAL;

/// Ours alone, `RETRO_ENVIRONMENT_PRIVATE`: LRPS2 offers its vector units to a compiler (vu/, pcsx2/VUcompiled.h).
pub const ENV_VU_COMPILER: c_uint = 0x20000 | 0x5655;
/// The same of its EE (ee/, pcsx2/EEcompiled.h).
pub const ENV_EE_COMPILER: c_uint = 0x20000 | 0x4545;

/// Bits of `GET_AUDIO_VIDEO_ENABLE`: a frame replayed during a rollback asks for neither.
pub const AV_ENABLE_VIDEO: i32 = 1;
pub const AV_ENABLE_AUDIO: i32 = 2;

pub const PIXEL_FORMAT_0RGB1555: c_uint = 0;
pub const PIXEL_FORMAT_XRGB8888: c_uint = 1;
pub const PIXEL_FORMAT_RGB565: c_uint = 2;

/// `RETRO_HW_CONTEXT_VULKAN`: the one GPU context the frontend gives (gpu.rs).
pub const HW_CONTEXT_VULKAN: c_uint = 6;
/// `RETRO_HW_FRAME_BUFFER_VALID`: the picture is the image handed over on the GPU, not memory.
pub const HW_FRAME_BUFFER_VALID: *const c_void = usize::MAX as *const c_void;

pub const DEVICE_JOYPAD: c_uint = 1;
pub const DEVICE_ANALOG: c_uint = 5;
/// `RETRO_DEVICE_SUBCLASS(RETRO_DEVICE_ANALOG, 1)`: pcsx_rearmed's DualShock (2 is its NeGcon). LRPS2's
/// DualShock 2 is a plain `DEVICE_JOYPAD`: it leaves a port it doesn't know empty.
pub const DEVICE_DUALSHOCK: c_uint = ((1 + 1) << 8) | DEVICE_ANALOG;

pub const DEVICE_ID_JOYPAD_MASK: c_uint = 256;
/// `retro_rumble_effect`: a DualShock's two motors.
pub const RUMBLE_STRONG: c_uint = 0;
pub const RUMBLE_WEAK: c_uint = 1;
pub const DEVICE_INDEX_ANALOG_LEFT: c_uint = 0;
pub const DEVICE_INDEX_ANALOG_RIGHT: c_uint = 1;

pub const MEMORY_SAVE_RAM: c_uint = 0;
pub const MEMORY_SYSTEM_RAM: c_uint = 2;

#[repr(C)]
pub struct Variable {
    pub key: *const c_char,
    pub value: *const c_char,
}

#[repr(C)]
pub struct GameInfo {
    pub path: *const c_char,
    pub data: *const c_void,
    pub size: usize,
    pub meta: *const c_char,
}

#[repr(C)]
#[derive(Default)]
pub struct GameGeometry {
    pub base_width: c_uint,
    pub base_height: c_uint,
    pub max_width: c_uint,
    pub max_height: c_uint,
    pub aspect_ratio: f32,
}

#[repr(C)]
#[derive(Default)]
pub struct SystemTiming {
    pub fps: f64,
    pub sample_rate: f64,
}

#[repr(C)]
#[derive(Default)]
pub struct SystemAvInfo {
    pub geometry: GameGeometry,
    pub timing: SystemTiming,
}

pub type SetRumbleStateFn = unsafe extern "C" fn(port: c_uint, effect: c_uint, strength: u16) -> bool;

/// `retro_rumble_interface`, filled in for the core.
#[repr(C)]
pub struct RumbleInterface {
    pub set_rumble_state: Option<SetRumbleStateFn>,
}

pub type HwContextFn = unsafe extern "C" fn();

/// `retro_hw_render_callback`: the GPU context a core asks for, and what it wants called around it.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct HwRenderCallback {
    pub context_type: c_uint,
    pub context_reset: Option<HwContextFn>,
    pub get_current_framebuffer: Option<unsafe extern "C" fn() -> usize>,
    pub get_proc_address: Option<unsafe extern "C" fn(*const c_char) -> *const c_void>,
    pub depth: bool,
    pub stencil: bool,
    pub bottom_left_origin: bool,
    pub version_major: c_uint,
    pub version_minor: c_uint,
    pub cache_context: bool,
    pub context_destroy: Option<HwContextFn>,
    pub debug_context: bool,
}

pub type EnvironmentFn = unsafe extern "C" fn(cmd: c_uint, data: *mut c_void) -> bool;
pub type VideoRefreshFn = unsafe extern "C" fn(data: *const c_void, width: c_uint, height: c_uint, pitch: usize);
pub type AudioSampleFn = unsafe extern "C" fn(left: i16, right: i16);
pub type AudioSampleBatchFn = unsafe extern "C" fn(data: *const i16, frames: usize) -> usize;
pub type InputPollFn = unsafe extern "C" fn();
pub type InputStateFn = unsafe extern "C" fn(port: c_uint, device: c_uint, index: c_uint, id: c_uint) -> i16;
