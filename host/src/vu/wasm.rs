//! `Emit` in the browser's code: a wasm module of one function for each region, compiled at once by the browser and put in
//! the table of the thread that runs the units (wasm.js). wasm rounds to nearest and keeps denormals, so a float
//! operation here is several, as in VUvec.h, whose results these are to the bit.

use wasm_encoder::{
    BlockType, CodeSection, EntityType, ExportKind, ExportSection, FunctionSection, ImportSection, InstructionSink, MemArg, MemArgTarget, MemoryType, Module, RefType, TableType, TypeSection, ValType,
};

use super::Code;
use super::emit::{Emit, FloatOp, IntOp, POINTERS, Pointer, Target, VecOp};
use super::pipes::Carry;

const SIGN: u32 = 0x8000_0000;
const EXPONENT: u32 = 0x7f80_0000;
/// The largest finite float's word.
const MAX_FLOAT: u32 = 0x7f7f_ffff;
/// The least normal float's word: anything nearer zero is a denormal, or zero.
const MIN_NORMAL: u32 = 0x0080_0000;
/// Of a double's mantissa, the bits a float has none for.
const BEYOND_FLOAT: i64 = (1 << 29) - 1;
/// 64 KiB pages of the most memory a module can have, which the helper's build allows itself (scripts/build-web.sh).
const MEMORY_PAGES_MAX: u64 = 65536;
/// The types of the written function and of what it calls.
const TYPE_CODE: u32 = 0;
const TYPE_CALLED: u32 = 1;
/// The local after the parameters: the block to go on with.
const NEXT: u32 = POINTERS as u32 + 1;

unsafe extern "C" {
    /// Compiles the module at `bytes` and puts its function in this thread's table: its place there, or 0 when the
    /// browser refuses it. wasm.js.
    fn rewind_wasm_install(bytes: *const u8, length: usize) -> usize;
    /// Frees a place in the table.
    fn rewind_wasm_remove(place: usize);
}

/// Holds the functions written so far, which go with it.
pub struct Backend {
    places: Vec<usize>,
}

impl Backend {
    pub fn new() -> Option<Backend> { Some(Backend { places: Vec::new() }) }

    /// Writes a function of `blocks` blocks with `body`. None when the browser refuses it.
    pub fn write(&mut self, blocks: usize, body: impl FnOnce(&mut Writer)) -> Option<Code> {
        let mut writer = Writer::start(blocks);
        body(&mut writer);
        let module = writer.finish();
        // SAFETY: the bytes are read before it returns.
        let place = unsafe { rewind_wasm_install(module.as_ptr(), module.len()) };
        if place == 0 {
            return None;
        }
        self.places.push(place);
        // SAFETY: on wasm a function pointer is a place in the table, and this one was just filled with `Code`'s type.
        Some(unsafe { std::mem::transmute::<usize, Code>(place) })
    }
}

impl Drop for Backend {
    fn drop(&mut self) {
        for place in &self.places {
            // SAFETY: whoever drops this drops what it wrote (run.rs), and none of it is running.
            unsafe { rewind_wasm_remove(*place) };
        }
    }
}

/// A value: known now, or in a local.
#[derive(Clone, Copy)]
pub enum Int {
    Known(u32),
    Local(u32),
}

#[derive(Clone, Copy)]
pub enum Vector {
    Known([u32; 4]),
    /// `even` when all its lanes are one.
    Local { index: u32, even: bool },
}

/// Writes a function: a loop over its blocks nested in one another, so that leaving the innermost is starting the next.
/// Each block is in a loop of its own too, for one that goes on with itself.
pub struct Writer {
    code: Vec<u8>,
    locals: Vec<ValType>,
    blocks: usize,
    /// The block being written.
    index: usize,
    /// `Carry::cycle` where it started.
    cycle: u32,
}

fn at(offset: usize, align: u32) -> MemArg { MemArg { offset: offset as u64, align, target: MemArgTarget::Memory(0), ordering: None } }

fn lanes_of(v: [u32; 4]) -> i128 { v.iter().rev().fold(0u128, |all, lane| all << 32 | u128::from(*lane)) as i128 }

