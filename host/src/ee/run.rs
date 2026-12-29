//! Runs the EE: finds the code for where it is, writes it once it proves worth it, and goes from one function to the
//! next until events are due or an instruction is the interpreter's.

use std::ffi::c_void;
use std::sync::Arc;
use std::sync::atomic::{AtomicPtr, Ordering};

use super::abi::{self, CP0_CONFIG, Offer};
use super::plan::{Facts, INSTRUCTION_BYTES, Plan, Program};
use super::write::{Core, SLOTS_COUNT, Way, block, empty_slot, slot_of};
use crate::jit::emit::Start;
use crate::jit::{Code, Home, PlaceMap, Queue, Slot};

/// How often a place is interpreted before its code is written: most of a program runs a few times, as it loads.
const COLD_VISITS: u32 = 200;
/// How often a place that one leads to was, to be written with it.
const WARM_VISITS: u32 = 20;
/// The programs kept for one address: games load several over each other, back and forth.
const PROGRAMS_KEPT: usize = 8;
/// In `Compiler::visits`: its code is being written.
const ASKED: u32 = u32::MAX;
/// Functions written before all are thrown away and written again as needed, so that a long session's don't pile up.
const REGIONS_MAX: usize = 60_000;
/// In Config: dual issue, without which every instruction takes twice as long.
const CONFIG_DUAL_ISSUE: u32 = 1 << 18;

static OFFER: AtomicPtr<Offer> = AtomicPtr::new(std::ptr::null_mut());

static COMPILER: Home<Compiler> = Home::new();

/// `super::offer`.
pub unsafe fn offer(data: *mut c_void) -> bool {
    // SAFETY: the caller's.
    let Some(offer) = (unsafe { Offer::at(data) }) else { return false };
    offer.run = Some(run);
    OFFER.store(offer, Ordering::Release);
    true
}

unsafe extern "C" fn run() -> u32 {
    #[cfg(feature = "vu-check")]
    if let Some(rounds) = super::fuzz::rounds_asked() {
        // SAFETY: the core called for its offer's `run`.
        unsafe {
            let offer = &*OFFER.load(Ordering::Acquire);
            super::fuzz::fuzz(offer, &core(offer, true), rounds)
        }
    }
    // SAFETY: the core made the offer before running anything and keeps it; it calls from the thread that runs the EE
    // and waits.
    unsafe { COMPILER.get(|| Compiler::new(OFFER.load(Ordering::Acquire))).run() }
}

/// `log2` of the bytes one entry of the map of pages is for.
const PAGE_SHIFT: u32 = 12;

/// Code, and the words it stands for.
struct Version {
    from: u32,
    words: Box<[u32]>,
    slot: Slot,
    /// What `run` answers when the slot has no code.
    answer: u32,
}

/// Where a block leads.
struct Left {
    pc: u32,
    target: u32,
    next: u32,
}

impl From<&Plan> for Left {
    fn from(plan: &Plan) -> Left {
        Left { pc: plan.pc, target: plan.branch.as_ref().and_then(|branch| branch.target).unwrap_or_default(), next: plan.next }
    }
}

/// What the written code takes for granted of the EE as a whole.
#[derive(Clone, Copy, PartialEq)]
struct Clock {
    dual_issue: bool,
    plain: bool,
}

struct Compiler {
    offer: *const Offer,
    /// The functions with the plans of their blocks.
    queue: Queue<Arc<[Plan]>>,
    clock: Clock,
    slots: Box<[Slot]>,
    versions: PlaceMap<u32, Vec<Version>>,
    visits: PlaceMap<u32, u32>,
    /// By the number of a block's exits.
    left: Vec<Left>,
    regions: usize,
}

/// The word at an address of the EE's, when there is memory there.
///
/// # Safety
/// `pages` is the core's map, as it is now.
unsafe fn word_at(pages: *const usize, address: u32) -> Option<u32> {
    // SAFETY: it has an entry for every page there is.
    let place = unsafe { *pages.add((address >> PAGE_SHIFT) as usize) }.wrapping_add(address as usize);
    // SAFETY: what isn't negative is a place in the EE's memory.
    ((place as isize) >= 0).then(|| unsafe { (place as *const u32).read_unaligned() })
}

