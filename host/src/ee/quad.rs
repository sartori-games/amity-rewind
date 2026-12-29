//! The EE's instructions on all 128 bits of its registers (MMI), as far as the compiler writes them itself.

use std::mem::offset_of;

use super::abi::EeRegs;
use super::decode::Word;
use crate::jit::emit::{ClampedOp, LaneOp, Lanes, ShiftOp, VecOp};

/// Of `rs` and `rt`, into `rd` where it doesn't say.
#[derive(Clone, Copy, Debug)]
pub enum QuadOp {
    Bits(VecOp),
    Nor,
    Lanes(LaneOp, Lanes),
    Clamped { op: ClampedOp, bytes: bool },
    /// `rt` alone.
    Shift { op: ShiftOp, halves: bool, by: u32 },
    /// The bytes of `rt`, 0 to 15, and of `rs`, from 16, in this order.
    Bytes([u8; 16]),
    /// From where this is in `EeRegs`, and there from `rs`.
    MoveFrom(usize),
    MoveTo(usize),
}

/// None for one that is left to the core's function.
pub fn quad(w: Word) -> Option<QuadOp> {
    match w.funct() {
        0x08 => zero(w.sa()),
        0x28 => one(w.sa()),
        0x09 => two(w.sa()),
        0x29 => three(w.sa()),
        0x34 => shift(ShiftOp::Left, true, w),
        0x36 => shift(ShiftOp::Right, true, w),
        0x37 => shift(ShiftOp::RightSigned, true, w),
        0x3c => shift(ShiftOp::Left, false, w),
        0x3e => shift(ShiftOp::Right, false, w),
        0x3f => shift(ShiftOp::RightSigned, false, w),
        _ => None,
    }
}

fn shift(op: ShiftOp, halves: bool, w: Word) -> Option<QuadOp> {
    let by = w.sa() as u32;
    Some(QuadOp::Shift { op, halves, by: if halves { by & 15 } else { by } })
}

fn zero(which: usize) -> Option<QuadOp> {
    let clamped = |op, bytes| QuadOp::Clamped { op, bytes };
    Some(match which {
        0x00 => QuadOp::Lanes(LaneOp::Add, Lanes::Words),
        0x01 => QuadOp::Lanes(LaneOp::Sub, Lanes::Words),
        0x02 => QuadOp::Lanes(LaneOp::Greater, Lanes::Words),
        0x03 => QuadOp::Lanes(LaneOp::Max, Lanes::Words),
        0x04 => QuadOp::Lanes(LaneOp::Add, Lanes::Halves),
        0x05 => QuadOp::Lanes(LaneOp::Sub, Lanes::Halves),
        0x06 => QuadOp::Lanes(LaneOp::Greater, Lanes::Halves),
        0x07 => QuadOp::Lanes(LaneOp::Max, Lanes::Halves),
        0x08 => QuadOp::Lanes(LaneOp::Add, Lanes::Bytes),
        0x09 => QuadOp::Lanes(LaneOp::Sub, Lanes::Bytes),
        0x0a => QuadOp::Lanes(LaneOp::Greater, Lanes::Bytes),
        // PEXTLW, PPACW, and the same of halves and bytes.
        0x12 => words([0, 4, 1, 5]),
        0x13 => words([0, 2, 4, 6]),
        0x14 => clamped(ClampedOp::Add, false),
        0x15 => clamped(ClampedOp::Sub, false),
        0x16 => halves([0, 8, 1, 9, 2, 10, 3, 11]),
        0x17 => halves([0, 2, 4, 6, 8, 10, 12, 14]),
        0x18 => clamped(ClampedOp::Add, true),
        0x19 => clamped(ClampedOp::Sub, true),
        0x1a => QuadOp::Bytes([0, 16, 1, 17, 2, 18, 3, 19, 4, 20, 5, 21, 6, 22, 7, 23]),
        0x1b => QuadOp::Bytes(std::array::from_fn(|i| 2 * i as u8)),
        _ => return None,
    })
}

fn one(which: usize) -> Option<QuadOp> {
    let clamped = |op, bytes| QuadOp::Clamped { op, bytes };
    Some(match which {
        0x02 => QuadOp::Lanes(LaneOp::Equal, Lanes::Words),
        0x03 => QuadOp::Lanes(LaneOp::Min, Lanes::Words),
        0x06 => QuadOp::Lanes(LaneOp::Equal, Lanes::Halves),
        0x07 => QuadOp::Lanes(LaneOp::Min, Lanes::Halves),
        0x0a => QuadOp::Lanes(LaneOp::Equal, Lanes::Bytes),
        // PEXTUW, and the same of halves and bytes.
        0x12 => words([2, 6, 3, 7]),
        0x14 => clamped(ClampedOp::AddUnsigned, false),
        0x15 => clamped(ClampedOp::SubUnsigned, false),
        0x16 => halves([4, 12, 5, 13, 6, 14, 7, 15]),
        0x18 => clamped(ClampedOp::AddUnsigned, true),
        0x19 => clamped(ClampedOp::SubUnsigned, true),
        0x1a => QuadOp::Bytes([8, 24, 9, 25, 10, 26, 11, 27, 12, 28, 13, 29, 14, 30, 15, 31]),
        _ => return None,
    })
}

fn two(which: usize) -> Option<QuadOp> {
    Some(match which {
        // PMFHI, PMFLO.
        0x08 => QuadOp::MoveFrom(offset_of!(EeRegs, hi)),
        0x09 => QuadOp::MoveFrom(offset_of!(EeRegs, lo)),
        // PINTH, PCPYLD.
        0x0a => halves([0, 12, 1, 13, 2, 14, 3, 15]),
        0x0e => words([0, 1, 4, 5]),
        0x12 => QuadOp::Bits(VecOp::And),
        0x13 => QuadOp::Bits(VecOp::Xor),
        // PEXEH, PREVH, PEXEW, PROT3W.
        0x1a => halves([2, 1, 0, 3, 6, 5, 4, 7]),
        0x1b => halves([3, 2, 1, 0, 7, 6, 5, 4]),
        0x1e => words([2, 1, 0, 3]),
        0x1f => words([1, 2, 0, 3]),
        _ => return None,
    })
}

fn three(which: usize) -> Option<QuadOp> {
    Some(match which {
        // PMTHI, PMTLO.
        0x08 => QuadOp::MoveTo(offset_of!(EeRegs, hi)),
        0x09 => QuadOp::MoveTo(offset_of!(EeRegs, lo)),
        // PINTEH, PCPYUD.
        0x0a => halves([0, 8, 2, 10, 4, 12, 6, 14]),
        0x0e => words([6, 7, 2, 3]),
        0x12 => QuadOp::Bits(VecOp::Or),
        0x13 => QuadOp::Nor,
        // PEXCH, PCPYH, PEXCW.
        0x1a => halves([0, 2, 1, 3, 4, 6, 5, 7]),
        0x1b => halves([0, 0, 0, 0, 4, 4, 4, 4]),
        0x1e => words([0, 2, 1, 3]),
        _ => return None,
    })
}

/// The halves of `rt`, 0 to 7, and of `rs`, from 8, in this order.
fn halves(order: [u8; 8]) -> QuadOp { QuadOp::Bytes(std::array::from_fn(|i| order[i / 2] * 2 + (i % 2) as u8)) }

/// The words of `rt`, 0 to 3, and of `rs`, from 4, in this order.
fn words(order: [u8; 4]) -> QuadOp { QuadOp::Bytes(std::array::from_fn(|i| order[i / 4] * 4 + (i % 4) as u8)) }
