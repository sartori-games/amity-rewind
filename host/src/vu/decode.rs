//! What each half of a vector unit's pair does. Only what the compiler writes code for: the rest (`None`) is stepped by
//! the core's interpreter.

/// What an arithmetic instruction does with fs, ft and the accumulator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sum {
    Add,
    Sub,
    Mul,
    /// The accumulator plus fs times ft.
    Madd,
    /// The accumulator minus it.
    Msub,
}

/// The second operand.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Against {
    Ft,
    /// One lane of ft in all four.
    FtLane(u8),
    I,
    Q,
}

/// The upper half. `fd`, `fs` and `ft` are the code's fields ([`Fields`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Upper {
    Nop,
    /// Arithmetic that writes MAC flags, into fd or the accumulator.
    Fmac { sum: Sum, against: Against, to_acc: bool },
    /// OPMULA and OPMSUB: the halves of a cross product.
    Outer { sum: Sum, to_acc: bool },
    Larger(Against),
    Smaller(Against),
    Abs,
    /// To a float from fixed point with so many bits below the point, and back.
    Itof(u32),
    Ftoi(u32),
    Clip,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Condition {
    Equal,
    NotEqual,
    /// Of `is` against zero, signed.
    Less,
    Greater,
    LessOrEqual,
    GreaterOrEqual,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlagTest {
    And,
    Equal,
    Or,
}

/// How a load or a store finds its place: from the base register, which it may move on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    /// Base plus the code's immediate.
    Offset,
    /// At the base alone.
    Base,
    ThenIncrement,
    DecrementFirst,
}

/// The lower half.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lower {
    Load(Place),
    Store(Place),
    LoadInt(Place),
    StoreInt(Place),
    IntAdd,
    IntSub,
    IntAnd,
    IntOr,
    /// `is` plus a constant, into `it`.
    IntAddConst(i32),
    Move,
    /// MR32: the lanes one place round.
    Rotate,
    IntToLanes,
    LaneToInt,
    /// MFP.
    ReadP,
    SetClip,
    ClipTest(FlagTest),
    ReadClip,
    StatusTest(FlagTest),
    MacTest(FlagTest),
    Branch(Condition),
    /// B, and BAL when it links.
    Jump { link: bool },
    /// JR, and JALR when it links.
    JumpToInt { link: bool },
    /// WAITQ, WAITP: only the wait.
    Wait,
    /// The core's own function runs it, on the registers in memory: divisions, the EFU, random numbers, XTOP and XITOP.
    Called,
}

/// The fields instructions share.
#[derive(Clone, Copy, Debug)]
pub struct Fields(pub u32);

impl Fields {
    pub fn ft(self) -> usize { (self.0 >> 16 & 31) as usize }
    pub fn fs(self) -> usize { (self.0 >> 11 & 31) as usize }
    pub fn fd(self) -> usize { (self.0 >> 6 & 31) as usize }
    /// The lanes it writes, x in bit 3.
    pub fn lanes(self) -> u8 { (self.0 >> 21 & 15) as u8 }
    pub fn fsf(self) -> u8 { (self.0 >> 21 & 3) as u8 }
    pub fn imm11(self) -> i32 { (self.0 << 21) as i32 >> 21 }
    pub fn imm12(self) -> u32 { (self.0 >> 21 & 1) << 11 | self.0 & 0x7ff }
    pub fn imm24(self) -> u32 { self.0 & 0xff_ffff }
    fn imm5(self) -> i32 { (self.0 << 21) as i32 >> 27 }
    fn imm15(self) -> i32 { (self.0 >> 10 & 0x7800 | self.0 & 0x7ff) as i32 }
    /// Its operation, for the codes that keep it in the low 11 bits: a table (bits 0 and 1) and a place in it.
    fn sub_table(self) -> u32 { self.0 >> 4 & 0x7c | self.0 & 3 }
}

/// The codes 0x3c to 0x3f name a table of 32 more instructions.
const SUB_TABLES: u32 = 0x3c;

