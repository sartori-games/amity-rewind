//! `Emit` in the computer's own code, by Cranelift. The units' rounding (toward zero, denormals as zero) is the thread's
//! while a program runs, so a float operation is one instruction, as in VUvec.h.

use std::ffi::c_void;
use std::mem::offset_of;
use std::ptr::NonNull;

use cranelift_codegen::Context;
use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::immediates::V128Imm;
use cranelift_codegen::ir::types::{F32, F32X4, F64, I16, I16X8, I32, I32X4, I64, I8, I8X16};
use cranelift_codegen::ir::{AbiParam, Block, ConstantData, Endianness, InstBuilder, JumpTableData, MemFlagsData, SigRef, Signature, Type, Value};
use cranelift_codegen::isa::CallConv;
use cranelift_codegen::settings::{self, Configurable};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};
use cranelift_jit::{JITBuilder, JITModule};
use cranelift_module::{Module, default_libcall_names};

use super::arena::Arena;
use super::emit::{ClampedOp, Emit, FloatOp, IntOp, LaneOp, Lanes, LongOp, LongTest, POINTERS, Pointer, ShiftOp, Start, Target, VecOp};
use super::{Care, Slot};

const SIGN: u32 = 0x8000_0000;
/// The largest finite float's word.
const MAX_FLOAT: u32 = 0x7f7f_ffff;
/// `log2` of the bytes of a page and of an entry of the map of pages.
const PAGE_SHIFT: i64 = 12;
const ENTRY_SHIFT: i64 = 3;

/// Calls the function at `place` with the rest of its arguments.
type Entry = unsafe extern "C" fn(place: *const u8, *mut u8, *mut u8, *mut u8, *mut u8, u64) -> u32;

/// A function of the written code, with its `emit::Pointer`s and its number; answers with an `emit::Target::Exit`'s.
/// Its own calling convention keeps no register for its caller, so that one can go on with another at no cost.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Code {
    place: NonNull<u8>,
    entry: Entry,
}

// SAFETY: code, which any thread can run.
unsafe impl Send for Code {}

impl Code {
    /// # Safety
    /// The `Backend` that wrote it is alive, and it takes these.
    pub unsafe fn run(self, pointers: [*mut u8; POINTERS], number: u64) -> u32 {
        let [a, b, c, d] = pointers;
        // SAFETY: the caller's.
        unsafe { (self.entry)(self.place.as_ptr(), a, b, c, d, number) }
    }
}

/// Holds the code written so far, which goes with it.
pub struct Backend {
    /// None only while it is dropped.
    module: Option<JITModule>,
    context: Context,
    builder: FunctionBuilderContext,
    /// Of the functions written.
    signature: Signature,
    entry: Entry,
}

/// Of nothing yet.
unsafe extern "C" fn no_entry(_: *const u8, _: *mut u8, _: *mut u8, _: *mut u8, _: *mut u8, _: u64) -> u32 { unreachable!("replaced as the backend is made") }

impl Backend {
    /// None on a computer Cranelift has no code for.
    pub fn new(care: Care) -> Option<Backend> {
        let mut flags = settings::builder();
        // Quick is a third of the time to write, for twice the code.
        let effort = match care {
            Care::Quick => [("opt_level", "none"), ("regalloc_algorithm", "single_pass")],
            Care::Careful => [("opt_level", "speed"), ("regalloc_algorithm", "backtracking")],
        };
        let checked = if cfg!(debug_assertions) { "true" } else { "false" };
        for (name, value) in effort.into_iter().chain([("preserve_frame_pointers", "true"), ("is_pic", "false"), ("use_colocated_libcalls", "false"), ("enable_verifier", checked)]) {
            flags.set(name, value).expect("a setting Cranelift has");
        }
        let isa = cranelift_native::builder().ok()?.finish(settings::Flags::new(flags)).ok()?;
        let mut builder = JITBuilder::with_isa(isa, default_libcall_names());
        builder.memory_provider(Box::new(Arena::new()));
        let module = JITModule::new(builder);
        let context = module.make_context();
        let mut signature = Signature::new(CallConv::Tail);
        signature.params.extend(std::iter::repeat_n(AbiParam::new(module.target_config().pointer_type()), POINTERS));
        signature.params.push(AbiParam::new(I64));
        signature.returns.push(AbiParam::new(I32));
        let mut backend = Backend { module: Some(module), context, builder: FunctionBuilderContext::new(), signature, entry: no_entry };
        backend.write_entry()?;
        Some(backend)
    }

