//! `Emit` in the computer's own code, by Cranelift. The unit's rounding (toward zero, denormals as zero) is the thread's
//! while a program runs, so a float operation is one instruction, as in VUvec.h.

use std::ffi::c_void;

use cranelift_codegen::Context;
use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::immediates::V128Imm;
use cranelift_codegen::ir::types::{F32, F32X4, I16, I32, I32X4, I64, I8X16};
use cranelift_codegen::ir::{AbiParam, Block, ConstantData, Endianness, InstBuilder, MemFlagsData, SigRef, Signature, Value};
use cranelift_codegen::settings::{self, Configurable};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};
use cranelift_jit::{JITBuilder, JITModule};
use cranelift_module::{Module, default_libcall_names};

use super::Code;
use super::emit::{Emit, FloatOp, IntOp, POINTERS, Pointer, Target, VecOp};
use super::pipes::Carry;

const SIGN: u32 = 0x8000_0000;
/// The largest finite float's word.
const MAX_FLOAT: u32 = 0x7f7f_ffff;

/// Holds the code written so far, which goes with it.
pub struct Backend {
    /// None only while it is dropped.
    module: Option<JITModule>,
    context: Context,
    builder: FunctionBuilderContext,
}

impl Backend {
    /// None on a computer Cranelift has no code for.
    pub fn new() -> Option<Backend> {
        let mut flags = settings::builder();
        // Written while the game plays: a third of the time to write, for code that is a tenth of a frame at most.
        let quick = [("opt_level", "none"), ("regalloc_algorithm", "single_pass")];
        let checked = if cfg!(debug_assertions) { "true" } else { "false" };
        for (name, value) in quick.into_iter().chain([("is_pic", "false"), ("use_colocated_libcalls", "false"), ("enable_verifier", checked)]) {
            flags.set(name, value).expect("a setting Cranelift has");
        }
        let isa = cranelift_native::builder().ok()?.finish(settings::Flags::new(flags)).ok()?;
        let module = JITModule::new(JITBuilder::with_isa(isa, default_libcall_names()));
        let context = module.make_context();
        Some(Backend { module: Some(module), context, builder: FunctionBuilderContext::new() })
    }

