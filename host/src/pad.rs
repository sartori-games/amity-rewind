//! One controller's state for one frame: the only thing rollback sends between peers.

use serde::{Deserialize, Serialize};

/// Buttons as a libretro joypad bitmask: bit `n` is `RETRO_DEVICE_ID_JOYPAD_n`
/// (0 B/Cross, 1 Y/Square, 2 Select, 3 Start, 4 Up, 5 Down, 6 Left, 7 Right,
/// 8 A/Circle, 9 X/Triangle, 10 L1, 11 R1, 12 L2, 13 R2, 14 L3, 15 R3).
/// Sticks are signed bytes, centre 0, and scale to libretro's ±32767 when the core reads them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pad {
    pub buttons: u16,
    pub left_x: i8,
    pub left_y: i8,
    pub right_x: i8,
    pub right_y: i8,
}

/// How hard a pad's two motors run, 0 still to 255: the DualShock's large, heavy one and its small, buzzing one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Motors {
    pub strong: u8,
    pub weak: u8,
}

/// The wire size of a `Pad` in the game window's input message.
pub const PAD_BYTES: usize = 6;

impl Pad {
    pub fn from_bytes(bytes: &[u8; PAD_BYTES]) -> Self {
        Pad {
            buttons: u16::from_le_bytes([bytes[0], bytes[1]]),
            left_x: bytes[2] as i8,
            left_y: bytes[3] as i8,
            right_x: bytes[4] as i8,
            right_y: bytes[5] as i8,
        }
    }

    pub fn axis(self, stick: u32, axis: u32) -> i16 {
        let value = match (stick, axis) {
            (0, 0) => self.left_x,
            (0, _) => self.left_y,
            (_, 0) => self.right_x,
            _ => self.right_y,
        };
        // i8::MIN maps to -32768 and i8::MAX to 32512: the core reads only the top byte.
        i16::from(value) << 8
    }
}
