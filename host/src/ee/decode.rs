//! The EE's instructions, as far as the compiler tells them apart: what it writes itself, what it has the core's
//! function do, and what it leaves to the interpreter.

use std::mem::offset_of;

use super::abi::{CP0_CONFIG, CP0_ENTRY_HI, EeRegs, FpuRegs};
use super::quad::{QuadOp, quad};
use crate::jit::emit::{IntOp, LongOp, LongTest};
use crate::vu::abi;

/// An instruction's fields.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Word(pub u32);

impl Word {
    pub fn major(self) -> u32 { self.0 >> 26 }
    pub fn rs(self) -> usize { (self.0 >> 21 & 31) as usize }
    pub fn rt(self) -> usize { (self.0 >> 16 & 31) as usize }
    pub fn rd(self) -> usize { (self.0 >> 11 & 31) as usize }
    pub fn sa(self) -> usize { (self.0 >> 6 & 31) as usize }
    pub fn funct(self) -> u32 { self.0 & 63 }
    pub fn unsigned(self) -> u64 { (self.0 & 0xffff).into() }
    /// The sign-extended immediate.
    pub fn signed(self) -> i32 { (self.0 as i16).into() }
}

/// The second operand of an operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operand {
    Reg(usize),
    Const(u64),
}

/// When a branch is taken; `rs` against `rt` or zero.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Condition {
    Equal,
    NotEqual,
    LessOrEqual,
    Greater,
    Less,
    GreaterOrEqual,
    /// The FPU's comparison flag is this.
    Float(bool),
}

/// Of two float registers.
#[derive(Clone, Copy, Debug)]
pub enum FloatOp {
    Add,
    Sub,
    Mul,
    /// The product added to what is in `FpuRegs` at `accumulator`, or subtracted from it.
    AddProduct { accumulator: usize, subtracts: bool },
}

#[derive(Clone, Copy, Debug)]
pub enum Compare {
    Equal,
    Less,
    LessOrEqual,
}

#[derive(Clone, Copy, Debug)]
pub enum VuReg {
    Vector(usize),
    /// Its number among `VuRegs::vi`.
    Word(usize),
}

#[derive(Clone, Copy, Debug)]
pub enum Op {
    Nothing,
    /// On the low words, the result sign-extended. One that `traps` raises an exception where it overflows.
    Add { to: usize, a: usize, b: Operand, traps: bool },
    Sub { to: usize, a: usize, b: usize, traps: bool },
    Long { op: LongOp, to: usize, a: usize, b: Operand },
    Nor { to: usize, a: usize, b: usize },
    /// `to` is 1 or 0.
    Test { test: LongTest, to: usize, a: usize, b: Operand },
    Shift { op: IntOp, to: usize, a: usize, by: Operand },
    /// `from` when `when` is zero, or isn't.
    MoveIf { to: usize, from: usize, when: usize, zero: bool },
    /// Sign-extended into LO and HI, and LO into `to`; `second` is the other pair of them.
    Multiply { to: usize, a: usize, b: usize, signed: bool, second: bool },
    /// To a register from 64 bits elsewhere in `EeRegs`, and the other way.
    MoveFrom { to: usize, at: usize },
    MoveTo { at: usize, from: usize },
    /// All 128 bits.
    Quad(QuadOp),
    Load { bytes: u32, signed: bool },
    Store { bytes: u32 },
    LoadQuad,
    StoreQuad,
    LoadFloat,
    StoreFloat,
    /// VU0's vectors.
    LoadVector,
    StoreVector,
    /// Between a register and VU0's: QMFC2 and QMTC2 with a vector, CFC2 and CTC2 with an integer or control register.
    FromVu(VuReg),
    ToVu(VuReg),
    /// A load or store the core does, checked first.
    Access,
    /// Words of `FpuRegs`: `to` the bits of `from` that `keep` has, `flip` of them inverted.
    FloatBits { to: usize, from: usize, keep: u32, flip: u32, clears_flags: bool },
    /// Where in `FpuRegs` they are.
    Float { op: FloatOp, to: usize, a: usize, b: usize },
    CompareFloats { compare: Compare, a: usize, b: usize },
    /// From an integer and to one, cut and at its ends.
    IntToFloat { to: usize, from: usize },
    FloatToInt { to: usize, from: usize },
    FromFloat { to: usize, from: usize },
    ToFloat { to: usize, from: usize },
    /// The core's function, which raises no exception and leaves pc alone. One that `moves_clock` may let VU0 catch up,
    /// for which the cycles gone by are counted first.
    Called { moves_clock: bool },
    Branch { condition: Condition, likely: bool, links: bool },
    Jump { links: bool },
    JumpToReg { link: usize },
    /// The core's function, which says in pc where the program goes on.
    Leaves,
    /// The interpreter's.
    Stepped,
}