    fn write_entry(&mut self) -> Option<()> {
        let module = self.module.as_mut()?;
        let mut signature = module.make_signature();
        signature.params.push(AbiParam::new(module.target_config().pointer_type()));
        signature.params.extend(&self.signature.params);
        signature.returns.extend(&self.signature.returns);
        self.context.func.signature = signature;
        let mut b = FunctionBuilder::new(&mut self.context.func, &mut self.builder);
        let block = b.create_block();
        b.append_block_params_for_function_params(block);
        b.switch_to_block(block);
        let params = b.block_params(block).to_vec();
        let callee = b.import_signature(self.signature.clone());
        let call = b.ins().call_indirect(callee, params[0], &params[1..]);
        let answer = b.inst_results(call)[0];
        b.ins().return_(&[answer]);
        b.seal_all_blocks();
        b.finalize(module.target_config());
        let entry = self.finish()?;
        // SAFETY: just written with `Entry`'s signature, in the computer's own calling convention.
        self.entry = unsafe { std::mem::transmute::<*const u8, Entry>(entry.as_ptr()) };
        Some(())
    }

    /// The code of the function in `context`.
    fn finish(&mut self) -> Option<NonNull<u8>> {
        let module = self.module.as_mut()?;
        let written = module
            .declare_anonymous_function(&self.context.func.signature)
            .and_then(|id| module.define_function(id, &mut self.context).map(|()| id))
            .and_then(|id| module.finalize_definitions().map(|()| id));
        module.clear_context(&mut self.context);
        NonNull::new(module.get_finalized_function(written.ok()?).cast_mut())
    }

    /// Writes a function of `blocks` blocks with `body`. None when Cranelift refuses it or there is no memory for it.
    pub fn write(&mut self, blocks: usize, start: Start, body: impl FnOnce(&mut Writer<'_>)) -> Option<Code> {
        let module = self.module.as_mut()?;
        self.context.func.signature = self.signature.clone();
        let nothing = module.make_signature();

        let b = FunctionBuilder::new(&mut self.context.func, &mut self.builder);
        let mut writer = Writer::start(b, blocks, start, nothing, self.signature.clone());
        body(&mut writer);
        writer.leave();
        writer.b.seal_all_blocks();
        writer.b.finalize(module.target_config());
        Some(Code { place: self.finish()?, entry: self.entry })
    }
}

impl Drop for Backend {
    fn drop(&mut self) {
        if let Some(module) = self.module.take() {
            // SAFETY: whoever drops this drops what it wrote (run.rs), and none of it is running.
            unsafe { module.free_memory() };
        }
    }
}

pub struct Writer<'a> {
    b: FunctionBuilder<'a>,
    blocks: Vec<Block>,
    /// Where the function returns, each with its answer: written last, a block being filled before the next.
    exits: Vec<(Block, u32)>,
    pointers: [Value; POINTERS],
    number: Value,
    splits: Vec<Split>,
    /// What was being written ended with `go`.
    gone: bool,
    nothing: SigRef,
    /// The functions'.
    signature: SigRef,
}

/// Two arms being written.
struct Split {
    usual: Block,
    /// Where they meet, if one of them gets there.
    join: Block,
    joined: bool,
}

