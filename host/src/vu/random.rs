//! Programs and registers made at random, to run on a unit two ways and compare: what a game uses is a part of what the
//! units can do, and seldom its corners.

use super::abi::{self, VuRegs};
use super::decode;

/// A program's length, in pairs; short, so that its branches meet themselves.
pub const PAIRS: u32 = 48;
/// Words worth meeting: zeros, denormals, the least and the largest numbers, exponent 255, one and its neighbours.
const ODD_WORDS: [u32; 14] = [
    0, 0x8000_0000, 1, 0x807f_ffff, 0x0080_0000, 0x8080_0000, 0x7f7f_ffff, 0xff7f_ffff, 0x7f80_0000, 0xffc0_0001, 0x7fff_ffff, 0x3f80_0000, 0x3f80_0001, 0xbf7f_ffff,
];

/// Numbers from a seed (SplitMix64).
pub struct Random(pub u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ z >> 30).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ z >> 27).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ z >> 31
    }
    pub fn below(&mut self, n: u32) -> u32 { (self.next() % u64::from(n)) as u32 }
    pub fn one_in(&mut self, n: u32) -> bool { self.below(n) == 0 }

    pub fn word(&mut self) -> u32 {
        match self.below(4) {
            0 => ODD_WORDS[self.below(ODD_WORDS.len() as u32) as usize],
            1 => self.next() as u32,
            // Around one, where sums cancel and products round.
            _ => (self.next() as u32 & 0x807f_ffff) | (120 + self.below(16)) << 23,
        }
    }

    /// The register fields of a code: a few registers, so that pairs depend on each other.
    fn fields(&mut self) -> u32 {
        let reg = |r: &mut Self| {
            let registers = if r.one_in(8) { 16 } else { 5 };
            r.below(registers)
        };
        let lanes = if self.one_in(2) { 15 } else { self.below(16) };
        lanes << 21 | reg(self) << 16 | reg(self) << 11 | reg(self) << 6
    }

    fn upper(&mut self) -> u32 {
        loop {
            let code = if self.one_in(3) { 0x3c | self.below(4) | self.fields() & !0x7c0 | self.below(12) << 6 } else { self.below(0x30) | self.fields() };
            if decode::upper(code).is_some() {
                return code;
            }
        }
    }

    fn lower(&mut self, unit: usize) -> u32 {
        loop {
            let code = match self.below(8) {
                0..=2 => 0x40 << 25 | 0x3c | self.below(4) | self.fields() & !0x7c0 | (0x0c + self.below(0x13)) << 6,
                3 => 0x40 << 25 | 0x30 | self.below(6) | self.fields(),
                // Branches near by, back and forth.
                4 => (0x20 + self.below(16)) << 25 | self.fields() & !0x7ff | (self.below(24).wrapping_sub(12) & 0x7ff),
                5 => (0x10 + self.below(13)) << 25 | self.fields() | self.below(0x100),
                _ => (self.below(10)) << 25 | self.fields() & !0x7ff | (self.below(16).wrapping_sub(8) & 0x7ff),
            };
            if decode::lower(unit, code).is_some() {
                return code;
            }
        }
    }

    pub fn program(&mut self, unit: usize) -> Vec<u8> {
        let mut bytes = Vec::new();
        for pair in 0..PAIRS {
            let last = pair == PAIRS - 2;
            let immediate = self.one_in(24);
            let mut upper = self.upper() | if immediate { 0x8000_0000 } else { 0 };
            if last || self.one_in(40) {
                upper |= 0x4000_0000;
            }
            if unit == 0 && self.one_in(40) {
                upper |= 0x2000_0000;
            }
            let lower = if immediate { self.word() } else { self.lower(unit) };
            bytes.extend_from_slice(&lower.to_le_bytes());
            bytes.extend_from_slice(&upper.to_le_bytes());
        }
        bytes
    }

    pub fn registers(&mut self, vu: &mut VuRegs) {
        for reg in &mut vu.vf[1..] {
            *reg = std::array::from_fn(|_| self.word());
        }
        for reg in &mut vu.vi[1..16] {
            reg[0] = if self.one_in(3) { self.next() as u32 & 0xffff } else { self.below(PAIRS) };
        }
        vu.acc = std::array::from_fn(|_| self.word());
        for reg in [abi::VI_I, abi::VI_Q, abi::VI_P] {
            vu.vi[reg][0] = self.word();
        }
        vu.vi[abi::VI_CLIP][0] = self.next() as u32 & 0xff_ffff;
        vu.clip = self.next() as u32 & 0xff_ffff;
    }
}
