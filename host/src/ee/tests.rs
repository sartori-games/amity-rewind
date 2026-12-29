//! The computer's code against the same blocks carried out one operation at a time, on whatever processor the tests run
//! on, and functions that go on with each other against one that holds them all.

use std::sync::atomic::{AtomicPtr, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

use super::abi::{EeRegs, FpuRegs};
use super::decode::{Op, Word, decode};
use super::plan::{CYCLE, Facts, INSTRUCTION_BYTES, Plan, Program};
use super::write::{Core, SLOTS_COUNT, block, empty_slot, slot_of};
use crate::jit::direct::Direct;
use crate::jit::emit::{POINTERS, Start, Target};
use crate::jit::random::Random;
use crate::jit::{Backend, Care, Code, Slot};
use crate::vu::VuRegs;

const PROGRAMS: u64 = 1500;
const RUNS: u64 = 4;
/// A program's length, in instructions; short, so that its branches meet themselves.
const LENGTH: u32 = 64;
const EVENT_CYCLES_MAX: u32 = 200;
const PAGE_BYTES: usize = 4096;
/// Where the program is and where its data: the only memory there is.
const CODE_AT: u32 = 0x0010_0000;
const DATA_AT: u32 = 0x0020_0000;
const PAGES: usize = 1 << 20;
/// An entry of the map of pages without memory.
const NO_MEMORY: usize = 1 << (usize::BITS - 1);

/// What a program touches, all in one piece, as the core's variables are.
#[repr(C, align(16))]
struct Console {
    data: [u32; PAGE_BYTES / 4],
    /// Its own: stores reach it too.
    code: [u32; PAGE_BYTES / 4],
    regs: EeRegs,
    fpu: FpuRegs,
    vu0: VuRegs,
    block_cycles: u32,
    last_branch_to: u32,
    refused: u32,
    /// What the core's functions were called with, in order.
    calls: u32,
}

/// The console the core's functions are for.
static RUNNING: AtomicPtr<Console> = AtomicPtr::new(std::ptr::null_mut());
/// Held by the test that uses it.
static TURN: Mutex<()> = Mutex::new(());

fn turn() -> MutexGuard<'static, ()> { TURN.lock().unwrap_or_else(PoisonError::into_inner) }

fn running() -> &'static mut Console {
    // SAFETY: set by the only test running, whose code waits while the core's function is in it.
    unsafe { &mut *RUNNING.load(Ordering::Relaxed) }
}

fn note(console: &mut Console, call: u32) {
    for seen in [call, console.regs.code, console.regs.pc, console.block_cycles] {
        console.calls = (console.calls.rotate_left(5) ^ seen).wrapping_mul(0x9e37_79b1);
    }
}

/// Writes where an instruction may, and refuses one in eight.
unsafe extern "C" fn access() {
    let console = running();
    note(console, 1);
    console.refused = u32::from(console.calls >> 29 == 0);
    let to = Word(console.regs.code).rt();
    let loads = matches!(decode(console.regs.code), Op::Load { .. } | Op::LoadQuad | Op::Access);
    if console.refused == 0 && loads && to != 0 {
        console.regs.gpr[to] = [console.calls; 4];
    }
}

unsafe extern "C" fn interpret() {
    let console = running();
    note(console, 2);
    let to = Word(console.regs.code).rd();
    if to != 0 {
        console.regs.gpr[to] = [console.calls; 4];
    }
}

unsafe extern "C" fn idle_round() { note(running(), 3) }

unsafe extern "C" fn update_cycles() {
    let console = running();
    note(console, 4);
    console.regs.cycle += u64::from(console.block_cycles / CYCLE).max(1);
    console.block_cycles %= CYCLE;
}

impl Console {
    fn new() -> Box<Console> {
        // SAFETY: all of its fields are numbers, or pointers nothing follows here.
        Box::new(unsafe { std::mem::zeroed() })
    }