    /// Writes a function of `blocks` blocks with `body`. None when Cranelift refuses it or there is no memory for it.
    pub fn write(&mut self, blocks: usize, body: impl FnOnce(&mut Writer<'_>)) -> Option<Code> {
        let module = self.module.as_mut()?;
        let pointer = module.target_config().pointer_type();
        let mut signature = module.make_signature();
        signature.params.extend(std::iter::repeat_n(AbiParam::new(pointer), POINTERS));
        signature.params.push(AbiParam::new(I64));
        signature.returns.push(AbiParam::new(I32));
        self.context.func.signature = signature;
        let nothing = module.make_signature();

        let b = FunctionBuilder::new(&mut self.context.func, &mut self.builder);
        let mut writer = Writer::start(b, blocks, nothing);
        body(&mut writer);
        writer.leave();
        writer.b.seal_all_blocks();
        writer.b.finalize(module.target_config());

        let written = module
            .declare_anonymous_function(&self.context.func.signature)
            .and_then(|id| module.define_function(id, &mut self.context).map(|()| id))
            .and_then(|id| module.finalize_definitions().map(|()| id));
        module.clear_context(&mut self.context);
        let code: *const u8 = module.get_finalized_function(written.ok()?);
        // SAFETY: just written with `Code`'s signature, in the computer's own calling convention.
        Some(unsafe { std::mem::transmute::<*const u8, Code>(code) })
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
    until: Value,
    /// `Carry::cycle` where the block started.
    cycle: Value,
    nothing: SigRef,
}

/// Where the code's own memory is: always there, and aligned.
fn memory() -> MemFlagsData { MemFlagsData::trusted() }

fn same_bits() -> MemFlagsData { MemFlagsData::new().with_endianness(Endianness::Little) }

impl<'a> Writer<'a> {
    fn start(mut b: FunctionBuilder<'a>, blocks: usize, nothing: Signature) -> Writer<'a> {
        let entry = b.create_block();
        b.append_block_params_for_function_params(entry);
        b.switch_to_block(entry);
        let blocks: Vec<Block> = (0..blocks).map(|_| b.create_block()).collect();
        b.ins().jump(blocks[0], &[]);
        let params = b.block_params(entry);
        let (pointers, until) = (std::array::from_fn(|i| params[i]), params[POINTERS]);
        let nothing = b.import_signature(nothing);
        Writer { b, blocks, exits: Vec::new(), pointers, until, cycle: until, nothing }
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
        let bytes: Vec<u8> = words.iter().flat_map(|w| (0..4).map(move |i| w * 4 + i)).collect();
        let order = self.b.func.dfg.immediates.push(ConstantData::from(bytes.as_slice()));
        let a = self.b.ins().bitcast(I8X16, same_bits(), a);
        let b = self.b.ins().bitcast(I8X16, same_bits(), b);
        let shuffled = self.b.ins().shuffle(a, b, order);
        self.word_of(shuffled)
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
    type Ptr = Value;

    fn start_block(&mut self, index: usize) {
        self.b.switch_to_block(self.blocks[index]);
        let carry = self.pointers[Pointer::Carry as usize];
        self.cycle = self.b.ins().load(I64, memory(), carry, std::mem::offset_of!(Carry, cycle) as i32);
    }

    fn leave_when_late(&mut self, cycles: u32, exit: u32) {
        let last = self.b.ins().iadd_imm_u(self.cycle, i64::from(cycles));
        let late = self.b.ins().icmp(IntCC::UnsignedGreaterThanOrEqual, last, self.until);
        let leave = self.block_of(Target::Exit(exit));
        self.b.set_cold_block(leave);
        let on = self.b.create_block();
        self.b.ins().brif(late, leave, &[], on, &[]);
        self.b.switch_to_block(on);
    }

    fn go(&mut self, to: Target) {
        let to = self.block_of(to);
        self.b.ins().jump(to, &[]);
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

    fn pointer(&mut self, of: Pointer) -> Value { self.pointers[of as usize] }

    fn offset(&mut self, from: Value, bytes: Value) -> Value {
        let pointer = self.b.func.dfg.value_type(from);
        let bytes = self.b.ins().uextend(pointer, bytes);
        self.b.ins().iadd(from, bytes)
    }

    fn choose(&mut self, when: Value, then: Value, otherwise: Value) -> Value { self.b.ins().select(when, then, otherwise) }

    fn store_cycle(&mut self, to: Value, at: usize, cycles: u32) {
        let cycle = self.b.ins().iadd_imm_u(self.cycle, i64::from(cycles));
        self.b.ins().store(memory(), cycle, to, at as i32);
    }

    fn load(&mut self, from: Value, at: usize) -> Value { self.b.ins().load(I32X4, memory(), from, at as i32) }
    fn store(&mut self, to: Value, at: usize, value: Value) { self.b.ins().store(memory(), value, to, at as i32); }
    fn load_word(&mut self, from: Value, at: usize) -> Value { self.b.ins().load(I32, memory(), from, at as i32) }
    fn store_word(&mut self, to: Value, at: usize, value: Value) { self.b.ins().store(memory(), value, to, at as i32); }
    fn load_half(&mut self, from: Value, at: usize) -> Value { self.b.ins().uload16(I32, memory(), from, at as i32) }

    fn store_half(&mut self, to: Value, at: usize, value: Value) {
        let half = self.b.ins().ireduce(I16, value);
        self.b.ins().store(memory(), half, to, at as i32);
    }

    fn int(&mut self, value: u32) -> Value { self.b.ins().iconst(I32, i64::from(value)) }

    fn int_op(&mut self, op: IntOp, a: Value, b: Value) -> Value {
        let compare = |w: &mut Self, code| {
            let bit = w.b.ins().icmp(code, a, b);
            w.b.ins().uextend(I32, bit)
        };
        match op {
            IntOp::Add => self.b.ins().iadd(a, b),
            IntOp::Sub => self.b.ins().isub(a, b),
            IntOp::And => self.b.ins().band(a, b),
            IntOp::Or => self.b.ins().bor(a, b),
            IntOp::Shl => self.b.ins().ishl(a, b),
            IntOp::Equal => compare(self, IntCC::Equal),
            IntOp::NotEqual => compare(self, IntCC::NotEqual),
            IntOp::Less => compare(self, IntCC::SignedLessThan),
        }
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
            VecOp::Add => self.b.ins().iadd(a, b),
            VecOp::Equal => self.b.ins().icmp(IntCC::Equal, a, b),
            VecOp::Greater => self.b.ins().icmp(IntCC::SignedGreaterThan, a, b),
            VecOp::Min => self.b.ins().smin(a, b),
            VecOp::Max => self.b.ins().smax(a, b),
            VecOp::MinUnsigned => self.b.ins().umin(a, b),
        }
    }

    fn signs(&mut self, of: Value) -> Value { self.b.ins().sshr_imm_u(of, 31) }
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