impl Compiler {
    /// # Safety
    /// `offer` is the core's.
    unsafe fn new(offer: *const Offer) -> Compiler {
        // SAFETY: the caller's.
        let clock = unsafe { clock(&*offer) };
        Compiler {
            offer,
            queue: Queue::new(),
            clock,
            slots: (0..SLOTS_COUNT as usize).map(empty_slot).collect(),
            versions: PlaceMap::default(),
            visits: PlaceMap::default(),
            left: Vec::new(),
            regions: 0,
        }
    }

    /// `EeCompiler::run`.
    ///
    /// # Safety
    /// On the thread that runs the EE, called by the core, which waits.
    unsafe fn run(&mut self) -> u32 {
        // SAFETY: the core's, alive as long as it is; nothing else touches what it points to meanwhile.
        let (offer, regs, pages) = unsafe { (&*self.offer, (*self.offer).regs, *(*self.offer).pages) };
        // SAFETY: as above.
        if self.clock != unsafe { clock(offer) } || self.regions >= REGIONS_MAX {
            // SAFETY: as above.
            *self = unsafe { Compiler::new(self.offer) };
        }
        loop {
            // SAFETY: as above.
            let pc = unsafe { (*regs).pc };
            let mut slot = self.slots[slot_of(pc)];
            if slot.key != pc {
                slot = match self.look_up(offer, pages, pc) {
                    Ok(found) => found,
                    Err(answer) => return answer,
                };
            }
            let Some(code) = slot.code else { return abi::STEP };
            #[cfg(feature = "vu-check")]
            let (plan, expected) = {
                let plan = self.plan(offer, pages, pc);
                // SAFETY: as above.
                let expected = unsafe { super::check::expect(offer, pages, &plan) };
                (plan, expected)
            };
            // SAFETY: the code was written for these, and checks that it is still what the memory has.
            let exit = unsafe { code.run([regs.cast(), pages.cast_mut().cast(), self.slots.as_mut_ptr().cast(), offer.fpu.cast()], slot.number.into()) };
            let (block, way) = Way::of(exit);
            let left = &self.left[block];
            let (pc, answer) = match way {
                Way::Changed => {
                    let at = slot_of(left.pc);
                    self.slots[at] = empty_slot(at);
                    (Some(left.pc), None)
                }
                Way::Taken => (Some(left.target), None),
                Way::TakenDue => (Some(left.target), Some(abi::TEST_EVENTS)),
                Way::Next => (Some(left.next), None),
                Way::NextDue => (Some(left.next), Some(abi::TEST_EVENTS)),
                Way::Stored => (None, None),
                Way::StoredDue => (None, Some(abi::TEST_EVENTS)),
                Way::Refused => (None, Some(abi::STEP)),
            };
            if let Some(pc) = pc {
                // SAFETY: as above.
                unsafe { (*regs).pc = pc };
            }
            #[cfg(feature = "vu-check")]
            if let Some(expected) = expected {
                // SAFETY: as above.
                unsafe { if way == Way::Changed { expected.forgo(offer) } else { expected.check(offer, &plan) } };
                // SAFETY: as above.
                if unsafe { (*regs).cycle >= (*regs).next_event } {
                    return abi::TEST_EVENTS;
                }
            }
            if let Some(answer) = answer {
                return answer;
            }
        }
    }

    #[cfg(feature = "vu-check")]
    fn plan(&self, offer: &Offer, pages: *const usize, pc: u32) -> Plan {
        // SAFETY: the core's map, as it is now, and its functions, which only look.
        unsafe {
            let program = Program { word: &|at| word_at(pages, at), describe: &|_| Facts { cost: 0, interpret: None }, is_idle: &|code| (offer.is_idle)(code) != 0 };
            program.plan(pc)
        }
    }

