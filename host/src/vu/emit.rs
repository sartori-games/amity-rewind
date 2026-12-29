//! The machine a vector unit's code is written for: 128-bit vectors of four 32-bit lanes and 32-bit integers, in as many
//! values as wanted. A back end turns it into the computer's own code (native.rs) or the browser's (wasm.rs).

/// Lane by lane; comparisons set all of a lane's bits or none.
#[derive(Clone, Copy, Debug)]
pub enum VecOp {
    And,
    Or,
    Xor,
    Add,
    Equal,
    /// Signed.
    Greater,
    Min,
    Max,
    MinUnsigned,
}

/// Lane by lane, as VUvec.h defines them: toward zero, denormals as zero, no infinity.
#[derive(Clone, Copy, Debug)]
pub enum FloatOp {
    Add,
    Sub,
    Mul,
}

/// Comparisons give 1 or 0.
#[derive(Clone, Copy, Debug)]
pub enum IntOp {
    Add,
    Sub,
    And,
    Or,
    Shl,
    Equal,
    NotEqual,
    /// Signed.
    Less,
}

/// Where a block goes on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    /// At another block of the same function, by its number.
    Block(usize),
    /// Back to the caller, with this answer.
    Exit(u32),
}

/// What the function is called with, in this order; it answers with a `Target::Exit`'s number.
#[derive(Clone, Copy, Debug)]
pub enum Pointer {
    /// The unit's `VuRegs`.
    Unit,
    /// The `Carry`.
    Carry,
    /// The unit's data memory.
    Data,
    /// The other unit's `VuRegs`, whose registers VU0 sees above its memory.
    Other,
}

/// The number of `Pointer`s; the cycle to stop before follows them.
pub const POINTERS: usize = 4;

/// Writes one function, block by block. Values belong to the block that made them: what goes from one to the next is
/// in memory.
pub trait Emit {
    type Vec: Copy;
    type Int: Copy;
    type Ptr: Copy;

    /// Starts block `index`; each is started once, 0 first, where the function begins.
    fn start_block(&mut self, index: usize);
    /// Leaves with `exit` unless `Carry::cycle` is so many cycles or more short of the one to stop before.
    fn leave_when_late(&mut self, cycles: u32, exit: u32);
    /// Ends the block.
    fn go(&mut self, to: Target);
    fn go_either(&mut self, when: Self::Int, then: Target, otherwise: Target);
    /// Calls `function` when `when` isn't 0.
    fn call_when(&mut self, when: Self::Int, function: unsafe extern "C" fn());
    fn call(&mut self, function: unsafe extern "C" fn());

    fn pointer(&mut self, of: Pointer) -> Self::Ptr;
    fn offset(&mut self, from: Self::Ptr, bytes: Self::Int) -> Self::Ptr;
    fn choose(&mut self, when: Self::Int, then: Self::Ptr, otherwise: Self::Ptr) -> Self::Ptr;

    /// `Carry::cycle` plus `cycles`, stored as 64 bits.
    fn store_cycle(&mut self, to: Self::Ptr, at: usize, cycles: u32);
    /// 16-byte aligned.
    fn load(&mut self, from: Self::Ptr, at: usize) -> Self::Vec;
    fn store(&mut self, to: Self::Ptr, at: usize, value: Self::Vec);
    fn load_word(&mut self, from: Self::Ptr, at: usize) -> Self::Int;
    fn store_word(&mut self, to: Self::Ptr, at: usize, value: Self::Int);
    fn load_half(&mut self, from: Self::Ptr, at: usize) -> Self::Int;
    fn store_half(&mut self, to: Self::Ptr, at: usize, value: Self::Int);

    fn int(&mut self, value: u32) -> Self::Int;
    fn int_op(&mut self, op: IntOp, a: Self::Int, b: Self::Int) -> Self::Int;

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
    /// All of a lane's bits set where its sign is.
    fn signs(&mut self, of: Self::Vec) -> Self::Vec;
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