const fn low(of: usize) -> usize { of }
const fn high(of: usize) -> usize { of + 8 }

pub fn fpr_at(reg: usize) -> usize { offset_of!(FpuRegs, fpr) + reg * 4 }

pub fn decode(word: u32) -> Op {
    let w = Word(word);
    let immediate = Operand::Const(w.signed() as i64 as u64);
    match w.major() {
        0x00 => special(w),
        0x01 => register_immediate(w),
        0x02 => Op::Jump { links: false },
        0x03 => Op::Jump { links: true },
        0x04 => branch(Condition::Equal, false),
        0x05 => branch(Condition::NotEqual, false),
        0x06 => branch(Condition::LessOrEqual, false),
        0x07 => branch(Condition::Greater, false),
        0x08 => Op::Add { to: w.rt(), a: w.rs(), b: immediate, traps: true },
        0x09 => Op::Add { to: w.rt(), a: w.rs(), b: immediate, traps: false },
        0x0a => Op::Test { test: LongTest::Less, to: w.rt(), a: w.rs(), b: immediate },
        0x0b => Op::Test { test: LongTest::LessUnsigned, to: w.rt(), a: w.rs(), b: immediate },
        0x0c => Op::Long { op: LongOp::And, to: w.rt(), a: w.rs(), b: Operand::Const(w.unsigned()) },
        0x0d => Op::Long { op: LongOp::Or, to: w.rt(), a: w.rs(), b: Operand::Const(w.unsigned()) },
        0x0e => Op::Long { op: LongOp::Xor, to: w.rt(), a: w.rs(), b: Operand::Const(w.unsigned()) },
        0x0f => Op::Long { op: LongOp::Or, to: w.rt(), a: 0, b: Operand::Const((word << 16) as i32 as i64 as u64) },
        0x10 => system(w),
        0x11 => float(w),
        0x12 => vector_unit(w),
        0x14 => branch(Condition::Equal, true),
        0x15 => branch(Condition::NotEqual, true),
        0x16 => branch(Condition::LessOrEqual, true),
        0x17 => branch(Condition::Greater, true),
        0x19 => Op::Long { op: LongOp::Add, to: w.rt(), a: w.rs(), b: immediate },
        0x1a | 0x1b | 0x22 | 0x26 | 0x2a | 0x2c | 0x2d | 0x2e => Op::Access,
        0x1c => multimedia(w),
        0x1e => Op::LoadQuad,
        0x1f => Op::StoreQuad,
        0x20 => Op::Load { bytes: 1, signed: true },
        0x21 => Op::Load { bytes: 2, signed: true },
        0x23 => Op::Load { bytes: 4, signed: true },
        0x24 => Op::Load { bytes: 1, signed: false },
        0x25 => Op::Load { bytes: 2, signed: false },
        0x27 => Op::Load { bytes: 4, signed: false },
        0x28 => Op::Store { bytes: 1 },
        0x29 => Op::Store { bytes: 2 },
        0x2b => Op::Store { bytes: 4 },
        0x31 => Op::LoadFloat,
        // CACHE, all of whose effects are the core's, in COP0's TagLo at most.
        0x2f => Op::Called { moves_clock: false },
        0x33 => Op::Nothing,
        0x36 => Op::LoadVector,
        0x37 => Op::Load { bytes: 8, signed: false },
        0x39 => Op::StoreFloat,
        0x3e => Op::StoreVector,
        0x3f => Op::Store { bytes: 8 },
        // DADDI, which traps and nothing uses; what doesn't exist.
        _ => Op::Stepped,
    }
}

fn branch(condition: Condition, likely: bool) -> Op { Op::Branch { condition, likely, links: false } }

