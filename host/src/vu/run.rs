//! Runs a vector unit's program: finds the code for where it is, writes it once it proves worth it, and goes from one
//! stretch to the next until the cycles run out, the program ends or a pair is the interpreter's.

use std::ffi::c_void;
use std::sync::Arc;
use std::sync::atomic::{AtomicPtr, AtomicU32, Ordering};

use super::abi::{self, HalfFacts, MICRO_BYTES, Offer};
use crate::jit::emit::{Start, Target};
use crate::jit::{Backend, Care, Code, Home, PlaceMap, Queue};
use super::pipes::{Carry, Pipes, capture, restore};
use super::plan::{After, Key, Next, Plan, Program};
use super::write::{Unit, WAYS, Way, block};

/// How often a stretch is interpreted before its code is written: most places a program is entered at once, as its
/// pipelines settle, are never seen again.
const COLD_VISITS: u32 = 3;
/// The most blocks one function holds.
const REGION_BLOCKS: usize = 12;
/// The programs kept for one place and state: games load several over each other, back and forth.
const PROGRAMS_KEPT: usize = 16;
/// Functions written before all are thrown away and written again as needed, so that a long session's don't pile up.
const REGIONS_MAX: usize = 6000;
/// Pairs stepped from a state compiled code can't take up: it is over in a pair or two.
const STEPS_FROM_ODD: u32 = 1;

/// The places a unit's programs were entered at lately, found without a search: a power of two.
const RECENT: usize = 256;

const PAIR_BYTES: u32 = 8;

static OFFER: AtomicPtr<Offer> = AtomicPtr::new(std::ptr::null_mut());
/// Bumped when a unit's micro memory is written.
static WRITES: [AtomicU32; 2] = [AtomicU32::new(0), AtomicU32::new(0)];

/// Each unit's: VU1 may have a thread of its own.
static COMPILERS: [Home<Compiler>; 2] = [Home::new(), Home::new()];

/// `super::offer`.
pub unsafe fn offer(data: *mut c_void) -> bool {
    // SAFETY: the caller's.
    let Some(offer) = (unsafe { Offer::at(data) }) else { return false };
    offer.run = Some(run);
    offer.forget = Some(forget);
    OFFER.store(offer, Ordering::Release);
    true
}

unsafe extern "C" fn forget(unit: i32) { written(unit as usize & 1) }

/// A unit's micro memory changed.
pub fn written(unit: usize) { WRITES[unit].fetch_add(1, Ordering::Release); }

unsafe extern "C" fn run(unit: i32, until: u64) -> u32 {
    let unit = unit as usize & 1;
    // SAFETY: the core calls from the thread that runs the unit and waits.
    let compiler = unsafe { COMPILERS[unit].get(|| Compiler::new(OFFER.load(Ordering::Acquire), unit)) };
    #[cfg(feature = "vu-check")]
    {
        // SAFETY: as in `Compiler::run`.
        let offer = unsafe { &*compiler.offer };
        let mut checked = |until| super::check::checked(offer, unit, || compiler.run(until));
        if let Some(programs) = super::fuzz::programs_asked(unit) {
            // SAFETY: the core called for its offer's `run`.
            unsafe { super::fuzz::fuzz(offer, unit, programs, checked) }
        }
        checked(until)
    }
    #[cfg(not(feature = "vu-check"))]
    compiler.run(until)
}

/// What is known of a place in a program.
struct Known {
    /// `WRITES` when the words were last seen to be these.
    writes: u32,
    /// The program's words it depends on, by address.
    words: Vec<(u32, Box<[u8]>)>,
    how: How,
}

#[derive(Clone, Copy)]
enum How {
    /// Seen so often, and its pairs.
    Cold { visits: u32, pairs: u32 },
    /// It starts with so many pairs for the interpreter.
    Interpreted(u32),
    /// By the region of `Compiler::regions` at this index.
    Written(usize),
}

/// A function, and what its ways out mean.
struct Region {
    code: Code,
    blocks: Box<[Left]>,
}