    /// The code for what is at `pc` now, put in its slot, or what to answer in its stead.
    fn look_up(&mut self, offer: &Offer, pages: *const usize, pc: u32) -> Result<Slot, u32> {
        while let Some((code, plans)) = self.queue.take() {
            self.place(code, &plans);
        }
        // SAFETY: the core's map, as it is now.
        let word = |address| unsafe { word_at(pages, address) };
        let stands = |version: &Version| (version.from..).step_by(INSTRUCTION_BYTES as usize).zip(&version.words).all(|(at, then)| word(at) == Some(*then));
        let known = self.versions.get_mut(&pc).and_then(|versions| {
            let index = versions.iter().position(stands)?;
            // The last used first: it is most likely the next too.
            versions[..=index].rotate_right(1);
            Some(&versions[0])
        });
        if let Some(Version { slot, answer, .. }) = known {
            if slot.code.is_none() {
                return Err(*answer);
            }
            self.slots[slot_of(pc)] = *slot;
            return Ok(*slot);
        }
        let visits = self.visits.entry(pc).or_default();
        if *visits < COLD_VISITS {
            *visits += 1;
        } else if *visits != ASKED && pc % INSTRUCTION_BYTES == 0 {
            self.ask(offer, &word, pc);
        }
        Err(abi::TO_NEXT_BRANCH)
    }

    /// Has the code at `pc` written, and what it leads to.
    fn ask(&mut self, offer: &Offer, word: &dyn Fn(u32) -> Option<u32>, pc: u32) {
        let Clock { dual_issue, plain } = self.clock;
        let describe = |code| {
            let mut interpret = None;
            // SAFETY: the core's own function, on the thread it calls from; it only fills `interpret`.
            let cycles = unsafe { (offer.describe)(code, &mut interpret) };
            Facts { cost: cycles * if dual_issue { 1 } else { 2 }, interpret }
        };
        // SAFETY: as above; it only looks.
        let program = Program { word, describe: &describe, is_idle: &|code| unsafe { (offer.is_idle)(code) } != 0 };
        let worth = |pc: u32| self.visits.get(&pc).is_some_and(|visits| (WARM_VISITS..ASKED).contains(visits)) && !self.versions.contains_key(&pc);
        let plans: Arc<[Plan]> = program.region(pc, &worth).into();
        self.visits.extend(plans.iter().map(|plan| (plan.pc, ASKED)));
        let first = self.left.len();
        self.left.extend(plans.iter().map(Left::from));
        let core = core(offer, plain);
        self.queue.ask(plans.clone(), Box::new(move |backend| {
            // Checked one round at a time.
            let within = |pc: u32| plans.iter().position(|plan| plan.pc == pc && !cfg!(feature = "vu-check"));
            backend.write(plans.len(), Start::Number, |e| plans.iter().enumerate().for_each(|(index, plan)| block(e, &core, plan, index, first + index, within)))
        }));
    }

    /// Puts what was written, None when it couldn't be, where `look_up` finds it.
    fn place(&mut self, code: Option<Code>, plans: &[Plan]) {
        self.regions += 1;
        // For when another program is there.
        self.visits.extend(plans.iter().map(|plan| (plan.pc, COLD_VISITS)));
        for (index, plan) in plans.iter().enumerate() {
            let versions = self.versions.entry(plan.pc).or_default();
            if versions.iter().any(|version| (version.from, &*version.words) == (plan.from, &plan.words)) {
                continue;
            }
            let (code, answer) = if plan.is_empty() { (None, abi::STEP) } else { (code, abi::TO_NEXT_BRANCH) };
            versions.truncate(PROGRAMS_KEPT - 1);
            versions.insert(0, Version { from: plan.from, words: plan.words.clone().into(), slot: Slot { key: plan.pc, number: index as u32, code }, answer });
        }
    }
}

fn core(offer: &Offer, plain: bool) -> Core {
    Core {
        regs: offer.regs as usize,
        vu0: offer.vu0 as usize,
        block_cycles: offer.block_cycles as usize,
        last_branch_to: offer.last_branch_to as usize,
        refused: &raw const offer.refused as usize,
        access: offer.access,
        idle_round: offer.idle_round,
        update_cycles: (!plain).then_some(offer.update_cycles),
    }
}

/// # Safety
/// The core is alive, and nothing else touches the EE.
unsafe fn clock(offer: &Offer) -> Clock {
    // SAFETY: the caller's.
    unsafe { Clock { dual_issue: (*offer.regs).cp0[CP0_CONFIG] & CONFIG_DUAL_ISSUE != 0, plain: *offer.cycle_rate == 0 } }
}