fn special(w: Word) -> Op {
    let (to, a, b) = (w.rd(), w.rs(), w.rt());
    let long = |op| Op::Long { op, to, a, b: Operand::Reg(b) };
    let by = |op, by| Op::Shift { op, to, a: b, by };
    let long_by = |op, by| Op::Long { op, to, a: b, b: by };
    let amount = Operand::Const(w.sa() as u64);
    let amount_and_32 = Operand::Const(w.sa() as u64 + 32);
    let (hi, lo) = (offset_of!(EeRegs, hi), offset_of!(EeRegs, lo));
    match w.funct() {
        0x00 => by(IntOp::Shl, amount),
        0x02 => by(IntOp::Shr, amount),
        0x03 => by(IntOp::Sar, amount),
        0x04 => by(IntOp::Shl, Operand::Reg(a)),
        0x06 => by(IntOp::Shr, Operand::Reg(a)),
        0x07 => by(IntOp::Sar, Operand::Reg(a)),
        0x08 => Op::JumpToReg { link: 0 },
        0x09 => Op::JumpToReg { link: to },
        0x0a => Op::MoveIf { to, from: a, when: b, zero: true },
        0x0b => Op::MoveIf { to, from: a, when: b, zero: false },
        // SYSCALL.
        0x0c => Op::Leaves,
        0x0f => Op::Nothing,
        0x10 => Op::MoveFrom { to, at: low(hi) },
        0x11 => Op::MoveTo { at: low(hi), from: a },
        0x12 => Op::MoveFrom { to, at: low(lo) },
        0x13 => Op::MoveTo { at: low(lo), from: a },
        0x14 => long_by(LongOp::Shl, Operand::Reg(a)),
        0x16 => long_by(LongOp::Shr, Operand::Reg(a)),
        0x17 => long_by(LongOp::Sar, Operand::Reg(a)),
        0x18 => Op::Multiply { to, a, b, signed: true, second: false },
        0x19 => Op::Multiply { to, a, b, signed: false, second: false },
        // DIV and DIVU, MFSA and MTSA.
        0x1a | 0x1b | 0x28 | 0x29 => Op::Called { moves_clock: false },
        0x20 => Op::Add { to, a, b: Operand::Reg(b), traps: true },
        0x21 => Op::Add { to, a, b: Operand::Reg(b), traps: false },
        0x22 => Op::Sub { to, a, b, traps: true },
        0x23 => Op::Sub { to, a, b, traps: false },
        0x24 => long(LongOp::And),
        0x25 => long(LongOp::Or),
        0x26 => long(LongOp::Xor),
        0x27 => Op::Nor { to, a, b },
        0x2a => Op::Test { test: LongTest::Less, to, a, b: Operand::Reg(b) },
        0x2b => Op::Test { test: LongTest::LessUnsigned, to, a, b: Operand::Reg(b) },
        0x2d => long(LongOp::Add),
        0x2f => long(LongOp::Sub),
        0x38 => long_by(LongOp::Shl, amount),
        0x3a => long_by(LongOp::Shr, amount),
        0x3b => long_by(LongOp::Sar, amount),
        0x3c => long_by(LongOp::Shl, amount_and_32),
        0x3e => long_by(LongOp::Shr, amount_and_32),
        0x3f => long_by(LongOp::Sar, amount_and_32),
        // BREAK, the traps, DADD and DSUB, which trap and nothing uses.
        _ => Op::Stepped,
    }
}

fn register_immediate(w: Word) -> Op {
    let on = |condition, likely, links| Op::Branch { condition, likely, links };
    match w.rt() {
        0x00 => on(Condition::Less, false, false),
        0x01 => on(Condition::GreaterOrEqual, false, false),
        0x02 => on(Condition::Less, true, false),
        0x03 => on(Condition::GreaterOrEqual, true, false),
        0x10 => on(Condition::Less, false, true),
        0x11 => on(Condition::GreaterOrEqual, false, true),
        0x12 => on(Condition::Less, true, true),
        0x13 => on(Condition::GreaterOrEqual, true, true),
        // MTSAB, MTSAH.
        0x18 | 0x19 => Op::Called { moves_clock: false },
        _ => Op::Stepped,
    }
}

fn system(w: Word) -> Op {
    match (w.rs(), w.funct()) {
        // MTC0 to what changes how memory looks, or the clock.
        (0x04, _) if matches!(w.rd(), CP0_ENTRY_HI | CP0_CONFIG) => Op::Stepped,
        // MFC0, MTC0, EI, DI.
        (0x00 | 0x04, _) | (0x10, 0x38 | 0x39) => Op::Called { moves_clock: false },
        // ERET.
        (0x10, 0x18) => Op::Leaves,
        _ => Op::Stepped,
    }
}

