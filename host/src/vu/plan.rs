//! How a stretch of a micro program runs, worked out before any code is written for it: its pairs, the cycle each runs
//! at after its stalls, what lands in between, and where the program can go next. The timing is the interpreter's
//! (pcsx2/VUstep.h, VUpipes.h), which waits, lands results, runs the pair, then sends its own on their way.

use super::abi::{HalfFacts, pipe};
use super::decode::{self, Fields, Lower, Upper};
use super::pipes::{FMAC_CYCLES, INT_LOAD_CYCLES, InFlight, IntInFlight, NO_CLIP, Pipes, QUEUE};

/// The upper word's control bits.
const BIT_I: u32 = 0x8000_0000;
const BIT_E: u32 = 0x4000_0000;
const BIT_M: u32 = 0x2000_0000;
/// They raise an interrupt on the EE when it asked for one: the interpreter's.
const BITS_D_T: u32 = 0x1800_0000;

/// A block's most pairs: a long straight program is several, so that one left halfway loses little.
const PAIRS_MAX: usize = 64;
/// Pairs the interpreter steps after a stop that isn't an instruction it alone runs: enough to be past what stopped it.
const STEPS_PAST: u32 = 2;

/// Where a stretch starts, and with what in flight.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Key {
    /// In bytes.
    pub pc: u32,
    pub pipes: Pipes,
    /// The cycles left to run, for a stretch cut to end with them; 0 for one that isn't.
    pub cut: u16,
}

impl std::hash::Hash for Key {
    /// A word for several fields: it is looked up thousands of times a frame.
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        state.write_u64(u64::from(self.pc) << 16 | u64::from(self.cut));
        for word in self.pipes.words() {
            state.write_u64(word);
        }
    }
}

/// A result landing in the registers programs read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Landing {
    /// An FMAC's flags, and its clip flags when it computed any: which of the block's.
    Fmac { flag: usize, clip: Option<usize> },
    Fdiv,
    Efu,
}

/// One pair, at the time it runs.
#[derive(Clone, Debug)]
pub struct Step {
    pub pc: u32,
    /// Cycles from the block's start to where its halves run.
    pub cycle: u32,
    pub lands: Vec<Landing>,
    pub upper: Upper,
    pub upper_code: u32,
    /// None when the pair has no lower half to run, or both halves write one register.
    pub lower: Option<Lower>,
    pub lower_code: u32,
    pub lower_facts: HalfFacts,
    /// The I register's new value, after the pair.
    pub immediate: Option<u32>,
    /// The register a branch here reads as it was before its last write.
    pub reads_old: Option<u8>,
}

/// What follows a block's last pair.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum After {
    /// The program goes on at `Next`.
    Runs,
    /// So does it, once the caller has looked at the unit.
    Looks,
    /// It is over.
    Ends,
    /// It goes on, with so many pairs for the interpreter first.
    Steps(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Next {
    At(u32),
    /// By the condition of the block's branch.
    Either { taken: u32, fallen: u32 },
    /// Where the block's JR or JALR says.
    Register,
}

/// A block: a run of pairs up to a branch.
#[derive(Clone, Debug)]
pub struct Plan {
    pub key: Key,
    pub steps: Vec<Step>,
    /// How many cycles it takes, and how many from its start to the last pair's: the program only starts a pair with
    /// cycles left to run.
    pub cycles: u32,
    pub last_start: u32,
    pub after: After,
    pub next: Next,
    /// What it leaves in flight, and which of the block's flags and clip flags its slots stand for. The block's are
    /// numbered from those it is entered with (`Pipes`' slots), then each one computed.
    pub out: Pipes,
    pub out_flags: Vec<usize>,
    pub out_clips: Vec<usize>,
}

/// A program's words, and what the core knows of an instruction.
pub struct Program<'a> {
    pub unit: usize,
    pub micro: &'a [u8],
    pub describe: &'a dyn Fn(bool, u32) -> HalfFacts,
}

/// A pair as decoded, before its timing.
struct Pair {
    pc: u32,
    upper_code: u32,
    lower_code: u32,
    upper: Upper,
    lower: Option<Lower>,
    upper_facts: HalfFacts,
    lower_facts: HalfFacts,
}

impl Pair {
    fn is_branch(&self) -> bool { self.lower_facts.pipe == pipe::BRANCH }
    fn has(&self, bits: u32) -> bool { self.upper_code & bits != 0 }
}