impl Writer {
    fn start(blocks: usize) -> Writer {
        let mut w = Writer { code: Vec::new(), locals: vec![ValType::I32], blocks, index: 0, cycle: 0 };
        w.op().loop_(BlockType::Empty);
        for _ in 0..blocks {
            w.op().block(BlockType::Empty);
        }
        w.op().local_get(NEXT).br_table(0..blocks as u32 - 1, blocks as u32 - 1).end();
        w
    }

    /// The module: the function, with the memory, the table and the types it needs.
    fn finish(mut self) -> Vec<u8> {
        // The last block's loop, the loop over all, and the function.
        self.op().end().end().unreachable().end();
        let mut types = TypeSection::new();
        types.ty().function([ValType::I32, ValType::I32, ValType::I32, ValType::I32, ValType::I64], [ValType::I32]);
        types.ty().function([], []);
        let mut imports = ImportSection::new();
        imports.import("e", "m", MemoryType { minimum: 0, maximum: Some(MEMORY_PAGES_MAX), memory64: false, shared: true, page_size_log2: None });
        imports.import("e", "t", EntityType::Table(TableType { element_type: RefType::FUNCREF, table64: false, minimum: 0, maximum: None, shared: false }));
        let mut functions = FunctionSection::new();
        functions.function(TYPE_CODE);
        let mut exports = ExportSection::new();
        exports.export("f", ExportKind::Func, 0);
        let mut body = Vec::new();
        let mut runs: Vec<(u32, ValType)> = Vec::new();
        for ty in &self.locals {
            match runs.last_mut() {
                Some((count, last)) if last == ty => *count += 1,
                _ => runs.push((1, *ty)),
            }
        }
        let function = wasm_encoder::Function::new(runs);
        wasm_encoder::Encode::encode(&function, &mut body);
        // An encoded function is its length, then its locals: the code goes after them.
        let locals = &body[body.iter().position(|b| b & 0x80 == 0).map_or(0, |last| last + 1)..];
        let mut code = CodeSection::new();
        code.raw(&[locals, &self.code].concat());
        let mut module = Module::new();
        module.section(&types).section(&imports).section(&functions).section(&exports).section(&code);
        module.finish()
    }

    fn op(&mut self) -> InstructionSink<'_> { InstructionSink::new(&mut self.code) }

    fn local(&mut self, ty: ValType) -> u32 {
        self.locals.push(ty);
        (POINTERS + self.locals.len()) as u32
    }

    /// Keeps the stack's value in a local of its own.
    fn keep_int(&mut self) -> Int {
        let index = self.local(ValType::I32);
        self.op().local_set(index);
        Int::Local(index)
    }

    fn keep(&mut self, even: bool) -> Vector {
        let index = self.local(ValType::V128);
        self.op().local_set(index);
        Vector::Local { index, even }
    }

    fn push_int(&mut self, value: Int) -> &mut Self {
        match value {
            Int::Known(value) => self.op().i32_const(value as i32),
            Int::Local(index) => self.op().local_get(index),
        };
        self
    }

    fn push(&mut self, value: Vector) -> &mut Self {
        match value {
            Vector::Known(lanes) => self.op().v128_const(lanes_of(lanes)),
            Vector::Local { index, .. } => self.op().local_get(index),
        };
        self
    }

    fn even(&self, value: Vector) -> bool {
        match value {
            Vector::Known(lanes) => lanes.iter().all(|lane| *lane == lanes[0]),
            Vector::Local { even, .. } => even,
        }
    }

    /// Goes to `target` from `nested` blocks deeper than the code of the block being written.
    fn go_from(&mut self, target: Target, nested: u32) {
        let (index, blocks) = (self.index, self.blocks);
        let mut op = self.op();
        match target {
            Target::Exit(exit) => op.i32_const(exit as i32).return_(),
            // Its own loop is the nearest; the later blocks start where those around it end; the loop over all is last.
            Target::Block(to) if to >= index => op.br(nested + (to - index) as u32),
            Target::Block(to) => op.i32_const(to as i32).local_set(NEXT).br(nested + (blocks - index) as u32),
        };
    }

    fn shuffle(&mut self, a: Vector, b: Vector, words: [u8; 4]) -> Vector {
        let bytes = std::array::from_fn(|i| words[i / 4] * 4 + (i % 4) as u8);
        self.push(a).push(b).op().i8x16_shuffle(bytes);
        self.keep(false)
    }