pub fn upper(code: u32) -> Option<Upper> {
    use Against::{Ft, FtLane, I, Q};
    let lane = FtLane((code & 3) as u8);
    let fmac = |sum, against, to_acc| Some(Upper::Fmac { sum, against, to_acc });
    let op = code & 0x3f;
    if op < SUB_TABLES {
        return match op {
            0x00..=0x03 => fmac(Sum::Add, lane, false),
            0x04..=0x07 => fmac(Sum::Sub, lane, false),
            0x08..=0x0b => fmac(Sum::Madd, lane, false),
            0x0c..=0x0f => fmac(Sum::Msub, lane, false),
            0x10..=0x13 => Some(Upper::Larger(lane)),
            0x14..=0x17 => Some(Upper::Smaller(lane)),
            0x18..=0x1b => fmac(Sum::Mul, lane, false),
            0x1c => fmac(Sum::Mul, Q, false),
            0x1d => Some(Upper::Larger(I)),
            0x1e => fmac(Sum::Mul, I, false),
            0x1f => Some(Upper::Smaller(I)),
            0x20 => fmac(Sum::Add, Q, false),
            0x21 => fmac(Sum::Madd, Q, false),
            0x22 => fmac(Sum::Add, I, false),
            0x23 => fmac(Sum::Madd, I, false),
            0x24 => fmac(Sum::Sub, Q, false),
            0x25 => fmac(Sum::Msub, Q, false),
            0x26 => fmac(Sum::Sub, I, false),
            0x27 => fmac(Sum::Msub, I, false),
            0x28 => fmac(Sum::Add, Ft, false),
            0x29 => fmac(Sum::Madd, Ft, false),
            0x2a => fmac(Sum::Mul, Ft, false),
            0x2b => Some(Upper::Larger(Ft)),
            0x2c => fmac(Sum::Sub, Ft, false),
            0x2d => fmac(Sum::Msub, Ft, false),
            0x2e => Some(Upper::Outer { sum: Sum::Msub, to_acc: false }),
            0x2f => Some(Upper::Smaller(Ft)),
            _ => None,
        };
    }
    match Fields(code).sub_table() {
        0x00..=0x03 => fmac(Sum::Add, lane, true),
        0x04..=0x07 => fmac(Sum::Sub, lane, true),
        0x08..=0x0b => fmac(Sum::Madd, lane, true),
        0x0c..=0x0f => fmac(Sum::Msub, lane, true),
        0x10 => Some(Upper::Itof(0)),
        0x11 => Some(Upper::Itof(4)),
        0x12 => Some(Upper::Itof(12)),
        0x13 => Some(Upper::Itof(15)),
        0x14 => Some(Upper::Ftoi(0)),
        0x15 => Some(Upper::Ftoi(4)),
        0x16 => Some(Upper::Ftoi(12)),
        0x17 => Some(Upper::Ftoi(15)),
        0x18..=0x1b => fmac(Sum::Mul, lane, true),
        0x1c => fmac(Sum::Mul, Q, true),
        0x1d => Some(Upper::Abs),
        0x1e => fmac(Sum::Mul, I, true),
        0x1f => Some(Upper::Clip),
        0x20 => fmac(Sum::Add, Q, true),
        0x21 => fmac(Sum::Madd, Q, true),
        0x22 => fmac(Sum::Add, I, true),
        0x23 => fmac(Sum::Madd, I, true),
        0x24 => fmac(Sum::Sub, Q, true),
        0x25 => fmac(Sum::Msub, Q, true),
        0x26 => fmac(Sum::Sub, I, true),
        0x27 => fmac(Sum::Msub, I, true),
        0x28 => fmac(Sum::Add, Ft, true),
        0x29 => fmac(Sum::Madd, Ft, true),
        0x2a => fmac(Sum::Mul, Ft, true),
        0x2c => fmac(Sum::Sub, Ft, true),
        0x2d => fmac(Sum::Msub, Ft, true),
        0x2e => Some(Upper::Outer { sum: Sum::Mul, to_acc: true }),
        0x2f => Some(Upper::Nop),
        _ => None,
    }
}

