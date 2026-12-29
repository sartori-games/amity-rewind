use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

/// A map by places in programs, which nobody chooses to collide.
pub type PlaceMap<K, V> = HashMap<K, V, BuildHasherDefault<PlaceHasher>>;

/// Mixes words as they come (FxHash's step).
#[derive(Default)]
pub struct PlaceHasher(u64);

impl Hasher for PlaceHasher {
    fn finish(&self) -> u64 { self.0 }
    fn write(&mut self, bytes: &[u8]) { bytes.iter().for_each(|b| self.write_u64((*b).into())) }
    fn write_u32(&mut self, i: u32) { self.write_u64(i.into()) }
    fn write_u64(&mut self, i: u64) { self.0 = (self.0.rotate_left(5) ^ i).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95) }
}
