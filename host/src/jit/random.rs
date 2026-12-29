//! Random numbers for tests that compare two ways of running the same.

/// Words worth meeting: zeros, denormals, the least and the largest numbers, exponent 255, one and its neighbours.
const ODD_WORDS: [u32; 14] = [
    0, 0x8000_0000, 1, 0x807f_ffff, 0x0080_0000, 0x8080_0000, 0x7f7f_ffff, 0xff7f_ffff, 0x7f80_0000, 0xffc0_0001, 0x7fff_ffff, 0x3f80_0000, 0x3f80_0001, 0xbf7f_ffff,
];

/// Numbers from a seed (SplitMix64).
pub struct Random(pub u64);

impl Random {
    pub fn next(&mut self) -> u64 {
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
}
