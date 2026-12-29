//! What is in flight in a vector unit's pipelines between two pairs, apart from the values: how old each entry is and
//! which registers it writes. A stretch of a program entered with the same `Pipes` always stalls the same, so the
//! compiler works its cycles out once. The values travel beside it, in a [`Carry`].

use super::abi::{self, FmacEntry, IaluEntry, VuRegs};

/// Cycles from an FMAC's issue, and from an integer load's, to its result being readable.
pub const FMAC_CYCLES: u32 = 4;
pub const INT_LOAD_CYCLES: u32 = 4;
/// The most entries an FMAC or IALU queue holds: one a cycle, each for four.
pub const QUEUE: usize = 4;
/// How many different MAC flags can be waiting: each FMAC entry's, the last computed and the last landed.
pub const FLAG_SLOTS: usize = QUEUE + 2;
/// And clip flags: each entry's and the last computed.
pub const CLIP_SLOTS: usize = QUEUE + 1;
/// An `InFlight::clip` that writes none.
pub const NO_CLIP: u8 = u8::MAX;

const FLAG_CLIP: u32 = 1 << abi::VI_CLIP;
const FLAG_STATUS: u32 = 1 << abi::VI_STATUS;
/// The status register's bits an FMAC leaves alone: the divider's.
const STATUS_DIVIDER: u32 = 0x30;
/// The status register's bits.
const STATUS_ALL: u32 = 0xfff;
/// Its sticky bits, which an FMAC only sets.
pub const STATUS_KEPT: u32 = 0xff0;

/// An FMAC's result on its way.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InFlight {
    /// Cycles since its issue, under `FMAC_CYCLES`.
    pub age: u8,
    /// The registers its halves write, 0 for none, and their lanes.
    pub regs: [u8; 2],
    pub lanes: [u8; 2],
    /// Which of the carry's flags it lands with.
    pub flag: u8,
    /// Which of its clip flags, or `NO_CLIP`.
    pub clip: u8,
}

/// An integer load's result on its way: the registers it writes, a bit each.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IntInFlight {
    pub age: u8,
    pub regs: u16,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Pipes {
    pub fmac: [InFlight; QUEUE],
    pub fmac_count: u8,
    pub ints: [IntInFlight; QUEUE],
    pub int_count: u8,
    /// Cycles until the divider's and the EFU's result land; 0 with none on its way.
    pub fdiv: u8,
    pub efu: u8,
    /// How many cycles a branch still reads `backup_reg` as it was before the last write.
    pub backup_cycles: u8,
    pub backup_reg: u8,
    /// The carry's flags of the last FMAC computed and of the last one landed.
    pub latest: u8,
    pub landed: u8,
    pub latest_clip: u8,
}

impl Pipes {
    /// All of it, in words to hash.
    pub fn words(&self) -> [u64; QUEUE + 3] {
        let mut words = [0; QUEUE + 3];
        for (word, f) in words.iter_mut().zip(&self.fmac) {
            *word = u64::from_le_bytes([f.age, f.regs[0], f.regs[1], f.lanes[0], f.lanes[1], f.flag, f.clip, 0]);
        }
        words[QUEUE] = self.ints.iter().fold(0, |word, e| word << 16 | u64::from(e.regs));
        let [a, b, c, d] = self.ints.map(|e| e.age);
        words[QUEUE + 1] = u64::from_le_bytes([a, b, c, d, self.fmac_count, self.int_count, self.latest, self.landed]);
        words[QUEUE + 2] = u64::from_le_bytes([self.latest_clip, self.fdiv, self.efu, self.backup_cycles, self.backup_reg, 0, 0, 0]);
        words
    }
}

/// The values that go with a `Pipes`, from one stretch of compiled code to the next, and where it stopped. Compiled
/// code reads and writes it by offset.
///
/// A MAC flag travels as the result it came from: per lane, a sign bit and whether the rest is zero, with a positive
/// number in the lanes the instruction didn't write. Nobody reads most flags, and then nobody computes them.
#[repr(C, align(16))]
#[derive(Clone, Copy, Default)]
pub struct Carry {
    pub flags: [[u32; 4]; FLAG_SLOTS],
    /// Every flag landed since the start, or-ed: its signs are the sticky ones.
    pub signs: [u32; 4],
    /// The least of them doubled, unsigned: a zero lane is a sticky zero.
    pub least: [u32; 4],
    pub clips: [u32; CLIP_SLOTS],
    /// The divider's bits of the last status computed.
    pub divider: u32,
    pub cycle: u64,
    /// Where the program goes on, in bytes.
    pub pc: u32,
}