/// The lower half's `code` on `unit`. XGKICK (it stops VU1 for a transfer, for cycles only its data tells) and FSSET
/// (it rewrites the sticky flags the compiled code keeps apart) are left to the interpreter, and so is an integer
/// register above the 16 there are.
pub fn lower(unit: usize, code: u32) -> Option<Lower> {
    let f = Fields(code);
    let (is, it, id) = (f.fs() < 16, f.ft() < 16, f.fd() < 16);
    let when = |fields_name_registers: bool, op: Lower| fields_name_registers.then_some(op);
    match code >> 25 {
        0x00 => when(is, Lower::Load(Place::Offset)),
        0x01 => when(it, Lower::Store(Place::Offset)),
        0x04 => when(is && it, Lower::LoadInt(Place::Offset)),
        0x05 => when(is && it, Lower::StoreInt(Place::Offset)),
        0x08 => when(is && it, Lower::IntAddConst(f.imm15())),
        0x09 => when(is && it, Lower::IntAddConst(-f.imm15())),
        0x10 => Some(Lower::ClipTest(FlagTest::Equal)),
        0x11 => Some(Lower::SetClip),
        0x12 => Some(Lower::ClipTest(FlagTest::And)),
        0x13 => Some(Lower::ClipTest(FlagTest::Or)),
        0x14 => when(it, Lower::StatusTest(FlagTest::Equal)),
        0x16 => when(it, Lower::StatusTest(FlagTest::And)),
        0x17 => when(it, Lower::StatusTest(FlagTest::Or)),
        0x18 => when(is && it, Lower::MacTest(FlagTest::Equal)),
        0x1a => when(is && it, Lower::MacTest(FlagTest::And)),
        0x1b => when(is && it, Lower::MacTest(FlagTest::Or)),
        0x1c => when(it, Lower::ReadClip),
        0x20 => Some(Lower::Jump { link: false }),
        0x21 => when(it, Lower::Jump { link: true }),
        0x24 => when(is, Lower::JumpToInt { link: false }),
        0x25 => when(is && it, Lower::JumpToInt { link: true }),
        0x28 => when(is && it, Lower::Branch(Condition::Equal)),
        0x29 => when(is && it, Lower::Branch(Condition::NotEqual)),
        0x2c => when(is, Lower::Branch(Condition::Less)),
        0x2d => when(is, Lower::Branch(Condition::Greater)),
        0x2e => when(is, Lower::Branch(Condition::LessOrEqual)),
        0x2f => when(is, Lower::Branch(Condition::GreaterOrEqual)),
        0x40 => match code & 0x3f {
            0x30 => when(is && it && id, Lower::IntAdd),
            0x31 => when(is && it && id, Lower::IntSub),
            0x32 => when(is && it, Lower::IntAddConst(f.imm5())),
            0x34 => when(is && it && id, Lower::IntAnd),
            0x35 => when(is && it && id, Lower::IntOr),
            SUB_TABLES..=0x3f => match f.sub_table() {
                0x30 => Some(Lower::Move),
                0x31 => Some(Lower::Rotate),
                0x34 => when(is, Lower::Load(Place::ThenIncrement)),
                0x35 => when(it, Lower::Store(Place::ThenIncrement)),
                0x36 => when(is, Lower::Load(Place::DecrementFirst)),
                0x37 => when(it, Lower::Store(Place::DecrementFirst)),
                // DIV, SQRT, RSQRT; RNEXT, RGET, RINIT, RXOR.
                0x38..=0x3a | 0x40..=0x43 => Some(Lower::Called),
                0x3b | 0x7b => Some(Lower::Wait),
                0x3c => when(it, Lower::LaneToInt),
                0x3d => when(is, Lower::IntToLanes),
                0x3e => when(is && it, Lower::LoadInt(Place::Base)),
                0x3f => when(is && it, Lower::StoreInt(Place::Base)),
                0x64 => Some(Lower::ReadP),
                // XTOP, which VU0 doesn't have, and XITOP.
                0x68 => when(it && unit == 1, Lower::Called),
                0x69 => when(it, Lower::Called),
                // The EFU.
                0x70..=0x76 | 0x78..=0x7a | 0x7c..=0x7e => Some(Lower::Called),
                _ => None,
            },
            _ => None,
        },
        _ => None,
    }
}