impl Program<'_> {
    /// The pair at `pc`, or None for the interpreter's: an instruction the compiler leaves to it, or the memory's last
    /// pair, after which the program counter wraps.
    fn pair(&self, pc: u32) -> Option<Pair> {
        let at = pc as usize;
        if at + 16 > self.micro.len() {
            return None;
        }
        let word = |at: usize| u32::from_le_bytes(self.micro[at..at + 4].try_into().expect("four bytes"));
        let (lower_code, upper_code) = (word(at), word(at + 4));
        if upper_code & BITS_D_T != 0 {
            return None;
        }
        let upper = decode::upper(upper_code)?;
        let upper_facts = (self.describe)(true, upper_code);
        if upper_code & BIT_I != 0 {
            return Some(Pair { pc, upper_code, lower_code, upper, lower: None, upper_facts, lower_facts: HalfFacts::default() });
        }
        let lower = decode::lower(self.unit, lower_code)?;
        let lower_facts = (self.describe)(false, lower_code);
        // Both halves write one register, or on VU1 both the clip flags: the upper's stays, and the lower half isn't run.
        let both_clip = upper == Upper::Clip && lower == Lower::SetClip;
        if both_clip && self.unit == 0 {
            // VU0 runs both: too rare to be worth writing.
            return None;
        }
        let one_register = upper_facts.vf_write != 0 && lower_facts.vf_write == upper_facts.vf_write;
        let dropped = one_register || both_clip;
        Some(Pair { pc, upper_code, lower_code, upper, lower: (!dropped).then_some(lower), upper_facts, lower_facts })
    }

    /// The pairs that run together from `pc`: one, or a branch or a program's end with the pair after it. None when any of
    /// them is the interpreter's.
    fn group(&self, pc: u32) -> Option<(Pair, Option<Pair>)> {
        let first = self.pair(pc)?;
        if !first.is_branch() && !first.has(BIT_E) {
            return Some((first, None));
        }
        let last = self.pair(pc + 8)?;
        let hands_over = self.unit == 0 && (first.has(BIT_M) || last.has(BIT_M));
        (!last.is_branch() && !last.has(BIT_E) && !hands_over).then_some((first, Some(last)))
    }

    /// The block at `key`. One without steps starts with a pair for the interpreter.
    pub fn plan(&self, key: Key) -> Plan {
        let mut timing = Timing::enter(&key);
        let mut steps = Vec::new();
        let mut pc = key.pc;
        let mut last_start = 0;
        let mut next = None;
        let over = |cycle: u32| key.cut != 0 && cycle >= u32::from(key.cut);
        let after = loop {
            if steps.len() >= PAIRS_MAX || over(timing.cycle) {
                break After::Runs;
            }
            let Some((first, last)) = self.group(pc) else { break After::Steps(1) };
            let ends = first.has(BIT_E);
            let hands_over = self.unit == 0 && first.has(BIT_M);
            let branch = (first.is_branch(), first.lower, first.lower_code);
            let before = timing.clone();
            last_start = timing.cycle;
            steps.push(timing.step(first));
            pc += 8;
            if let Some(last) = last {
                if over(timing.cycle) {
                    // The cycles run out between the two: both are the interpreter's.
                    timing = before;
                    steps.pop();
                    pc -= 8;
                    break After::Steps(STEPS_PAST);
                }
                last_start = timing.cycle;
                steps.push(timing.step(last));
                pc += 8;
            }
            if let (true, lower, code) = branch {
                next = Some(self.after_branch(lower, code, pc));
            }
            if ends {
                break After::Ends;
            }
            if hands_over {
                break After::Looks;
            }
            if next.is_some() {
                break After::Runs;
            }
        };
        let (out, out_flags, out_clips) = timing.leave();
        Plan { key, cycles: timing.cycle, last_start, after, next: next.unwrap_or(Next::At(pc)), steps, out, out_flags, out_clips }
    }

    /// Where a branch leads whose last pair ends at `end`.
    fn after_branch(&self, lower: Option<Lower>, code: u32, end: u32) -> Next {
        // From the pair after the branch.
        let target = (end as i32 - 8 + Fields(code).imm11() * 8) as u32 & (self.micro.len() as u32 - 1);
        match lower {
            Some(Lower::Branch(_)) => Next::Either { taken: target, fallen: end },
            Some(Lower::JumpToInt { .. }) => Next::Register,
            _ => Next::At(target),
        }
    }
}

/// An entry of a queue while a block is planned: when it was issued, from the block's start.
#[derive(Clone, Copy)]
struct Issued<T> {
    at: i32,
    entry: T,
}

