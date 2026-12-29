//! Checks each block the compiler runs against the core's interpreter, on the program being played (the `vu-check`
//! feature): the interpreter goes first and is undone, then the code runs, and what they leave has to be the same.

use std::mem::offset_of;

use super::abi::{EeRegs, FpuRegs, Offer};
use super::decode::{Op, Word};
use super::plan::{Plan, Step};
use super::write::VU0_RUNS;
use crate::vu::abi::{VI_VPU_STAT, VuRegs};

/// An event so far ahead that neither runs into it.
const NEVER: u64 = 1 << 62;
const LINE_BYTES: usize = 16;
const VI_BYTES: usize = 16;

/// What a block may change but memory.
pub(super) struct State {
    regs: EeRegs,
    fpu: FpuRegs,
    vu0: VuRegs,
    block_cycles: u32,
    last_branch_to: u32,
}

impl State {
    /// # Safety
    /// As `Compiler::run`.
    pub unsafe fn of(offer: &Offer) -> State {
        // SAFETY: the caller's.
        unsafe { State { regs: offer.regs.read(), fpu: offer.fpu.read(), vu0: offer.vu0.read(), block_cycles: *offer.block_cycles, last_branch_to: *offer.last_branch_to } }
    }

    /// # Safety
    /// As `State::of`.
    pub unsafe fn put_back(&self, offer: &Offer) {
        // SAFETY: the caller's.
        unsafe {
            offer.regs.copy_from(&raw const self.regs, 1);
            offer.fpu.copy_from(&raw const self.fpu, 1);
            // But for the units' status, which VU1's thread writes too: an old one would have VU1 run for ever.
            let (whole, status) = (size_of::<VuRegs>(), offset_of!(VuRegs, vi) + VI_VPU_STAT * VI_BYTES);
            let (from, to) = ((&raw const self.vu0).cast::<u8>(), offer.vu0.cast::<u8>());
            for part in [0..status, status + VI_BYTES..whole] {
                to.add(part.start).copy_from(from.add(part.start), part.len());
            }
            *offer.block_cycles = self.block_cycles;
            *offer.last_branch_to = self.last_branch_to;
        }
    }

    /// By name, what a program can tell apart.
    pub fn words(&self) -> impl Iterator<Item = (Name, u64)> + '_ {
        let r = &self.regs;
        let quads = r.gpr.iter().chain([&r.hi, &r.lo]).chain(&self.vu0.vf).enumerate();
        let quads = quads.flat_map(|(i, quad)| quad.iter().enumerate().map(move |(lane, w)| (Name("quad", i, lane), u64::from(*w))));
        let words = r.cp0.iter().chain(&self.fpu.fpr).chain(&self.fpu.control).enumerate().map(|(i, w)| (Name("word", i, 0), u64::from(*w)));
        let integers = self.vu0.vi.iter().enumerate().filter(|(i, _)| *i != VI_VPU_STAT).map(|(i, vi)| (Name("vi", i, 0), u64::from(vi[0])));
        let named = [("sa", r.shift_amount), ("pc", r.pc), ("acc", self.fpu.acc), ("block cycles", self.block_cycles), ("last branch", self.last_branch_to)];
        let named = named.into_iter().map(|(name, w)| (Name(name, 0, 0), u64::from(w)));
        quads.chain(words).chain(integers).chain(named).chain([(Name("cycle", 0, 0), r.cycle)])
    }
}