    /// Ready to run `case`, the same from the same seed.
    fn fill(&mut self, case: &Case, seed: u64) {
        let mut random = Random(seed);
        // SAFETY: as `new`'s.
        *self = unsafe { std::mem::zeroed() };
        self.code = *case.code;
        self.data = std::array::from_fn(|_| random.word());
        for reg in &mut self.regs.gpr[1..] {
            *reg = std::array::from_fn(|_| random.word());
            if random.one_in(2) {
                *reg = [DATA_AT + 0x800 + random.below(16) * 8, 0, 0, 0];
            } else if random.one_in(3) {
                *reg = [CODE_AT + random.below(LENGTH) * INSTRUCTION_BYTES, 0, 0, 0];
            }
        }
        (self.regs.hi, self.regs.lo) = (std::array::from_fn(|_| random.word()), std::array::from_fn(|_| random.word()));
        self.regs.cycle = 1000;
        self.regs.next_event = 1000 + u64::from(random.below(EVENT_CYCLES_MAX));
        self.fpu.fpr = std::array::from_fn(|_| random.word());
        self.fpu.control[31] = random.word();
        self.vu0.vf = std::array::from_fn(|_| std::array::from_fn(|_| random.word()));
        self.vu0.vi[29][0] = u32::from(random.one_in(4));
        self.block_cycles = random.below(100);
        self.last_branch_to = CODE_AT + random.below(LENGTH) * INSTRUCTION_BYTES;
    }

    fn words(&self) -> &[u32] {
        // SAFETY: made of zeroed memory, in which only whole fields were written.
        unsafe { std::slice::from_raw_parts((&raw const *self).cast(), size_of::<Console>() / 4) }
    }

    fn core(&self, plain: bool) -> Core {
        Core {
            regs: &raw const self.regs as usize,
            vu0: &raw const self.vu0 as usize,
            block_cycles: &raw const self.block_cycles as usize,
            last_branch_to: &raw const self.last_branch_to as usize,
            refused: &raw const self.refused as usize,
            access,
            idle_round,
            update_cycles: (!plain).then_some(update_cycles),
        }
    }
}

/// An instruction the compiler tells from the others, with few registers, so that they depend on each other.
fn instruction(random: &mut Random) -> u32 {
    let reg = |r: &mut Random| r.below(7);
    let fields = reg(random) << 21 | reg(random) << 16 | reg(random) << 11 | random.below(32) << 6;
    let near = random.below(24).wrapping_sub(12) & 0xffff;
    match random.below(16) {
        0..=3 => fields | random.below(64),
        4 | 5 => (8 + random.below(8)) << 26 | fields & !0xffff | random.word() & 0xffff,
        // Loads and stores, most of them where there is memory.
        6..=9 => {
            const MAJORS: [u32; 22] = [0x1a, 0x1e, 0x1f, 0x20, 0x21, 0x22, 0x23, 0x24, 0x25, 0x26, 0x27, 0x28, 0x29, 0x2a, 0x2b, 0x2e, 0x31, 0x36, 0x37, 0x39, 0x3e, 0x3f];
            let offset = random.below(64).wrapping_sub(32) * if random.one_in(6) { 1 } else { 8 } & 0xffff;
            MAJORS[random.below(MAJORS.len() as u32) as usize] << 26 | fields & !0xffff | offset
        }
        10 => 0x1c << 26 | fields | random.below(64),
        11 => 0x11 << 26 | [0x00, 0x04, 0x10, 0x10, 0x10][random.below(5) as usize] << 21 | fields & 0x001f_ffc0 | random.below(8),
        12 => 0x11 << 26 | 0x08 << 21 | random.below(4) << 16 | near,
        13 => 0x01 << 26 | fields & 0x03e0_0000 | [0, 1, 2, 3, 0x10, 0x11, 0x12, 0x13][random.below(8) as usize] << 16 | near,
        14 => [0x04, 0x05, 0x06, 0x07, 0x14, 0x15, 0x16, 0x17][random.below(8) as usize] << 26 | fields & 0x03ff_0000 | near,
        _ if random.one_in(2) => (2 + random.below(2)) << 26 | CODE_AT / INSTRUCTION_BYTES + random.below(LENGTH),
        _ => fields | 8 + random.below(2),
    }
}

/// A program at `CODE_AT` and its blocks.
struct Case {
    code: Box<[u32; PAGE_BYTES / 4]>,
    plans: Vec<Plan>,
    plain: bool,
}

impl Case {
    fn new(seed: u64) -> Case {
        let mut random = Random(seed);
        let mut code = Box::new([0; PAGE_BYTES / 4]);
        code[..LENGTH as usize].fill_with(|| instruction(&mut random));
        let program = Program {
            word: &|at| code.get((at.checked_sub(CODE_AT)? / INSTRUCTION_BYTES) as usize).copied(),
            describe: &|word| Facts { cost: 7 + word % 5, interpret: Some(interpret) },
            is_idle: &|word| word % 2 == 0,
        };
        let plans = program.region(CODE_AT, &|_| true);
        Case { code, plans, plain: !random.one_in(3) }
    }

    fn within(&self, pc: u32) -> Option<usize> { self.plans.iter().position(|plan| plan.pc == pc) }