/// The pipelines as a block goes.
#[derive(Clone)]
struct Timing {
    /// Cycles since the block's start.
    cycle: u32,
    /// `flag` and `clip` count from the block's (`Plan::out_flags`), unlike in a `Pipes`.
    fmac: Vec<Issued<FmacInBlock>>,
    ints: Vec<Issued<u16>>,
    /// When the divider's and the EFU's results land.
    fdiv: Option<u32>,
    efu: Option<u32>,
    backup: Option<(u8, u8)>,
    latest: usize,
    landed: usize,
    latest_clip: usize,
    flags: usize,
    clips: usize,
}

#[derive(Clone, Copy)]
struct FmacInBlock {
    regs: [u8; 2],
    lanes: [u8; 2],
    flag: usize,
    clip: Option<usize>,
}

impl Timing {
    fn enter(key: &Key) -> Timing {
        let p = &key.pipes;
        let lands = |left: u8| (left != 0).then_some(u32::from(left));
        Timing {
            cycle: 0,
            fmac: p.fmac[..p.fmac_count as usize]
                .iter()
                .map(|f| Issued { at: -i32::from(f.age), entry: FmacInBlock { regs: f.regs, lanes: f.lanes, flag: f.flag.into(), clip: (f.clip != NO_CLIP).then_some(f.clip.into()) } })
                .collect(),
            ints: p.ints[..p.int_count as usize].iter().map(|e| Issued { at: -i32::from(e.age), entry: e.regs }).collect(),
            fdiv: lands(p.fdiv),
            efu: lands(p.efu),
            backup: (p.backup_cycles != 0).then_some((p.backup_reg, p.backup_cycles)),
            latest: p.latest.into(),
            landed: p.landed.into(),
            latest_clip: p.latest_clip.into(),
            flags: usize::from(p.latest) + 1,
            clips: usize::from(p.latest_clip) + 1,
        }
    }

    /// Runs `pair`: its stalls, what lands before it, and what it sends on its way.
    fn step(&mut self, pair: Pair) -> Step {
        let started = self.cycle;
        self.cycle += 1;
        for facts in [&pair.upper_facts, &pair.lower_facts] {
            self.wait_for_registers(facts);
        }
        self.wait_for_unit(&pair.lower_facts);
        let lands = self.land();
        if let Some((_, left)) = &mut self.backup {
            *left = left.saturating_sub((self.cycle - started).min(u8::MAX.into()) as u8);
            self.backup = self.backup.filter(|b| b.1 != 0);
        }
        let reads_old = self.backup.map(|b| b.0);

        let step = Step {
            pc: pair.pc,
            cycle: self.cycle,
            lands,
            upper: pair.upper,
            upper_code: pair.upper_code,
            lower: pair.lower,
            lower_code: pair.lower_code,
            lower_facts: pair.lower_facts,
            immediate: pair.has(BIT_I).then_some(pair.lower_code),
            reads_old,
        };

        let mut clip = None;
        if matches!(pair.upper, Upper::Fmac { .. } | Upper::Outer { .. }) {
            self.latest = self.flags;
            self.flags += 1;
        }
        if pair.upper == Upper::Clip || pair.lower == Some(Lower::SetClip) {
            self.latest_clip = self.clips;
            self.clips += 1;
            clip = Some(self.latest_clip);
        }
        if let Some(reg) = step.lower.and_then(|op| backed_up(op, Fields(pair.lower_code))) {
            self.backup = Some((reg, 2));
        }
        self.issue(&pair, clip);
        step
    }

    /// Only the FMACs, the divider and the EFU read vector registers through the pipelines.
    fn wait_for_registers(&mut self, facts: &HalfFacts) {
        if !matches!(facts.pipe, pipe::FMAC | pipe::FDIV | pipe::EFU) {
            return;
        }
        let mut until = 0;
        for (&reg, &lanes) in facts.vf_read.iter().zip(&facts.vf_read_lanes) {
            for f in &self.fmac {
                let writes = |half: usize| f.entry.regs[half] != 0 && u32::from(f.entry.regs[half]) == reg && u32::from(f.entry.lanes[half]) & lanes != 0;
                if writes(0) || writes(1) {
                    until = until.max(f.at + FMAC_CYCLES as i32);
                }
            }
        }
        self.cycle = self.cycle.max(until as u32);
    }

    fn wait_for_unit(&mut self, facts: &HalfFacts) {
        match facts.pipe {
            pipe::FDIV => self.cycle = self.cycle.max(self.fdiv.unwrap_or(0)),
            // A stall for the EFU is over a cycle before P is written; nothing can tell, so P lands then.
            pipe::EFU => {
                if let Some(at) = &mut self.efu {
                    *at -= 1;
                    self.cycle = self.cycle.max(*at);
                }
            }
            pipe::BRANCH => {
                for e in &self.ints {
                    if u32::from(e.entry) & facts.vi_read != 0 {
                        self.cycle = self.cycle.max((e.at + INT_LOAD_CYCLES as i32) as u32);
                    }
                }
            }
            _ => {}
        }
    }