/// Always there, and aligned.
fn memory() -> MemFlagsData { MemFlagsData::trusted() }

/// Always there.
fn unaligned() -> MemFlagsData { MemFlagsData::new().with_notrap() }

fn same_bits() -> MemFlagsData { MemFlagsData::new().with_endianness(Endianness::Little) }

impl<'a> Writer<'a> {
    fn start(mut b: FunctionBuilder<'a>, blocks: usize, start: Start, nothing: Signature, signature: Signature) -> Writer<'a> {
        let entry = b.create_block();
        b.append_block_params_for_function_params(entry);
        b.switch_to_block(entry);
        let blocks: Vec<Block> = (0..blocks).map(|_| b.create_block()).collect();
        let params = b.block_params(entry);
        let (pointers, number) = (std::array::from_fn(|i| params[i]), params[POINTERS]);
        match start {
            Start::First => b.ins().jump(blocks[0], &[]),
            Start::Number => {
                let calls: Vec<_> = blocks.iter().map(|to| b.func.dfg.block_call(*to, &[])).collect();
                let table = b.create_jump_table(JumpTableData::new(calls[0], &calls));
                let index = b.ins().ireduce(I32, number);
                b.ins().br_table(index, table)
            }
        };
        let (nothing, signature) = (b.import_signature(nothing), b.import_signature(signature));
        Writer { b, blocks, exits: Vec::new(), pointers, number, splits: Vec::new(), gone: false, nothing, signature }
    }

    fn block_of(&mut self, target: Target) -> Block {
        match target {
            Target::Block(index) => self.blocks[index],
            Target::Exit(exit) => {
                let block = self.b.create_block();
                self.exits.push((block, exit));
                block
            }
        }
    }

    fn leave(&mut self) {
        for (block, exit) in std::mem::take(&mut self.exits) {
            self.b.switch_to_block(block);
            let exit = self.b.ins().iconst(I32, i64::from(exit));
            self.b.ins().return_(&[exit]);
        }
    }

    fn float_of(&mut self, v: Value) -> Value { self.b.ins().bitcast(F32X4, same_bits(), v) }
    fn word_of(&mut self, v: Value) -> Value { self.b.ins().bitcast(I32X4, same_bits(), v) }

    fn shuffle(&mut self, a: Value, b: Value, words: [u8; 4]) -> Value {
        self.bytes(a, b, std::array::from_fn(|i| words[i / 4] * 4 + (i % 4) as u8))
    }

    /// Both as lanes of this type.
    fn lanes_of(&mut self, a: Value, b: Value, lanes: Type) -> (Value, Value) {
        (self.b.ins().bitcast(lanes, same_bits(), a), self.b.ins().bitcast(lanes, same_bits(), b))
    }

    fn compare(&mut self, code: IntCC, a: Value, b: Value) -> Value {
        let bit = self.b.ins().icmp(code, a, b);
        self.b.ins().uextend(I32, bit)
    }

    fn call_pointer(&mut self, function: unsafe extern "C" fn()) {
        let pointer = self.b.func.dfg.value_type(self.pointers[0]);
        let to = self.b.ins().iconst(pointer, function as *const c_void as usize as i64);
        self.b.ins().call_indirect(self.nothing, to, &[]);
    }
}

impl Emit for Writer<'_> {
    type Vec = Value;
    type Int = Value;
    type Long = Value;
    type Ptr = Value;

    fn start_block(&mut self, index: usize) {
        self.gone = false;
        self.b.switch_to_block(self.blocks[index]);
    }

    fn leave_when(&mut self, when: Value, exit: u32) {
        let leave = self.block_of(Target::Exit(exit));
        self.b.set_cold_block(leave);
        let on = self.b.create_block();
        self.b.ins().brif(when, leave, &[], on, &[]);
        self.b.switch_to_block(on);
    }