    /// All of its blocks as one function.
    fn write(&self, backend: &mut Backend, console: &Console) -> Code {
        let core = console.core(self.plain);
        let code = backend.write(self.plans.len(), Start::Number, |e| {
            for (index, plan) in self.plans.iter().enumerate() {
                block(e, &core, plan, index, index, |pc| self.within(pc));
            }
        });
        code.expect("a processor it writes for takes every program")
    }
}

/// Has the map of pages show this console's memory.
fn show(map: &mut [usize], console: &Console) {
    map[CODE_AT as usize / PAGE_BYTES] = (console.code.as_ptr() as usize).wrapping_sub(CODE_AT as usize);
    map[DATA_AT as usize / PAGE_BYTES] = (console.data.as_ptr() as usize).wrapping_sub(DATA_AT as usize);
}

fn empty_slots() -> Vec<Slot> { (0..SLOTS_COUNT as usize).map(empty_slot).collect() }

fn pointers(console: &mut Console, map: &mut [usize], slots: &mut [Slot]) -> [*mut u8; POINTERS] {
    RUNNING.store(console, Ordering::Relaxed);
    [(&raw mut console.regs).cast(), map.as_mut_ptr().cast(), slots.as_mut_ptr().cast(), (&raw mut console.fpu).cast()]
}

#[test]
fn the_computers_code_computes_what_its_operations_say() {
    let Some(mut backend) = Backend::new(Care::Careful) else { return };
    let _turn = turn();
    let (mut map, mut slots) = (vec![NO_MEMORY; PAGES], empty_slots());
    let (mut written, mut direct) = (Console::new(), Console::new());
    for seed in 0..PROGRAMS {
        let case = Case::new(seed);
        let code = case.write(&mut backend, &written);
        for run in 0..RUNS {
            written.fill(&case, seed << 8 | run);
            show(&mut map, &written);
            // SAFETY: the code takes these, and stays within them.
            let exit = unsafe { code.run(pointers(&mut written, &mut map, &mut slots), 0) };

            direct.fill(&case, seed << 8 | run);
            show(&mut map, &direct);
            let core = direct.core(case.plain);
            let mut e = Direct::new(pointers(&mut direct, &mut map, &mut slots), 0);
            let mut at = 0;
            let expected = loop {
                block(&mut e, &core, &case.plans[at], at, at, |pc| case.within(pc));
                match e.left {
                    Some(Target::Block(next)) => at = next,
                    Some(Target::Exit(exit)) => break exit,
                    None => unreachable!("a block ends somewhere"),
                }
            };
            assert_eq!(exit, expected, "program {seed}, run {run}");
            let differs = written.words().iter().zip(direct.words()).position(|(a, b)| a != b);
            assert_eq!(differs, None, "program {seed}, run {run}: the first word that differs");
        }
    }
}

#[test]
fn functions_that_go_on_with_each_other_compute_what_one_does() {
    let Some(mut backend) = Backend::new(Care::Careful) else { return };
    let _turn = turn();
    let mut map = vec![NO_MEMORY; PAGES];
    let (mut together, mut apart) = (Console::new(), Console::new());
    let (mut slots_together, mut slots_apart) = (empty_slots(), empty_slots());
    for seed in 0..PROGRAMS / 4 {
        let case = Case::new(seed);
        let one = case.write(&mut backend, &together);
        let core = apart.core(case.plain);
        for (index, plan) in case.plans.iter().enumerate() {
            let code = backend.write(1, Start::Number, |e| block(e, &core, plan, 0, index, |_| None));
            slots_apart[slot_of(plan.pc)] = Slot { key: plan.pc, number: 0, code };
            slots_together[slot_of(plan.pc)] = Slot { key: plan.pc, number: index as u32, code: Some(one) };
        }
        let first = slots_apart[slot_of(CODE_AT)].code.expect("a processor it writes for takes every program");
        for run in 0..RUNS {
            apart.fill(&case, seed << 8 | run);
            show(&mut map, &apart);
            // SAFETY: the code takes these, and stays within them.
            let exit = unsafe { first.run(pointers(&mut apart, &mut map, &mut slots_apart), 0) };
            together.fill(&case, seed << 8 | run);
            show(&mut map, &together);
            // SAFETY: as above.
            let expected = unsafe { one.run(pointers(&mut together, &mut map, &mut slots_together), 0) };
            assert_eq!(exit, expected, "program {seed}, run {run}");
            assert!(together.words() == apart.words(), "program {seed}, run {run}");
        }
        for plan in &case.plans {
            let at = slot_of(plan.pc);
            slots_apart[at] = empty_slot(at);
            slots_together[at] = empty_slot(at);
        }
    }
}