/// What a word is, its number among those, and its lane.
#[derive(Clone, Copy)]
pub(super) struct Name(&'static str, usize, usize);

impl std::fmt::Debug for Name {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result { write!(f, "{} {}.{}", self.0, self.1, self.2) }
}

type Line = [u8; LINE_BYTES];

/// What the interpreter left, for the code to leave too.
pub struct Expected {
    before: State,
    after: State,
    /// The memory written, and what is in it after.
    lines: Vec<(*mut Line, Line)>,
}

/// # Safety
/// As `Compiler::run`; `pages` is the core's map.
unsafe fn place(offer: &Offer, pages: *const usize, word: Word) -> (u32, *mut u8) {
    // SAFETY: the caller's.
    unsafe {
        let address = (*offer.regs).gpr[word.rs()][0].wrapping_add_signed(word.signed());
        (address, (*pages.add((address >> 12) as usize)).wrapping_add(address as usize) as *mut u8)
    }
}

/// Runs `plan` in the interpreter and undoes it. None for one with something that can't be: hardware, another unit, an
/// exception.
///
/// # Safety
/// As `Compiler::run`; the EE is at the start of `plan`.
pub unsafe fn expect(offer: &Offer, pages: *const usize, plan: &Plan) -> Option<Expected> {
    // SAFETY: the caller's, for all of it.
    unsafe {
        let before = State::of(offer);
        let mut old: Vec<(*mut Line, Line)> = Vec::new();
        let mut step = |step: &Step, runs: bool| {
            let word = step.word;
            let bytes: u32 = match step.op {
                Op::Load { bytes, .. } | Op::Store { bytes } => bytes,
                Op::LoadFloat | Op::StoreFloat => 4,
                Op::LoadVector | Op::StoreVector if (*offer.vu0).vi[VI_VPU_STAT][0] & VU0_RUNS == 0 => 16,
                Op::LoadQuad | Op::StoreQuad | Op::Access => 1,
                Op::LoadVector | Op::StoreVector | Op::Add { traps: true, .. } | Op::Sub { traps: true, .. } => return false,
                Op::FromVu(_) | Op::ToVu(_) if (*offer.vu0).vi[VI_VPU_STAT][0] & VU0_RUNS != 0 => return false,
                Op::Called { .. } | Op::Leaves if matches!(word.major(), 0x10 | 0x12) => return false,
                _ => 0,
            };
            if bytes != 0 {
                let (address, at) = place(offer, pages, word);
                if (at as isize) < 0 || address % bytes != 0 {
                    return false;
                }
                let line = (at as usize & !(LINE_BYTES - 1)) as *mut Line;
                old.push((line, *line));
            }
            if runs {
                (offer.step)();
            }
            true
        };
        (*offer.regs).next_event = NEVER;
        let mut whole = plan.steps.iter().all(|s| step(s, true));
        if let (true, Some(branch)) = (whole, &plan.branch) {
            whole = !branch.may_idle && !branch.taken_is_stepped && step(&branch.delay, false) && step(&branch.step, true);
        }
        let after = State::of(offer);
        let lines = old.iter().map(|(at, _)| (*at, **at)).collect();
        for (at, line) in old.iter().rev() {
            **at = *line;
        }
        before.put_back(offer);
        whole.then(|| {
            (*offer.regs).next_event = NEVER;
            Expected { before, after, lines }
        })
    }
}

impl Expected {
    /// For code that left before doing anything: the next event is where it was.
    ///
    /// # Safety
    /// As `expect`.
    pub unsafe fn forgo(&self, offer: &Offer) {
        // SAFETY: the caller's.
        unsafe { (*offer.regs).next_event = self.before.regs.next_event };
    }

    /// Stops the program where the code left something else.
    ///
    /// # Safety
    /// As `expect`, after the code ran and its pc was stored.
    pub unsafe fn check(&self, offer: &Offer, plan: &Plan) {
        // SAFETY: the caller's.
        let (now, lines) = unsafe { (State::of(offer), self.lines.iter().map(|(at, _)| **at).collect::<Vec<Line>>()) };
        let differs: Vec<String> = (self.after.words().zip(now.words()).zip(self.before.words()))
            .filter(|((then, now), _)| then.1 != now.1)
            .map(|((then, now), before)| format!("{:?}: {:x} from {:x}, not {:x}", now.0, now.1, before.1, then.1))
            .collect();
        let same_memory = lines.iter().zip(&self.lines).all(|(now, (_, then))| now == then);
        if !differs.is_empty() || !same_memory {
            eprintln!("EE block {:08x}: memory the same: {same_memory}; {differs:?}", plan.pc);
            for step in plan.steps.iter().chain(plan.branch.iter().flat_map(|branch| [&branch.step, &branch.delay])) {
                eprintln!("  {:08x} {:08x} {:?}", step.pc, step.word.0, step.op);
            }
            std::process::exit(1);
        }
        // SAFETY: the caller's.
        unsafe { self.forgo(offer) };
    }
}