    fn split(&mut self, rare: Value) {
        let (arm, usual, join) = (self.b.create_block(), self.b.create_block(), self.b.create_block());
        self.b.set_cold_block(arm);
        self.b.ins().brif(rare, arm, &[], usual, &[]);
        self.b.switch_to_block(arm);
        self.splits.push(Split { usual, join, joined: false });
    }

    fn usually(&mut self, rare: Option<Value>) {
        let split = self.splits.last_mut().expect("after a split");
        if !std::mem::take(&mut self.gone) {
            split.joined = true;
            if rare.is_some() {
                self.b.append_block_param(split.join, I64);
            }
            self.b.ins().jump(split.join, rare.map(Into::into).as_slice());
        }
        self.b.switch_to_block(split.usual);
    }

    fn join(&mut self, usual: Option<Value>) -> Option<Value> {
        let Split { join, joined, .. } = self.splits.pop().expect("after a split");
        if !self.gone {
            self.b.ins().jump(join, usual.map(Into::into).as_slice());
        } else if !joined {
            return None;
        }
        self.gone = false;
        self.b.switch_to_block(join);
        self.b.block_params(join).first().copied()
    }

    fn go(&mut self, to: Target) {
        let to = self.block_of(to);
        self.b.ins().jump(to, &[]);
        self.gone = true;
    }

    fn go_through(&mut self, slot: Value, key: Value, exit: u32) {
        let there = self.b.ins().load(I32, memory(), slot, offset_of!(Slot, key) as i32);
        let other = self.compare(IntCC::NotEqual, there, key);
        self.leave_when(other, exit);
        let pointer = self.b.func.dfg.value_type(slot);
        let code = self.b.ins().load(pointer, memory(), slot, (offset_of!(Slot, code) + offset_of!(Code, place)) as i32);
        let number = self.b.ins().uload32(memory(), slot, offset_of!(Slot, number) as i32);
        let [a, b, c, d] = self.pointers;
        self.b.ins().return_call_indirect(self.signature, code, &[a, b, c, d, number]);
        self.gone = true;
    }

    fn go_either(&mut self, when: Value, then: Target, otherwise: Target) {
        let (then, otherwise) = (self.block_of(then), self.block_of(otherwise));
        self.b.ins().brif(when, then, &[], otherwise, &[]);
    }

    fn call_when(&mut self, when: Value, function: unsafe extern "C" fn()) {
        let (call, on) = (self.b.create_block(), self.b.create_block());
        self.b.set_cold_block(call);
        self.b.ins().brif(when, call, &[], on, &[]);
        self.b.switch_to_block(call);
        self.call_pointer(function);
        self.b.ins().jump(on, &[]);
        self.b.switch_to_block(on);
    }

    fn call(&mut self, function: unsafe extern "C" fn()) { self.call_pointer(function) }

    fn pointer(&mut self, of: Pointer) -> Value { self.pointers[of.0] }
    fn number(&mut self) -> Value { self.number }

    fn fixed(&mut self, address: usize) -> Value {
        let pointer = self.b.func.dfg.value_type(self.pointers[0]);
        self.b.ins().iconst(pointer, address as i64)
    }

    fn near(&mut self, of: Pointer, base: usize, address: usize) -> Value {
        match i32::try_from(address.wrapping_sub(base) as isize) {
            Ok(bytes) => self.b.ins().iadd_imm_s(self.pointers[of.0], i64::from(bytes)),
            Err(_) => self.fixed(address),
        }
    }

    fn through(&mut self, map: Value, address: Value) -> Value {
        let address = self.b.ins().uextend(I64, address);
        let page = self.b.ins().ushr_imm_u(address, PAGE_SHIFT);
        let entry = self.b.ins().ishl_imm_u(page, ENTRY_SHIFT);
        let entry = self.b.ins().iadd(map, entry);
        let bias = self.b.ins().load(I64, memory(), entry, 0);
        self.b.ins().iadd(bias, address)
    }