/// Where leaving a block leaves the program.
struct Left {
    entered: Key,
    out: Pipes,
    next: Next,
    after: After,
    /// By `Way`: the region gone on with the last time, while the micro memory is as it was then.
    links: [Option<Link>; WAYS],
}

#[derive(Clone, Copy)]
struct Link {
    /// `WRITES` then.
    writes: u32,
    /// Where it goes on, which a branch to a register and the cycles left change.
    pc: u32,
    cut: u16,
    region: usize,
}

impl From<&Plan> for Left {
    fn from(plan: &Plan) -> Left { Left { entered: plan.key, out: plan.out, next: plan.next, after: plan.after, links: [None; WAYS] } }
}

/// A key, `WRITES` then, and the region.
type Recent = Option<(Key, u32, usize)>;

/// Where among `RECENT` a key is.
fn recent_of(key: &Key) -> usize { (key.pc / PAIR_BYTES) as usize % RECENT ^ usize::from(key.cut) % RECENT }

type Places = PlaceMap<Key, Vec<Known>>;

/// One unit's.
struct Compiler {
    offer: *const Offer,
    number: usize,
    /// None when this computer has none: everything is interpreted.
    backend: Option<Backend>,
    /// The regions being written again, better, by their index. Not in a browser, which does that by itself.
    careful: Option<Queue<usize>>,
    places: Places,
    /// By `recent_of` a key: the region it was, while `WRITES` was this.
    recent: Box<[Recent]>,
    regions: Vec<Region>,
    carry: Carry,
}

/// Where a program stands between two stretches: how it got there, and the values by `Compiler::carry`.
struct Place {
    pipes: Pipes,
    cut: u16,
    /// The region, its block and the way it was left by.
    from: Option<(usize, usize, Way)>,
}

impl Compiler {
    fn new(offer: *const Offer, number: usize) -> Compiler {
        Compiler {
            offer,
            number,
            backend: Backend::new(Care::Quick),
            careful: (!cfg!(target_os = "emscripten")).then(Queue::new),
            places: Places::default(),
            recent: vec![None; RECENT].into(),
            regions: Vec::new(),
            carry: Carry::default(),
        }
    }

    /// `VuCompiler::run`.
    fn run(&mut self, until: u64) -> u32 {
        let number = self.number;
        // wasm can't round as asked: what it writes rounds toward zero, as nearly every game has the units do.
        // SAFETY: as below.
        let as_written = !cfg!(target_os = "emscripten") || unsafe { ((*self.offer).rounds_toward_zero)() } != 0;
        if self.backend.is_none() || !as_written {
            return !abi::RAN_TO_THE_END;
        }
        // SAFETY: the core made the offer before running anything and keeps it; it calls from the thread that runs the
        // unit and waits, so nothing else touches it.
        let (offer, unit, other) = unsafe {
            let offer = &*self.offer;
            (offer, offer.units.add(number), offer.units.add(1 - number))
        };
        // SAFETY: as above.
        let vu = unsafe { &mut *unit };
        let Some(pipes) = capture(vu, &mut self.carry) else { return STEPS_FROM_ODD };
        self.carry.pc = vu.vi[abi::VI_TPC][0];
        // SAFETY: the unit's micro memory, which only the core's other code writes.
        let micro = unsafe { std::slice::from_raw_parts(vu.micro, MICRO_BYTES[number] as usize) };
        let mut place = Place { pipes, cut: 0, from: None };
        let answer = loop {
            if self.carry.cycle >= until {
                break 0;
            }
            let index = match self.next_region(offer, micro, &place) {
                Ok(index) => index,
                Err(pairs) => break pairs,
            };
            let region = &self.regions[index];
            // SAFETY: the code was written for this unit in this state.
            let exit = unsafe { region.code.run([unit.cast(), (&raw mut self.carry).cast(), vu.mem, other.cast()], until) };
            let (at, way) = Way::of(exit);
            let left = &region.blocks[at];
            place.from = Some((index, at, way));
            if way == Way::Late {
                (place.pipes, self.carry.pc) = (left.entered.pipes, left.entered.pc);
                // More than a block's cycles can't be late.
                place.cut = until.saturating_sub(self.carry.cycle) as u16;
                continue;
            }
            (place.pipes, place.cut) = (left.out, 0);
            match left.next {
                Next::At(pc) => self.carry.pc = pc,
                Next::Either { taken, .. } if way == Way::Next => self.carry.pc = taken,
                Next::Either { fallen, .. } => self.carry.pc = fallen,
                Next::Register => {}
            }
            match left.after {
                After::Runs => {}
                After::Looks => {
                    vu.flags |= abi::FLAG_M;
                    break 0;
                }
                After::Ends => break abi::RAN_TO_THE_END,
                After::Steps(pairs) => break pairs,
            }
        };
        if place.from.is_some() {
            restore(vu, &place.pipes, &self.carry);
            if number == 1 && vu.kicking != 0 {
                // SAFETY: the core's own function, on the thread it calls from.
                unsafe { (offer.move_transfer)() };
            }
        }
        answer
    }