    /// Denormals of the stack's value as zero, their sign kept.
    fn flush(&mut self) -> Vector {
        let v = self.keep(false);
        self.push(v).push(Vector::Known([EXPONENT; 4])).op().v128_and();
        self.push(Vector::Known([0; 4])).op().i32x4_eq();
        self.push(Vector::Known([!SIGN; 4])).op().v128_and();
        let magnitude = self.keep(false);
        self.push(v).push(magnitude).op().v128_andnot();
        self.keep(false)
    }

    /// Exponent 255 of the stack's value as the largest finite float of its sign.
    fn clamp(&mut self) {
        self.push(Vector::Known([MAX_FLOAT; 4])).op().i32x4_min_s();
        self.push(Vector::Known([SIGN | MAX_FLOAT; 4])).op().i32x4_min_u();
    }

    /// What a + b, `sum` to nearest, left out, exactly (TwoSum).
    fn sum_error(&mut self, a: Vector, b: Vector, sum: Vector) {
        self.push(sum).push(a).op().f32x4_sub();
        let b_in_sum = self.keep(false);
        self.push(a).push(sum).push(b_in_sum).op().f32x4_sub().f32x4_sub();
        self.push(b).push(b_in_sum).op().f32x4_sub().f32x4_add();
    }

    fn add(&mut self, a: Vector, b: Vector) -> Vector {
        self.push(a).push(b).op().f32x4_add();
        let sum = self.keep(false);
        self.sum_error(a, b, sum);
        let error = self.keep(false);
        let (Vector::Local { index: sum_at, .. }, Vector::Local { index: error_at, .. }) = (sum, error) else { unreachable!("just kept") };

        // The largest floats overflow, there or on the way to the error, which is then none.
        self.push(error).push(error).op().f32x4_ne();
        let overflowed = self.keep(false);
        self.push(overflowed).op().v128_any_true().if_(BlockType::Empty);
        // Half of each has half of the error; a sum past the largest float is that one, toward zero.
        let half = Vector::Known([0.5f32.to_bits(); 4]);
        self.push(a).push(half).op().f32x4_mul();
        let half_a = self.keep(false);
        self.push(b).push(half).op().f32x4_mul();
        let half_b = self.keep(false);
        self.push(half_a).push(half_b).op().f32x4_add();
        let half_sum = self.keep(false);
        self.sum_error(half_a, half_b, half_sum);
        self.push(error).push(overflowed).op().v128_bitselect();
        self.push(sum).op().f32x4_abs();
        self.push(Vector::Known([EXPONENT; 4])).op().i32x4_eq().v128_andnot().local_set(error_at);
        self.push(sum);
        self.clamp();
        self.op().local_set(sum_at).end();

        // Where the error points back to zero, the nearest float is one beyond the truncated one: a set lane is -1.
        self.push(sum).push(error).push(sum).op().v128_xor().i32_const(31).i32x4_shr_s();
        self.push(error).push(Vector::Known([0; 4])).op().f32x4_ne().v128_and().i32x4_add();
        self.flush()
    }

    /// Two lanes as doubles: the low ones, or the high ones.
    fn doubles(&mut self, v: Vector, high: bool) {
        self.push(v);
        if high && !self.even(v) {
            self.push(v).op().i8x16_shuffle(std::array::from_fn(|i| 8 + (i % 8) as u8));
        }
        self.op().f64x2_promote_low_f32x4();
    }

    /// Exact in double, then cut to a float's mantissa.
    fn multiply(&mut self, a: Vector, b: Vector) -> Vector {
        let halves = [false, true].map(|high| {
            self.doubles(a, high);
            self.doubles(b, high);
            self.op().f64x2_mul().v128_const(lanes_of([(!BEYOND_FLOAT) as u32, u32::MAX, (!BEYOND_FLOAT) as u32, u32::MAX])).v128_and();
            self.keep(false)
        });
        for half in halves {
            self.push(half).op().f32x4_demote_f64x2_zero();
        }
        self.op().i8x16_shuffle(std::array::from_fn(|i| if i < 8 { i } else { i + 8 } as u8));
        self.clamp();
        let product = self.keep(false);
        let Vector::Local { index, .. } = product else { unreachable!("just kept") };
        // One under the least normal float is zero, before the narrowing could round it up to that.
        self.push(product).push(Vector::Known([!SIGN; 4])).op().v128_and();
        self.push(Vector::Known([1; 4])).op().i32x4_sub();
        self.push(Vector::Known([MIN_NORMAL; 4])).op().i32x4_lt_u().v128_any_true().if_(BlockType::Empty);
        for half in halves {
            self.push(half).op().f64x2_abs();
            let least = f64::from(f32::MIN_POSITIVE).to_bits();
            let least = [least as u32, (least >> 32) as u32];
            self.op().v128_const(lanes_of([least[0], least[1], least[0], least[1]])).f64x2_lt();
        }
        self.op().i8x16_shuffle(std::array::from_fn(|i| (i / 4 * 8 + i % 4) as u8));
        self.push(Vector::Known([!SIGN; 4])).op().v128_and();
        let tiny = self.keep(false);
        self.push(product).push(tiny).op().v128_andnot().local_set(index).end();
        product
    }
}