    fn is_nowhere(&mut self, place: Value) -> Value {
        let sign = self.b.ins().ushr_imm_u(place, 63);
        self.b.ins().ireduce(I32, sign)
    }

    fn offset(&mut self, from: Value, bytes: Value) -> Value {
        let pointer = self.b.func.dfg.value_type(from);
        let bytes = self.b.ins().uextend(pointer, bytes);
        self.b.ins().iadd(from, bytes)
    }

    fn choose(&mut self, when: Value, then: Value, otherwise: Value) -> Value { self.b.ins().select(when, then, otherwise) }

    fn load(&mut self, from: Value, at: usize) -> Value { self.b.ins().load(I32X4, memory(), from, at as i32) }
    fn store(&mut self, to: Value, at: usize, value: Value) { self.b.ins().store(memory(), value, to, at as i32); }
    fn load_words(&mut self, from: Value, at: usize) -> Value { self.b.ins().load(I32X4, unaligned(), from, at as i32) }
    fn load_long(&mut self, from: Value, at: usize) -> Value { self.b.ins().load(I64, memory(), from, at as i32) }
    fn store_long(&mut self, to: Value, at: usize, value: Value) { self.b.ins().store(memory(), value, to, at as i32); }
    fn load_word(&mut self, from: Value, at: usize) -> Value { self.b.ins().load(I32, memory(), from, at as i32) }
    fn store_word(&mut self, to: Value, at: usize, value: Value) { self.b.ins().store(memory(), value, to, at as i32); }
    fn load_half(&mut self, from: Value, at: usize) -> Value { self.b.ins().uload16(I32, memory(), from, at as i32) }

    fn store_half(&mut self, to: Value, at: usize, value: Value) {
        let half = self.b.ins().ireduce(I16, value);
        self.b.ins().store(memory(), half, to, at as i32);
    }

    fn load_byte(&mut self, from: Value, at: usize) -> Value { self.b.ins().uload8(I32, memory(), from, at as i32) }

    fn store_byte(&mut self, to: Value, at: usize, value: Value) {
        let byte = self.b.ins().ireduce(I8, value);
        self.b.ins().store(memory(), byte, to, at as i32);
    }

    fn int(&mut self, value: u32) -> Value { self.b.ins().iconst(I32, i64::from(value)) }

    fn int_op(&mut self, op: IntOp, a: Value, b: Value) -> Value {
        match op {
            IntOp::Add => self.b.ins().iadd(a, b),
            IntOp::Sub => self.b.ins().isub(a, b),
            IntOp::And => self.b.ins().band(a, b),
            IntOp::Or => self.b.ins().bor(a, b),
            IntOp::Shl => self.b.ins().ishl(a, b),
            IntOp::Shr => self.b.ins().ushr(a, b),
            IntOp::Sar => self.b.ins().sshr(a, b),
            IntOp::Equal => self.compare(IntCC::Equal, a, b),
            IntOp::NotEqual => self.compare(IntCC::NotEqual, a, b),
            IntOp::Less => self.compare(IntCC::SignedLessThan, a, b),
        }
    }

    fn long(&mut self, value: u64) -> Value { self.b.ins().iconst(I64, value as i64) }

    fn long_op(&mut self, op: LongOp, a: Value, b: Value) -> Value {
        match op {
            LongOp::Add => self.b.ins().iadd(a, b),
            LongOp::Sub => self.b.ins().isub(a, b),
            LongOp::And => self.b.ins().band(a, b),
            LongOp::Or => self.b.ins().bor(a, b),
            LongOp::Xor => self.b.ins().bxor(a, b),
            LongOp::Shl => self.b.ins().ishl(a, b),
            LongOp::Shr => self.b.ins().ushr(a, b),
            LongOp::Sar => self.b.ins().sshr(a, b),
            LongOp::Mul => self.b.ins().imul(a, b),
            LongOp::AddDoubles | LongOp::MulDoubles => {
                let (a, b) = (self.b.ins().bitcast(F64, same_bits(), a), self.b.ins().bitcast(F64, same_bits(), b));
                let result = if matches!(op, LongOp::AddDoubles) { self.b.ins().fadd(a, b) } else { self.b.ins().fmul(a, b) };
                self.b.ins().bitcast(I64, same_bits(), result)
            }
        }
    }