    fn land(&mut self) -> Vec<Landing> {
        let now = self.cycle as i32;
        let mut lands = Vec::new();
        while let Some(f) = self.fmac.first().filter(|f| now - f.at >= FMAC_CYCLES as i32) {
            lands.push(Landing::Fmac { flag: f.entry.flag, clip: f.entry.clip });
            self.landed = f.entry.flag;
            self.fmac.remove(0);
        }
        if self.fdiv.is_some_and(|at| at <= self.cycle) {
            self.fdiv = None;
            lands.push(Landing::Fdiv);
        }
        if self.efu.is_some_and(|at| at <= self.cycle) {
            self.efu = None;
            lands.push(Landing::Efu);
        }
        while self.ints.first().is_some_and(|e| now - e.at >= INT_LOAD_CYCLES as i32) {
            self.ints.remove(0);
        }
        lands
    }

    fn issue(&mut self, pair: &Pair, clip: Option<usize>) {
        let at = self.cycle as i32;
        let (u, l) = (&pair.upper_facts, &pair.lower_facts);
        let half = |facts: &HalfFacts| if facts.pipe == pipe::FMAC && facts.vf_write != 0 { (facts.vf_write as u8, facts.vf_write_lanes as u8) } else { (0, 0) };
        if u.pipe == pipe::FMAC || l.pipe == pipe::FMAC {
            let (upper, lower) = (half(u), half(l));
            self.fmac.push(Issued { at, entry: FmacInBlock { regs: [upper.0, lower.0], lanes: [upper.1, lower.1], flag: self.latest, clip } });
        }
        match l.pipe {
            pipe::FDIV if l.vi_write != 0 => self.fdiv = Some(self.cycle + l.cycles),
            pipe::EFU if l.vi_write != 0 => self.efu = Some(self.cycle + l.cycles),
            pipe::IALU if l.cycles != 0 => self.ints.push(Issued { at, entry: l.vi_write as u16 }),
            _ => {}
        }
    }

    /// What is in flight now, with the flags it needs in slots of its own.
    fn leave(&self) -> (Pipes, Vec<usize>, Vec<usize>) {
        fn slot(of: &mut Vec<usize>, id: usize) -> u8 {
            if of.last() != Some(&id) {
                of.push(id);
            }
            (of.len() - 1) as u8
        }
        let (mut flags, mut clips) = (Vec::new(), Vec::new());
        let now = self.cycle as i32;
        let mut p = Pipes::default();
        p.landed = slot(&mut flags, self.landed);
        debug_assert!(self.fmac.len() <= QUEUE && self.ints.len() <= QUEUE);
        for (to, f) in p.fmac.iter_mut().zip(&self.fmac) {
            *to = InFlight {
                age: (now - f.at) as u8,
                regs: f.entry.regs,
                lanes: f.entry.lanes,
                flag: slot(&mut flags, f.entry.flag),
                clip: f.entry.clip.map_or(NO_CLIP, |clip| slot(&mut clips, clip)),
            };
        }
        p.fmac_count = self.fmac.len() as u8;
        p.latest = slot(&mut flags, self.latest);
        p.latest_clip = slot(&mut clips, self.latest_clip);
        for (to, e) in p.ints.iter_mut().zip(&self.ints) {
            *to = IntInFlight { age: (now - e.at) as u8, regs: e.entry };
        }
        p.int_count = self.ints.len() as u8;
        let left = |at: Option<u32>| at.map_or(0, |at| (at - self.cycle) as u8);
        p.fdiv = left(self.fdiv);
        p.efu = left(self.efu);
        if let Some((reg, cycles)) = self.backup {
            (p.backup_reg, p.backup_cycles) = (reg, cycles);
        }
        (p, flags, clips)
    }
}

/// The register whose value before `op`'s write a branch right after it still reads: the integer unit's own results do
/// that, not what is loaded or read from the flags.
pub fn backed_up(op: Lower, f: Fields) -> Option<u8> {
    use decode::Place;
    match op {
        Lower::IntAdd | Lower::IntSub | Lower::IntAnd | Lower::IntOr => (f.fd() != 0).then_some(f.fd() as u8),
        Lower::IntAddConst(_) | Lower::LaneToInt => (f.ft() != 0).then_some(f.ft() as u8),
        Lower::Load(Place::ThenIncrement | Place::DecrementFirst) => Some(f.fs() as u8),
        Lower::Store(Place::ThenIncrement | Place::DecrementFirst) => Some(f.ft() as u8),
        _ => None,
    }
}