const SIGN: u32 = 0x8000_0000;
/// A lane without a flag: any positive float.
pub const NO_FLAG_LANE: u32 = 0x3f80_0000;

/// A flag from its zero and sign nibbles, x in bit 3.
fn flag_of(mac: u32) -> [u32; 4] {
    std::array::from_fn(|lane| {
        let zero = mac >> (3 - lane) & 1 != 0;
        let sign = mac >> (7 - lane) & 1 != 0;
        (if sign { SIGN } else { 0 }) | (if zero { 0 } else { NO_FLAG_LANE })
    })
}

/// The MAC flags' zero and sign nibbles of a flag.
fn mac_of(flag: &[u32; 4]) -> u32 {
    flag.iter().enumerate().fold(0, |mac, (lane, &word)| mac | u32::from(word << 1 == 0) << (3 - lane) | (word >> 31) << (7 - lane))
}

/// The status register's summary of MAC flags: any zero, any sign.
fn summary(mac: u32) -> u32 {
    u32::from(mac & 0xf != 0) | u32::from(mac & 0xf0 != 0) << 1
}

/// Hands out a carry's slots, one for each different value.
struct Slots<'a, T, const N: usize> {
    values: &'a mut [T; N],
    used: usize,
}

impl<T: PartialEq + Copy, const N: usize> Slots<'_, T, N> {
    /// The last slot handed out when it holds `value`, else a new one: what follows only depends on which are the same
    /// when the entries that share a flag stand next to each other, as they do in a queue.
    fn put(&mut self, value: T) -> u8 {
        if self.used == 0 || self.values[self.used - 1] != value {
            self.values[self.used] = value;
            self.used += 1;
        }
        (self.used - 1) as u8
    }
}

/// What is in flight in `vu`, with its values in `carry` (all but `pc`). None for a state compiled code doesn't
/// go on from: inside a branch's or an end's last pair, or with flags only an instruction it leaves to the interpreter
/// makes. A few steps lead out of one.
pub fn capture(vu: &VuRegs, carry: &mut Carry) -> Option<Pipes> {
    if vu.branch != 0 || vu.ebit != 0 || vu.take_delay_branch != 0 {
        return None;
    }
    let mut pipes = Pipes::default();
    let mac_and_summary = |mac: u32, status: u32| (mac & !0xff == 0 && status & 0xf == summary(mac)).then_some(mac);
    // Taken by the next pair at the soonest, whether it has been ready for one cycle or a thousand.
    let age = |issued: u64, cycles: u32| -> Option<u8> {
        let age = u64::min(vu.cycle.checked_sub(issued)?, u64::from(cycles) - 1);
        Some(age as u8)
    };

    let landed = mac_and_summary(vu.vi[abi::VI_MAC][0], vu.vi[abi::VI_STATUS][0])?;
    let latest = mac_and_summary(vu.mac, vu.status)?;
    if vu.vi[abi::VI_STATUS][0] & !STATUS_ALL != 0 || vu.status & !(STATUS_DIVIDER | 0xf) != 0 {
        return None;
    }
    let mut macs = [0u32; FLAG_SLOTS];
    let mut flags = Slots { values: &mut macs, used: 0 };
    let mut clips = Slots { values: &mut carry.clips, used: 0 };
    pipes.landed = flags.put(landed);
    for i in 0..vu.fmac_count as usize {
        let e = &vu.fmac[(vu.fmac_read as usize + i) % QUEUE];
        if e.cycles != FMAC_CYCLES || e.flag_regs & FLAG_STATUS != 0 {
            return None;
        }
        pipes.fmac[i] = InFlight {
            age: age(e.issued, FMAC_CYCLES)?,
            regs: [e.reg_upper as u8, e.reg_lower as u8],
            lanes: [if e.reg_upper != 0 { e.lanes_upper as u8 } else { 0 }, if e.reg_lower != 0 { e.lanes_lower as u8 } else { 0 }],
            flag: flags.put(mac_and_summary(e.mac, e.status)?),
            clip: if e.flag_regs & FLAG_CLIP != 0 { clips.put(e.clip) } else { NO_CLIP },
        };
    }
    pipes.fmac_count = vu.fmac_count as u8;
    pipes.latest = flags.put(latest);
    pipes.latest_clip = clips.put(vu.clip);

    for i in 0..vu.ialu_count as usize {
        let e = &vu.ialu[(vu.ialu_read as usize + i) % QUEUE];
        if e.cycles != INT_LOAD_CYCLES {
            return None;
        }
        pipes.ints[i] = IntInFlight { age: age(e.issued, INT_LOAD_CYCLES)?, regs: e.regs as u16 };
    }
    pipes.int_count = vu.ialu_count as u8;

    // One that landed while nothing ran is taken by the next pair, a cycle from now.
    let left = |issued: u64, cycles: u32| u8::try_from((issued + u64::from(cycles)).saturating_sub(vu.cycle).max(1)).ok();
    if vu.fdiv.enable != 0 {
        if vu.fdiv.status & !(STATUS_DIVIDER | 0xf) != 0 {
            return None;
        }
        pipes.fdiv = left(vu.fdiv.issued, vu.fdiv.cycles)?;
    }
    if vu.efu.enable != 0 {
        pipes.efu = left(vu.efu.issued, vu.efu.cycles)?;
    }
    if vu.vi_backup_cycles != 0 {
        pipes.backup_cycles = vu.vi_backup_cycles;
        pipes.backup_reg = vu.vi_old_reg as u8;
    }

    carry.flags = macs.map(flag_of);
    carry.signs = [0; 4];
    carry.least = [u32::MAX; 4];
    carry.divider = vu.status & STATUS_DIVIDER;
    carry.cycle = vu.cycle;
    Some(pipes)
}