    fn long_test(&mut self, test: LongTest, a: Value, b: Value) -> Value {
        let code = match test {
            LongTest::Equal => IntCC::Equal,
            LongTest::NotEqual => IntCC::NotEqual,
            LongTest::Less => IntCC::SignedLessThan,
            LongTest::AtLeast => IntCC::SignedGreaterThanOrEqual,
            LongTest::LessUnsigned => IntCC::UnsignedLessThan,
            LongTest::AtLeastUnsigned => IntCC::UnsignedGreaterThanOrEqual,
        };
        self.compare(code, a, b)
    }

    fn long_pick(&mut self, when: Value, a: Value, b: Value) -> Value { self.b.ins().select(when, a, b) }
    fn low(&mut self, of: Value) -> Value { self.b.ins().ireduce(I32, of) }
    fn widen(&mut self, value: Value, signed: bool) -> Value { if signed { self.b.ins().sextend(I64, value) } else { self.b.ins().uextend(I64, value) } }

    fn float_to_double(&mut self, word: Value) -> Value {
        let float = self.b.ins().bitcast(F32, same_bits(), word);
        let double = self.b.ins().fpromote(F64, float);
        self.b.ins().bitcast(I64, same_bits(), double)
    }

    fn vec(&mut self, lanes: [u32; 4]) -> Value {
        let mut bytes = [0u8; 16];
        for (to, lane) in bytes.chunks_exact_mut(4).zip(lanes) {
            to.copy_from_slice(&lane.to_le_bytes());
        }
        let constant = self.b.func.dfg.constants.insert(V128Imm(bytes).into());
        self.b.ins().vconst(I32X4, constant)
    }

    fn splat(&mut self, value: Value) -> Value { self.b.ins().splat(I32X4, value) }
    fn lane(&mut self, from: Value, lane: u8) -> Value { self.b.ins().extractlane(from, lane) }
    fn lanes(&mut self, from: Value, order: [u8; 4]) -> Value { self.shuffle(from, from, order) }

    fn blend(&mut self, lanes: u8, a: Value, b: Value) -> Value {
        // Cranelift has x86's blend for a shuffle that keeps every lane in place, and Arm's for a selection.
        if cfg!(target_arch = "x86_64") {
            self.shuffle(a, b, std::array::from_fn(|lane| lane as u8 + if lanes >> (3 - lane) & 1 != 0 { 0 } else { 4 }))
        } else {
            let mask = self.vec(std::array::from_fn(|lane| if lanes >> (3 - lane) & 1 != 0 { u32::MAX } else { 0 }));
            self.pick(mask, a, b)
        }
    }

    fn pick(&mut self, mask: Value, a: Value, b: Value) -> Value { self.b.ins().bitselect(mask, a, b) }

    fn vec_op(&mut self, op: VecOp, a: Value, b: Value) -> Value {
        match op {
            VecOp::And => self.b.ins().band(a, b),
            VecOp::Or => self.b.ins().bor(a, b),
            VecOp::Xor => self.b.ins().bxor(a, b),
        }
    }