fn float(w: Word) -> Op {
    let (from, second, to) = (fpr_at(w.rd()), fpr_at(w.rt()), fpr_at(w.sa()));
    let accumulator = offset_of!(FpuRegs, acc);
    let sign = 1 << 31;
    let of_two = |op, to| Op::Float { op, to, a: from, b: second };
    let with_product = |subtracts, to| of_two(FloatOp::AddProduct { accumulator, subtracts }, to);
    let compare = |compare| Op::CompareFloats { compare, a: from, b: second };
    match (w.rs(), w.funct()) {
        (0x00, _) => Op::FromFloat { to: w.rt(), from },
        (0x04, _) => Op::ToFloat { to: from, from: w.rt() },
        (0x08, _) => match w.rt() {
            0 => branch(Condition::Float(false), false),
            1 => branch(Condition::Float(true), false),
            2 => branch(Condition::Float(false), true),
            3 => branch(Condition::Float(true), true),
            _ => Op::Stepped,
        },
        (0x10, 0x00) => of_two(FloatOp::Add, to),
        (0x10, 0x01) => of_two(FloatOp::Sub, to),
        (0x10, 0x02) => of_two(FloatOp::Mul, to),
        (0x10, 0x18) => of_two(FloatOp::Add, accumulator),
        (0x10, 0x19) => of_two(FloatOp::Sub, accumulator),
        (0x10, 0x1a) => of_two(FloatOp::Mul, accumulator),
        (0x10, 0x1c) => with_product(false, to),
        (0x10, 0x1d) => with_product(true, to),
        (0x10, 0x1e) => with_product(false, accumulator),
        (0x10, 0x1f) => with_product(true, accumulator),
        (0x10, 0x32) => compare(Compare::Equal),
        (0x10, 0x34) => compare(Compare::Less),
        (0x10, 0x36) => compare(Compare::LessOrEqual),
        (0x10, 0x05) => Op::FloatBits { to, from, keep: !sign, flip: 0, clears_flags: true },
        (0x10, 0x06) => Op::FloatBits { to, from, keep: !0, flip: 0, clears_flags: false },
        (0x10, 0x07) => Op::FloatBits { to, from, keep: !0, flip: sign, clears_flags: true },
        (0x10, 0x24) => Op::FloatToInt { to, from },
        (0x14, 0x20) => Op::IntToFloat { to, from },
        // CFC1, CTC1 and the rest of the arithmetic.
        (0x02 | 0x06 | 0x10 | 0x14, _) => Op::Called { moves_clock: false },
        _ => Op::Stepped,
    }
}

/// Those of VU0's registers that are more than a word, or not to be written: R, those the hardware sets, and those that
/// reset or start a unit.
fn vector_unit(w: Word) -> Op {
    const RANDOM: usize = 20;
    match (w.rs(), w.rd()) {
        (0x01, reg) => Op::FromVu(VuReg::Vector(reg)),
        (0x02, reg) if reg != RANDOM => Op::FromVu(VuReg::Word(reg)),
        (0x05, reg) => Op::ToVu(VuReg::Vector(reg)),
        (0x06, reg) if reg < abi::VI_MAC || matches!(reg, abi::VI_I | abi::VI_Q) => Op::ToVu(VuReg::Word(reg)),
        // BC2.
        (0x08, _) => Op::Stepped,
        _ => Op::Called { moves_clock: true },
    }
}

fn multimedia(w: Word) -> Op {
    let (to, a, b) = (w.rd(), w.rs(), w.rt());
    let (hi, lo) = (offset_of!(EeRegs, hi), offset_of!(EeRegs, lo));
    match w.funct() {
        0x10 => Op::MoveFrom { to, at: high(hi) },
        0x11 => Op::MoveTo { at: high(hi), from: a },
        0x12 => Op::MoveFrom { to, at: high(lo) },
        0x13 => Op::MoveTo { at: high(lo), from: a },
        0x18 => Op::Multiply { to, a, b, signed: true, second: true },
        0x19 => Op::Multiply { to, a, b, signed: false, second: true },
        _ => quad(w).map_or(Op::Called { moves_clock: false }, Op::Quad),
    }
}
