//! The machine code is written for: 32 and 64-bit integers and 128-bit vectors of four 32-bit lanes, in as many values
//! as wanted. A back end turns it into the computer's own code (native.rs) or the browser's (wasm.rs).

#[derive(Clone, Copy, Debug)]
pub enum VecOp {
    And,
    Or,
    Xor,
}

/// What a vector is taken for.
#[derive(Clone, Copy, Debug)]
pub enum Lanes {
    Bytes,
    Halves,
    Words,
}

/// Lane by lane; comparisons set all of a lane's bits or none.
#[derive(Clone, Copy, Debug)]
pub enum LaneOp {
    Add,
    Sub,
    Equal,
    /// Signed, as the next two.
    Greater,
    Min,
    Max,
    MinUnsigned,
}

/// Sums that stop at the end of what a lane holds.
#[derive(Clone, Copy, Debug)]
pub enum ClampedOp {
    Add,
    Sub,
    AddUnsigned,
    SubUnsigned,
}

/// By less than a lane's bits.
#[derive(Clone, Copy, Debug)]
pub enum ShiftOp {
    Left,
    Right,
    /// Copies of the sign come in.
    RightSigned,
}

/// Lane by lane, as the core's VUvec.h defines them: toward zero, denormals as zero, no infinity.
#[derive(Clone, Copy, Debug)]
pub enum FloatOp {
    Add,
    Sub,
    Mul,
}

/// Comparisons give 1 or 0. Only the low five bits of a shift count.
#[derive(Clone, Copy, Debug)]
pub enum IntOp {
    Add,
    Sub,
    And,
    Or,
    Shl,
    Shr,
    /// Copies of the sign come in.
    Sar,
    Equal,
    NotEqual,
    /// Signed.
    Less,
}

/// Only the low six bits of a shift count.
#[derive(Clone, Copy, Debug)]
pub enum LongOp {
    Add,
    Sub,
    And,
    Or,
    Xor,
    Shl,
    Shr,
    Sar,
    Mul,
    /// Of the bits of two doubles; only where the result is exact, since the processor's rounding is whatever it is.
    AddDoubles,
    MulDoubles,
}

#[derive(Clone, Copy, Debug)]
pub enum LongTest {
    Equal,
    NotEqual,
    Less,
    AtLeast,
    LessUnsigned,
    AtLeastUnsigned,
}

/// Where a block goes on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    /// At another block of the same function, by its number.
    Block(usize),
    /// Back to the caller, with this answer.
    Exit(u32),
}

/// One of the pointers the function is called with, by its place among them.
#[derive(Clone, Copy, Debug)]
pub struct Pointer(pub usize);

/// How many there are; a 64-bit number follows them.
pub const POINTERS: usize = 4;

/// Where a function begins.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Start {
    /// At its first block.
    First,
    /// At the block its number says.
    Number,
}

/// Writes one function, block by block. Values belong to the block that made them: what goes from one to the next is
/// in memory.
pub trait Emit {
    type Vec: Copy;
    type Int: Copy;
    type Long: Copy;
    type Ptr: Copy;

    /// Starts block `index`; each is started once, in order.
    fn start_block(&mut self, index: usize);
    /// Leaves with `exit` when `when` isn't 0.
    fn leave_when(&mut self, when: Self::Int, exit: u32);
    /// What follows runs only when `rare` isn't 0, up to `usually`; what follows that only when it is, up to `join`.
    /// Either may give a value for `join` to give, or end with `go`, the block with it when both do; its other values
    /// are its own.
    fn split(&mut self, rare: Self::Int);
    fn usually(&mut self, rare: Option<Self::Long>);
    fn join(&mut self, usual: Option<Self::Long>) -> Option<Self::Long>;
    /// Ends the block.
    fn go(&mut self, to: Target);
    fn go_either(&mut self, when: Self::Int, then: Target, otherwise: Target);
    /// Ends the block with the function in `slot`, a `jit::Slot`, called with the same pointers in this one's stead; with
    /// `exit` when what is there is for another key.
    fn go_through(&mut self, slot: Self::Ptr, key: Self::Int, exit: u32);
    /// Calls `function` when `when` isn't 0.
    fn call_when(&mut self, when: Self::Int, function: unsafe extern "C" fn());
    fn call(&mut self, function: unsafe extern "C" fn());

    fn pointer(&mut self, of: Pointer) -> Self::Ptr;
    /// The function's number.
    fn number(&mut self) -> Self::Long;
    /// Something of the core's that stays where it is.
    fn fixed(&mut self, address: usize) -> Self::Ptr;
    /// The same, by way of the pointer `of`, which is always `base`: a shorter way when they are near each other.
    fn near(&mut self, of: Pointer, base: usize, address: usize) -> Self::Ptr;
    /// Where a console's `address` is by `map`, which holds for each page of 4 KiB what to add to an address in it.
    fn through(&mut self, map: Self::Ptr, address: Self::Int) -> Self::Ptr;
    /// Whether `through` gave no place in memory: its sign, 1 or 0.
    fn is_nowhere(&mut self, place: Self::Ptr) -> Self::Int;
    fn offset(&mut self, from: Self::Ptr, bytes: Self::Int) -> Self::Ptr;
    fn choose(&mut self, when: Self::Int, then: Self::Ptr, otherwise: Self::Ptr) -> Self::Ptr;

