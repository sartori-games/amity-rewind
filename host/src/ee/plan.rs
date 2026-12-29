//! What a block of the EE's code is, settled before any of it is written: its instructions up to a branch or one of the
//! interpreter's, what each costs, and where the block may lead.

use std::collections::VecDeque;

use super::decode::{Condition, Op, Word, decode};

pub const INSTRUCTION_BYTES: u32 = 4;
const PAGE_BYTES: u32 = 4096;
/// The longest block, in instructions, so that one function isn't too much to write at once.
const BLOCK_MAX: usize = 48;
/// The most blocks one function holds.
const REGION_BLOCKS: usize = if cfg!(feature = "vu-check") { 1 } else { 24 };
/// The longest loop checked for one that only waits, in bytes: `IDLE_LOOP_MAX_BYTES`.
const IDLE_LOOP_BYTES_MAX: u32 = 64;
/// A cycle, as instructions count them.
pub const CYCLE: u32 = 8;

/// What the core says of an instruction.
#[derive(Clone, Copy)]
pub struct Facts {
    /// `CYCLE`ths.
    pub cost: u32,
    pub interpret: Option<unsafe extern "C" fn()>,
}

/// Where the code is read from, and what the core knows of it.
pub struct Program<'a> {
    /// None where the EE sees no memory.
    pub word: &'a dyn Fn(u32) -> Option<u32>,
    pub describe: &'a dyn Fn(u32) -> Facts,
    pub is_idle: &'a dyn Fn(u32) -> bool,
}

#[derive(Clone, Copy)]
pub struct Step {
    pub pc: u32,
    pub word: Word,
    pub op: Op,
    pub facts: Facts,
}

/// How a block ends.
pub enum End {
    /// It goes on at the next instruction, in another block.
    RunsOn,
    /// The next instruction is the interpreter's.
    Stepped,
    /// With `Plan::branch`.
    Branches,
    /// With its last step, an `Op::Leaves`.
    Leaves,
}

/// A branch or jump, and the instruction after it, which runs before it is taken.
pub struct Branch {
    pub step: Step,
    pub delay: Step,
    /// The delay is the interpreter's, and so is the whole branch when it is taken: only a likely one, which doesn't run
    /// it otherwise. A division's check for zero is one.
    pub taken_is_stepped: bool,
    /// None for one to a register.
    pub target: Option<u32>,
    /// Taken twice in a row it closes a loop that may only be waiting for an event.
    pub may_idle: bool,
}

pub struct Plan {
    pub pc: u32,
    pub steps: Vec<Step>,
    pub end: End,
    pub branch: Option<Branch>,
    /// The first instruction not in it: where it goes when it doesn't branch.
    pub next: u32,
    /// What it was made from: the address of the first word, and the words.
    pub from: u32,
    pub words: Vec<u32>,
}