    /// The region that goes on from `place`, or how many pairs to interpret.
    fn next_region(&mut self, offer: &Offer, micro: &[u8], place: &Place) -> Result<usize, u32> {
        let writes = WRITES[self.number].load(Ordering::Acquire);
        let pc = self.carry.pc & (MICRO_BYTES[self.number] - 1);
        if let Some((region, block, way)) = place.from
            && let Some(link) = &self.regions[region].blocks[block].links[way as usize]
            && (link.writes, link.pc, link.cut) == (writes, pc, place.cut)
        {
            return Ok(link.region);
        }
        let key = Key { pc, pipes: place.pipes, cut: place.cut };
        let region = self.look_up(offer, micro, &key, writes)?;
        if let Some((from, block, way)) = place.from {
            self.regions[from].blocks[block].links[way as usize] = Some(Link { writes, pc, cut: place.cut, region });
        }
        Ok(region)
    }

    fn look_up(&mut self, offer: &Offer, micro: &[u8], key: &Key, writes: u32) -> Result<usize, u32> {
        let number = self.number;
        let recent = &mut self.recent[recent_of(key)];
        if let Some((seen, at, region)) = recent
            && *at == writes
            && *seen == *key
        {
            return Ok(*region);
        }
        while let Some((code, region)) = self.careful.as_mut().and_then(Queue::take) {
            if let Some(code) = code {
                self.regions[region].code = code;
            }
        }
        let program = Program { unit: number, micro, describe: &|upper, code| describe(offer, number, upper, code) };
        let programs = self.places.entry(*key).or_default();
        let same = |known: &Known| known.writes == writes || known.words.iter().all(|(at, words)| micro[*at as usize..][..words.len()] == **words);
        // One seen but not written only knows its own words: programs alike there and not further on all match it.
        let written = |known: &Known| matches!(known.how, How::Written(_)) && same(known);
        match programs.iter().position(written).or_else(|| programs.iter().position(same)) {
            // The last used first: it is most likely the next too.
            Some(index) => programs[..=index].rotate_right(1),
            None => {
                programs.truncate(PROGRAMS_KEPT - 1);
                programs.insert(0, first_seen(&program, key, writes));
            }
        }
        let known = &mut programs[0];
        known.writes = writes;
        match &mut known.how {
            How::Written(region) => {
                *recent = Some((*key, writes, *region));
                return Ok(*region);
            }
            How::Interpreted(pairs) => return Err(*pairs),
            How::Cold { visits, pairs } if *visits < COLD_VISITS => {
                *visits += 1;
                return Err(*pairs);
            }
            How::Cold { .. } => {}
        }
        if self.regions.len() >= REGIONS_MAX {
            *self = Compiler { carry: self.carry, ..Compiler::new(self.offer, number) };
            return Err(STEPS_FROM_ODD);
        }
        let written = self.write(offer, &program, key, writes);
        let how = written.how;
        if let Some(known) = self.places.get_mut(key).and_then(|programs| programs.first_mut()) {
            *known = written;
        }
        match how {
            How::Written(region) => Ok(region),
            How::Interpreted(pairs) | How::Cold { pairs, .. } => Err(pairs),
        }
    }