impl Emit for Writer {
    type Vec = Vector;
    type Int = Int;
    /// The local an address is in.
    type Ptr = u32;

    fn start_block(&mut self, index: usize) {
        if index > 0 {
            // The last block's own loop, then the block this one starts after.
            self.op().end().end();
        }
        self.index = index;
        self.op().loop_(BlockType::Empty);
        self.cycle = self.local(ValType::I64);
        let cycle = self.cycle;
        self.op().local_get(Pointer::Carry as u32).i64_load(at(std::mem::offset_of!(Carry, cycle), 3)).local_set(cycle);
    }

    fn leave_when_late(&mut self, cycles: u32, exit: u32) {
        let cycle = self.cycle;
        self.op().local_get(cycle).i64_const(cycles.into()).i64_add().local_get(POINTERS as u32).i64_ge_u().if_(BlockType::Empty).i32_const(exit as i32).return_().end();
    }

    fn go(&mut self, to: Target) { self.go_from(to, 0) }

    fn go_either(&mut self, when: Int, then: Target, otherwise: Target) {
        self.push_int(when).op().if_(BlockType::Empty);
        self.go_from(then, 1);
        self.op().end();
        self.go_from(otherwise, 0);
    }

    fn call_when(&mut self, when: Int, function: unsafe extern "C" fn()) {
        self.push_int(when).op().if_(BlockType::Empty);
        self.call(function);
        self.op().end();
    }

    fn call(&mut self, function: unsafe extern "C" fn()) { self.op().i32_const(function as usize as i32).call_indirect(0, TYPE_CALLED); }

    fn pointer(&mut self, of: Pointer) -> u32 { of as u32 }

    fn offset(&mut self, from: u32, bytes: Int) -> u32 {
        self.op().local_get(from);
        self.push_int(bytes).op().i32_add();
        let to = self.local(ValType::I32);
        self.op().local_set(to);
        to
    }

    fn choose(&mut self, when: Int, then: u32, otherwise: u32) -> u32 {
        self.op().local_get(then).local_get(otherwise);
        self.push_int(when).op().select();
        let to = self.local(ValType::I32);
        self.op().local_set(to);
        to
    }

    fn store_cycle(&mut self, to: u32, offset: usize, cycles: u32) {
        let cycle = self.cycle;
        self.op().local_get(to).local_get(cycle).i64_const(cycles.into()).i64_add().i64_store(at(offset, 3));
    }

    fn load(&mut self, from: u32, offset: usize) -> Vector {
        self.op().local_get(from).v128_load(at(offset, 4));
        self.keep(false)
    }

    fn store(&mut self, to: u32, offset: usize, value: Vector) {
        self.op().local_get(to);
        self.push(value).op().v128_store(at(offset, 4));
    }

    fn load_word(&mut self, from: u32, offset: usize) -> Int {
        self.op().local_get(from).i32_load(at(offset, 2));
        self.keep_int()
    }

    fn store_word(&mut self, to: u32, offset: usize, value: Int) {
        self.op().local_get(to);
        self.push_int(value).op().i32_store(at(offset, 2));
    }

    fn load_half(&mut self, from: u32, offset: usize) -> Int {
        self.op().local_get(from).i32_load16_u(at(offset, 1));
        self.keep_int()
    }

    fn store_half(&mut self, to: u32, offset: usize, value: Int) {
        self.op().local_get(to);
        self.push_int(value).op().i32_store16(at(offset, 1));
    }

    fn int(&mut self, value: u32) -> Int { Int::Known(value) }