/// Writes back what `capture` takes, as compiled code left it: `vu` then stands where the interpreter would have it.
pub fn restore(vu: &mut VuRegs, pipes: &Pipes, carry: &Carry) {
    let mac = |slot: u8| mac_of(&carry.flags[slot as usize]);
    vu.cycle = carry.cycle;
    vu.vi[abi::VI_TPC][0] = carry.pc;
    vu.branch = 0;
    vu.ebit = 0;

    vu.mac = mac(pipes.latest);
    vu.status = summary(vu.mac) | carry.divider;
    vu.clip = carry.clips[pipes.latest_clip as usize];
    let landed = mac(pipes.landed);
    let sticky = u32::from(carry.least.contains(&0)) | u32::from(carry.signs.iter().any(|w| w & SIGN != 0)) << 1;
    vu.vi[abi::VI_MAC][0] = landed;
    vu.vi[abi::VI_STATUS][0] = vu.vi[abi::VI_STATUS][0] & STATUS_KEPT | summary(landed) | sticky << 6;

    for (i, f) in pipes.fmac[..pipes.fmac_count as usize].iter().enumerate() {
        let mac = mac(f.flag);
        vu.fmac[i] = FmacEntry {
            reg_upper: f.regs[0].into(),
            reg_lower: f.regs[1].into(),
            flag_regs: if f.clip == NO_CLIP { 0 } else { FLAG_CLIP },
            lanes_upper: f.lanes[0].into(),
            lanes_lower: f.lanes[1].into(),
            issued: vu.cycle - u64::from(f.age),
            cycles: FMAC_CYCLES,
            mac,
            status: summary(mac),
            clip: if f.clip == NO_CLIP { 0 } else { carry.clips[f.clip as usize] },
        };
    }
    vu.fmac_read = 0;
    vu.fmac_count = pipes.fmac_count.into();
    vu.fmac_write = vu.fmac_count % QUEUE as u32;

    for (i, e) in pipes.ints[..pipes.int_count as usize].iter().enumerate() {
        vu.ialu[i] = IaluEntry { regs: e.regs.into(), issued: vu.cycle - u64::from(e.age), cycles: INT_LOAD_CYCLES };
    }
    vu.ialu_read = 0;
    vu.ialu_count = pipes.int_count.into();
    vu.ialu_write = vu.ialu_count % QUEUE as u32;
    vu.vi_backup_cycles = pipes.backup_cycles;
    vu.vi_old_reg = pipes.backup_reg.into();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_flag_survives_its_travel_as_a_result() {
        for mac in 0..=0xff {
            assert_eq!(mac_of(&flag_of(mac)), mac);
        }
    }

    #[test]
    fn the_flag_of_a_result_is_its_zeros_and_signs_by_lane() {
        assert_eq!(mac_of(&[0x8000_0000, 0, 0xbf80_0000, 0x3f80_0000]), 0b1010_1100);
    }
}