    fn lane_op(&mut self, op: LaneOp, lanes: Lanes, a: Value, b: Value) -> Value {
        let (a, b) = match lanes {
            Lanes::Bytes => self.lanes_of(a, b, I8X16),
            Lanes::Halves => self.lanes_of(a, b, I16X8),
            Lanes::Words => (a, b),
        };
        let value = match op {
            LaneOp::Add => self.b.ins().iadd(a, b),
            LaneOp::Sub => self.b.ins().isub(a, b),
            LaneOp::Equal => self.b.ins().icmp(IntCC::Equal, a, b),
            LaneOp::Greater => self.b.ins().icmp(IntCC::SignedGreaterThan, a, b),
            LaneOp::Min => self.b.ins().smin(a, b),
            LaneOp::Max => self.b.ins().smax(a, b),
            LaneOp::MinUnsigned => self.b.ins().umin(a, b),
        };
        if matches!(lanes, Lanes::Words) { value } else { self.word_of(value) }
    }

    fn clamped(&mut self, op: ClampedOp, bytes: bool, a: Value, b: Value) -> Value {
        let (a, b) = self.lanes_of(a, b, if bytes { I8X16 } else { I16X8 });
        let value = match op {
            ClampedOp::Add => self.b.ins().sadd_sat(a, b),
            ClampedOp::Sub => self.b.ins().ssub_sat(a, b),
            ClampedOp::AddUnsigned => self.b.ins().uadd_sat(a, b),
            ClampedOp::SubUnsigned => self.b.ins().usub_sat(a, b),
        };
        self.word_of(value)
    }

    fn shifted(&mut self, op: ShiftOp, halves: bool, a: Value, by: u32) -> Value {
        let a = self.b.ins().bitcast(if halves { I16X8 } else { I32X4 }, same_bits(), a);
        let by = self.b.ins().iconst(I32, i64::from(by));
        let value = match op {
            ShiftOp::Left => self.b.ins().ishl(a, by),
            ShiftOp::Right => self.b.ins().ushr(a, by),
            ShiftOp::RightSigned => self.b.ins().sshr(a, by),
        };
        self.word_of(value)
    }

    fn bytes(&mut self, a: Value, b: Value, order: [u8; 16]) -> Value {
        let order = self.b.func.dfg.immediates.push(ConstantData::from(order.as_slice()));
        let (a, b) = self.lanes_of(a, b, I8X16);
        let shuffled = self.b.ins().shuffle(a, b, order);
        self.word_of(shuffled)
    }

    fn signs(&mut self, of: Value) -> Value { self.b.ins().sshr_imm_u(of, 31) }
    fn any(&mut self, of: Value) -> Value {
        let bit = self.b.ins().vany_true(of);
        self.b.ins().uextend(I32, bit)
    }

    fn sign_bits(&mut self, of: Value) -> Value { self.b.ins().vhigh_bits(I32, of) }

    fn operand(&mut self, word: Value) -> Value {
        let (largest, least) = (self.vec([MAX_FLOAT; 4]), self.vec([SIGN | MAX_FLOAT; 4]));
        let word = self.b.ins().smin(word, largest);
        self.b.ins().umin(word, least)
    }

    fn float(&mut self, op: FloatOp, a: Value, b: Value) -> Value {
        let (a, b) = (self.float_of(a), self.float_of(b));
        let result = match op {
            FloatOp::Add => self.b.ins().fadd(a, b),
            FloatOp::Sub => self.b.ins().fsub(a, b),
            FloatOp::Mul => self.b.ins().fmul(a, b),
        };
        self.word_of(result)
    }

    fn scale(&mut self, a: Value, by: f32) -> Value {
        let by = self.b.ins().iconst(I32, i64::from(by.to_bits()));
        let by = self.b.ins().bitcast(F32, same_bits(), by);
        let by = self.b.ins().splat(F32X4, by);
        let a = self.float_of(a);
        let result = self.b.ins().fmul(a, by);
        self.word_of(result)
    }

    fn int_to_float(&mut self, a: Value) -> Value {
        let f = self.b.ins().fcvt_from_sint(F32X4, a);
        self.word_of(f)
    }

    fn float_to_int(&mut self, a: Value) -> Value {
        let f = self.float_of(a);
        self.b.ins().fcvt_to_sint_sat(I32X4, f)
    }
}