impl Program<'_> {
    fn step(&self, pc: u32) -> Option<Step> {
        let word = (self.word)(pc)?;
        Some(Step { pc, word: Word(word), op: decode(word), facts: (self.describe)(word) })
    }

    /// The block at `pc`, within its page: another may be elsewhere tomorrow.
    pub fn plan(&self, pc: u32) -> Plan {
        let page_end = (pc | (PAGE_BYTES - 1)).wrapping_add(1);
        let mut plan = Plan { pc, steps: Vec::new(), end: End::RunsOn, branch: None, next: pc, from: pc, words: Vec::new() };
        while plan.steps.len() < BLOCK_MAX && plan.next != page_end {
            let Some(step) = self.step(plan.next) else {
                plan.end = End::Stepped;
                return plan;
            };
            plan.words.push(step.word.0);
            match step.op {
                Op::Stepped => {
                    plan.end = End::Stepped;
                    return plan;
                }
                Op::Leaves => {
                    plan.end = End::Leaves;
                    plan.steps.push(step);
                    plan.next = plan.next.wrapping_add(INSTRUCTION_BYTES);
                    return plan;
                }
                Op::Branch { .. } | Op::Jump { .. } | Op::JumpToReg { .. } => {
                    plan.end = match self.branch(step, page_end) {
                        Some(branch) => {
                            plan.next = step.pc.wrapping_add(if is_likely(step.op) { 2 } else { 1 } * INSTRUCTION_BYTES);
                            plan.words.push(branch.delay.word.0);
                            self.note_loop(&mut plan, &branch);
                            plan.branch = Some(branch);
                            End::Branches
                        }
                        None => End::Stepped,
                    };
                    return plan;
                }
                _ => {
                    plan.steps.push(step);
                    plan.next = plan.next.wrapping_add(INSTRUCTION_BYTES);
                }
            }
        }
        plan
    }

    /// None when it is the interpreter's, with the instruction after it.
    fn branch(&self, step: Step, page_end: u32) -> Option<Branch> {
        let at = step.pc.wrapping_add(INSTRUCTION_BYTES);
        if at == page_end {
            return None;
        }
        let delay = self.step(at)?;
        let taken_is_stepped = matches!(delay.op, Op::Stepped | Op::Leaves | Op::Branch { .. } | Op::Jump { .. } | Op::JumpToReg { .. });
        if taken_is_stepped && !is_likely(step.op) {
            return None;
        }
        let target = match step.op {
            // Run again after a load that raises an exception, it would jump to where it links.
            Op::JumpToReg { link } if link != 0 && link == step.word.rs() => return None,
            Op::JumpToReg { .. } => None,
            Op::Jump { .. } => Some((step.word.0 & 0x03ff_ffff) << 2 | at & 0xf000_0000),
            _ => Some(at.wrapping_add_signed(step.word.signed() * INSTRUCTION_BYTES as i32)),
        };
        let end = at.wrapping_add(INSTRUCTION_BYTES);
        // A short loop over two pages could change behind its back (`note_loop`).
        if target.is_some_and(|target| target < end && end - target <= IDLE_LOOP_BYTES_MAX && target / PAGE_BYTES != at / PAGE_BYTES) {
            return None;
        }
        let may_idle = target.is_some_and(|target| {
            let mut body = (target..end).step_by(INSTRUCTION_BYTES as usize);
            target < end && end - target <= IDLE_LOOP_BYTES_MAX && body.all(|pc| (self.word)(pc).is_some_and(|word| (self.is_idle)(word)))
        });
        Some(Branch { step, delay, taken_is_stepped, target, may_idle })
    }

    /// A short loop's words are the block's too, all of them: what it does at its end depends on them.
    fn note_loop(&self, plan: &mut Plan, branch: &Branch) {
        let Some(target) = branch.target else { return };
        let end = branch.delay.pc.wrapping_add(INSTRUCTION_BYTES);
        if target < plan.from && end - target <= IDLE_LOOP_BYTES_MAX {
            let before: Option<Vec<u32>> = (target..plan.from).step_by(INSTRUCTION_BYTES as usize).map(self.word).collect();
            if let Some(before) = before {
                plan.words.splice(0..0, before);
                plan.from = target;
            }
        }
    }

    /// The blocks written together: the one at `pc`, first, and the nearest it leads to that are `worth` it.
    pub fn region(&self, pc: u32, worth: &dyn Fn(u32) -> bool) -> Vec<Plan> {
        let mut plans = vec![self.plan(pc)];
        let mut ahead: VecDeque<u32> = plans[0].ways().collect();
        while let Some(pc) = ahead.pop_front() {
            if plans.len() == REGION_BLOCKS {
                break;
            }
            if !worth(pc) || plans.iter().any(|plan| plan.pc == pc) {
                continue;
            }
            let plan = self.plan(pc);
            if !plan.is_empty() {
                ahead.extend(plan.ways());
                plans.push(plan);
            }
        }
        plans
    }
}

fn is_likely(op: Op) -> bool { matches!(op, Op::Branch { likely: true, .. }) }

impl Plan {
    /// Nothing in it is worth a function.
    pub fn is_empty(&self) -> bool { self.steps.is_empty() && self.branch.is_none() }

    /// Where the program may go on after it.
    fn ways(&self) -> impl Iterator<Item = u32> + use<> {
        let after_step = matches!(self.end, End::Stepped).then(|| self.next.wrapping_add(INSTRUCTION_BYTES));
        let (target, after) = match &self.branch {
            Some(branch) => {
                let conditional = matches!(branch.step.op, Op::Branch { .. });
                // A call comes back.
                let returns = !conditional && links(branch.step.op);
                let back = branch.delay.pc.wrapping_add(INSTRUCTION_BYTES);
                (branch.target, if conditional { Some(self.next) } else { returns.then_some(back) })
            }
            None => (None, matches!(self.end, End::RunsOn).then_some(self.next)),
        };
        [after, target, after_step].into_iter().flatten()
    }
}

fn links(op: Op) -> bool { matches!(op, Op::Jump { links: true } | Op::Branch { links: true, .. }) || matches!(op, Op::JumpToReg { link } if link != 0) }

/// Whether not taking it is a moment to test for events, as the interpreter has it.
pub fn tests_when_not_taken(condition: Condition, likely: bool) -> bool {
    match condition {
        Condition::Equal | Condition::NotEqual => true,
        Condition::Float(_) => false,
        _ => likely,
    }
}