    /// 16-byte aligned.
    fn load(&mut self, from: Self::Ptr, at: usize) -> Self::Vec;
    fn store(&mut self, to: Self::Ptr, at: usize, value: Self::Vec);
    /// 4-byte aligned.
    fn load_words(&mut self, from: Self::Ptr, at: usize) -> Self::Vec;
    fn load_long(&mut self, from: Self::Ptr, at: usize) -> Self::Long;
    fn store_long(&mut self, to: Self::Ptr, at: usize, value: Self::Long);
    fn load_word(&mut self, from: Self::Ptr, at: usize) -> Self::Int;
    fn store_word(&mut self, to: Self::Ptr, at: usize, value: Self::Int);
    fn load_half(&mut self, from: Self::Ptr, at: usize) -> Self::Int;
    fn store_half(&mut self, to: Self::Ptr, at: usize, value: Self::Int);
    fn load_byte(&mut self, from: Self::Ptr, at: usize) -> Self::Int;
    fn store_byte(&mut self, to: Self::Ptr, at: usize, value: Self::Int);

    fn int(&mut self, value: u32) -> Self::Int;
    fn int_op(&mut self, op: IntOp, a: Self::Int, b: Self::Int) -> Self::Int;

    fn long(&mut self, value: u64) -> Self::Long;
    fn long_op(&mut self, op: LongOp, a: Self::Long, b: Self::Long) -> Self::Long;
    /// 1 or 0.
    fn long_test(&mut self, test: LongTest, a: Self::Long, b: Self::Long) -> Self::Int;
    /// `a` when `when` isn't 0, else `b`.
    fn long_pick(&mut self, when: Self::Int, a: Self::Long, b: Self::Long) -> Self::Long;
    fn low(&mut self, of: Self::Long) -> Self::Int;
    fn widen(&mut self, value: Self::Int, signed: bool) -> Self::Long;
    /// The bits of the double that the float with these bits is; of a denormal, infinity or NaN, any.
    fn float_to_double(&mut self, word: Self::Int) -> Self::Long;

    fn vec(&mut self, lanes: [u32; 4]) -> Self::Vec;
    fn splat(&mut self, value: Self::Int) -> Self::Vec;
    fn lane(&mut self, from: Self::Vec, lane: u8) -> Self::Int;
    /// The lanes of `from` in this order.
    fn lanes(&mut self, from: Self::Vec, order: [u8; 4]) -> Self::Vec;
    /// `a`'s lanes that `lanes` names (x in bit 3), `b`'s others.
    fn blend(&mut self, lanes: u8, a: Self::Vec, b: Self::Vec) -> Self::Vec;
    /// `a`'s bits where `mask`'s are set, `b`'s elsewhere.
    fn pick(&mut self, mask: Self::Vec, a: Self::Vec, b: Self::Vec) -> Self::Vec;
    fn vec_op(&mut self, op: VecOp, a: Self::Vec, b: Self::Vec) -> Self::Vec;
    fn lane_op(&mut self, op: LaneOp, lanes: Lanes, a: Self::Vec, b: Self::Vec) -> Self::Vec;
    /// On halves, or on bytes when `bytes`.
    fn clamped(&mut self, op: ClampedOp, bytes: bool, a: Self::Vec, b: Self::Vec) -> Self::Vec;
    /// On words, or on halves when `halves`.
    fn shifted(&mut self, op: ShiftOp, halves: bool, a: Self::Vec, by: u32) -> Self::Vec;
    /// The bytes of `a`, 0 to 15, and of `b`, from 16, in this order.
    fn bytes(&mut self, a: Self::Vec, b: Self::Vec, order: [u8; 16]) -> Self::Vec;
    /// All of a lane's bits set where its sign is.
    fn signs(&mut self, of: Self::Vec) -> Self::Vec;
    /// 1 when any bit is set.
    fn any(&mut self, of: Self::Vec) -> Self::Int;
    /// The lanes' sign bits, x in bit 0.
    fn sign_bits(&mut self, of: Self::Vec) -> Self::Int;

    /// A word as `float` takes it: exponent 255 as the largest finite float of its sign.
    fn operand(&mut self, word: Self::Vec) -> Self::Vec;
    /// Of two operands; the result is one.
    fn float(&mut self, op: FloatOp, a: Self::Vec, b: Self::Vec) -> Self::Vec;
    /// By a power of two.
    fn scale(&mut self, a: Self::Vec, by: f32) -> Self::Vec;
    fn int_to_float(&mut self, a: Self::Vec) -> Self::Vec;
    /// Toward zero; what is out of range at its end.
    fn float_to_int(&mut self, a: Self::Vec) -> Self::Vec;
}
