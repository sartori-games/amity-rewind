//! The slice of the libretro C API (`libretro.h`, API version 1) that Rewind's frontend speaks.
//! Values are copied from the header; only what the hosted cores ask for is declared.

use std::ffi::{c_char, c_uint, c_void};

pub const API_VERSION: c_uint = 1;

pub const ENV_GET_CAN_DUPE: c_uint = 3;
pub const ENV_GET_SYSTEM_DIRECTORY: c_uint = 9;
pub const ENV_SET_PIXEL_FORMAT: c_uint = 10;
pub const ENV_GET_VARIABLE: c_uint = 15;
pub const ENV_GET_VARIABLE_UPDATE: c_uint = 17;
pub const ENV_GET_SAVE_DIRECTORY: c_uint = 31;
pub const ENV_GET_CORE_OPTIONS_VERSION: c_uint = 52;
/// `RETRO_ENVIRONMENT_EXPERIMENTAL` is or'ed into the experimental commands.
const ENV_EXPERIMENTAL: c_uint = 0x10000;
pub const ENV_GET_AUDIO_VIDEO_ENABLE: c_uint = 47 | ENV_EXPERIMENTAL;
pub const ENV_GET_INPUT_BITMASKS: c_uint = 51 | ENV_EXPERIMENTAL;

/// Bits of `GET_AUDIO_VIDEO_ENABLE`: a frame replayed during a rollback asks for neither.
pub const AV_ENABLE_VIDEO: i32 = 1;
pub const AV_ENABLE_AUDIO: i32 = 2;

pub const PIXEL_FORMAT_0RGB1555: c_uint = 0;
pub const PIXEL_FORMAT_XRGB8888: c_uint = 1;
pub const PIXEL_FORMAT_RGB565: c_uint = 2;

pub const DEVICE_JOYPAD: c_uint = 1;
pub const DEVICE_ANALOG: c_uint = 5;
/// `RETRO_DEVICE_SUBCLASS(RETRO_DEVICE_ANALOG, 1)`: pcsx_rearmed's DualShock (2 is its NeGcon). LRPS2's
/// DualShock 2 is a plain `DEVICE_JOYPAD`: it leaves a port it doesn't know empty.
pub const DEVICE_DUALSHOCK: c_uint = ((1 + 1) << 8) | DEVICE_ANALOG;

pub const DEVICE_ID_JOYPAD_MASK: c_uint = 256;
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

pub type EnvironmentFn = unsafe extern "C" fn(cmd: c_uint, data: *mut c_void) -> bool;
pub type VideoRefreshFn = unsafe extern "C" fn(data: *const c_void, width: c_uint, height: c_uint, pitch: usize);
pub type AudioSampleFn = unsafe extern "C" fn(left: i16, right: i16);
pub type AudioSampleBatchFn = unsafe extern "C" fn(data: *const i16, frames: usize) -> usize;
pub type InputPollFn = unsafe extern "C" fn();
pub type InputStateFn = unsafe extern "C" fn(port: c_uint, device: c_uint, index: c_uint, id: c_uint) -> i16;