    /// Writes the code of the stretch at `key` and of those it leads to.
    fn write(&mut self, offer: &Offer, program: &Program, key: &Key, writes: u32) -> Known {
        let plans: Arc<[Plan]> = region(program, key).into();
        let unit = Unit { number: program.unit, move_transfer: offer.move_transfer, wait_for_vu1: offer.wait_for_vu1 };
        let at = |key: &Key| plans.iter().position(|plan| plan.key == *key);
        let target = |index: usize, way: Way| {
            let within = following(program, &plans[index], way).and_then(|key| at(&key));
            within.map_or(Target::Exit(way.exit(index)), Target::Block)
        };
        let targets: Vec<[Target; WAYS]> = (0..plans.len()).map(|index| Way::ALL.map(|way| target(index, way))).collect();
        let written = plans.clone();
        let write = move |backend: &mut Backend| {
            backend.write(written.len(), Start::First, |e| {
                for (index, (plan, targets)) in written.iter().zip(&targets).enumerate() {
                    block(e, &unit, plan, index, |way| targets[way as usize]);
                }
            })
        };
        let code = self.backend.as_mut().and_then(&write);
        let words = plans.iter().map(|plan| words(program.micro, plan)).collect();
        let how = match code {
            Some(code) => {
                self.regions.push(Region { code, blocks: plans.iter().map(Left::from).collect() });
                if let Some(careful) = &mut self.careful {
                    careful.ask(self.regions.len() - 1, Box::new(write));
                }
                How::Written(self.regions.len() - 1)
            }
            None => How::Interpreted(plans[0].steps.len() as u32),
        };
        Known { writes, words, how }
    }
}

fn describe(offer: &Offer, number: usize, upper: bool, code: u32) -> HalfFacts {
    let mut facts = HalfFacts::default();
    // SAFETY: the core's own function, on the thread it calls from; it only fills `facts`.
    unsafe { (offer.describe)(number as i32, upper.into(), code, &mut facts) };
    facts
}

fn first_seen(program: &Program, key: &Key, writes: u32) -> Known {
    let plan = program.plan(*key);
    let how = match plan.after {
        After::Steps(pairs) if plan.steps.is_empty() => How::Interpreted(pairs),
        _ => How::Cold { visits: 0, pairs: plan.steps.len() as u32 },
    };
    Known { writes, words: vec![words(program.micro, &plan)], how }
}

/// The words a plan was made from: its pairs and, when it stopped at one or before two that go together, those.
fn words(micro: &[u8], plan: &Plan) -> (u32, Box<[u8]>) {
    let start = plan.key.pc as usize;
    let end = (start + (plan.steps.len() + 2) * PAIR_BYTES as usize).min(micro.len());
    (plan.key.pc, micro[start..end].into())
}

/// The key of the stretch that follows `plan` by `way`, when the program just goes on there.
pub fn following(program: &Program, plan: &Plan, way: Way) -> Option<Key> {
    let pc = match (plan.next, way) {
        (Next::At(pc), Way::Next) => pc,
        (Next::Either { taken, .. }, Way::Next) => taken,
        (Next::Either { fallen, .. }, Way::Fallen) => fallen,
        _ => return None,
    };
    (plan.after == After::Runs && plan.key.cut == 0).then(|| Key { pc: pc & (program.micro.len() as u32 - 1), pipes: plan.out, cut: 0 })
}

/// The plans written together: the one at `key`, first, and the nearest it leads to.
pub fn region(program: &Program, key: &Key) -> Vec<Plan> {
    let mut plans = vec![program.plan(*key)];
    let mut next = 0;
    while next < plans.len() {
        for way in [Way::Next, Way::Fallen] {
            let Some(key) = following(program, &plans[next], way) else { continue };
            if plans.len() < REGION_BLOCKS && plans.iter().all(|plan| plan.key != key) {
                let plan = program.plan(key);
                if !plan.steps.is_empty() {
                    plans.push(plan);
                }
            }
        }
        next += 1;
    }
    plans
}