    fn int_op(&mut self, op: IntOp, a: Int, b: Int) -> Int {
        self.push_int(a).push_int(b);
        match op {
            IntOp::Add => self.op().i32_add(),
            IntOp::Sub => self.op().i32_sub(),
            IntOp::And => self.op().i32_and(),
            IntOp::Or => self.op().i32_or(),
            IntOp::Shl => self.op().i32_shl(),
            IntOp::Equal => self.op().i32_eq(),
            IntOp::NotEqual => self.op().i32_ne(),
            IntOp::Less => self.op().i32_lt_s(),
        };
        self.keep_int()
    }

    fn vec(&mut self, lanes: [u32; 4]) -> Vector { Vector::Known(lanes) }

    fn splat(&mut self, value: Int) -> Vector {
        self.push_int(value).op().i32x4_splat();
        self.keep(true)
    }

    fn lane(&mut self, from: Vector, lane: u8) -> Int {
        self.push(from).op().i32x4_extract_lane(lane);
        self.keep_int()
    }

    fn lanes(&mut self, from: Vector, order: [u8; 4]) -> Vector {
        match self.shuffle(from, from, order) {
            Vector::Local { index, .. } => Vector::Local { index, even: order.iter().all(|lane| *lane == order[0]) },
            known => known,
        }
    }

    fn blend(&mut self, lanes: u8, a: Vector, b: Vector) -> Vector {
        self.shuffle(a, b, std::array::from_fn(|lane| lane as u8 + if lanes >> (3 - lane) & 1 != 0 { 0 } else { 4 }))
    }

    fn pick(&mut self, mask: Vector, a: Vector, b: Vector) -> Vector {
        self.push(a).push(b).push(mask).op().v128_bitselect();
        self.keep(false)
    }

    fn vec_op(&mut self, op: VecOp, a: Vector, b: Vector) -> Vector {
        self.push(a).push(b);
        match op {
            VecOp::And => self.op().v128_and(),
            VecOp::Or => self.op().v128_or(),
            VecOp::Xor => self.op().v128_xor(),
            VecOp::Add => self.op().i32x4_add(),
            VecOp::Equal => self.op().i32x4_eq(),
            VecOp::Greater => self.op().i32x4_gt_s(),
            VecOp::Min => self.op().i32x4_min_s(),
            VecOp::Max => self.op().i32x4_max_s(),
            VecOp::MinUnsigned => self.op().i32x4_min_u(),
        };
        self.keep(false)
    }

    fn signs(&mut self, of: Vector) -> Vector {
        self.push(of).op().i32_const(31).i32x4_shr_s();
        self.keep(false)
    }

    fn sign_bits(&mut self, of: Vector) -> Int {
        self.push(of).op().i32x4_bitmask();
        self.keep_int()
    }

    fn operand(&mut self, word: Vector) -> Vector {
        self.push(word);
        self.clamp();
        let flushed = self.flush();
        match flushed {
            Vector::Local { index, .. } => Vector::Local { index, even: self.even(word) },
            known => known,
        }
    }

    fn float(&mut self, op: FloatOp, a: Vector, b: Vector) -> Vector {
        match op {
            FloatOp::Add => self.add(a, b),
            FloatOp::Sub => {
                let negated = self.vec_op(VecOp::Xor, b, Vector::Known([SIGN; 4]));
                self.add(a, negated)
            }
            FloatOp::Mul => self.multiply(a, b),
        }
    }

    fn scale(&mut self, a: Vector, by: f32) -> Vector {
        self.push(a).push(Vector::Known([by.to_bits(); 4])).op().f32x4_mul();
        self.keep(false)
    }

    fn int_to_float(&mut self, a: Vector) -> Vector {
        // Its magnitude to nearest, a step back where that went past it; the least integer's is itself, unsigned.
        self.push(a).op().i32x4_abs();
        let magnitude = self.keep(false);
        self.push(magnitude).op().f32x4_convert_i32x4_u();
        let nearest = self.keep(false);
        self.push(nearest).push(nearest).op().i32x4_trunc_sat_f32x4_u();
        self.push(magnitude).op().i32x4_gt_u().i32x4_add();
        self.push(a).push(Vector::Known([SIGN; 4])).op().v128_and().v128_or();
        self.keep(false)
    }

    fn float_to_int(&mut self, a: Vector) -> Vector {
        self.push(a).op().i32x4_trunc_sat_f32x4_s();
        self.keep(false)
    }
}
