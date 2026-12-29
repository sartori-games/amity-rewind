//! `Emit` in the browser's code: a wasm module of one function for each region, compiled at once by the browser and put in
//! the table of the thread that runs it (wasm.js). wasm rounds to nearest and keeps denormals, so a float
//! operation here is several, as in the core's VUvec.h, whose results these are to the bit.

use std::mem::offset_of;

use wasm_encoder::{
    BlockType, CodeSection, EntityType, ExportKind, ExportSection, FunctionSection, ImportSection, InstructionSink, MemArg, MemArgTarget, MemoryType, Module, RefType, TableType, TypeSection, ValType,
};

use super::emit::{ClampedOp, Emit, FloatOp, IntOp, LaneOp, Lanes, LongOp, LongTest, Pointer, POINTERS, ShiftOp, Start, Target, VecOp};
use super::{Care, Slot};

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
/// `log2` of the bytes of a page and of an entry of the map of pages.
const PAGE_SHIFT: i32 = 12;
const ENTRY_SHIFT: i32 = 2;
/// `log2` of the alignment of the numbers in a `Slot`.
const WORD_ALIGN: u32 = 2;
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
    /// Whether a function can go on with another in its stead: 1 or 0.
    fn rewind_wasm_has_tail_calls() -> u32;
}

/// A function of the written code, with its `emit::Pointer`s and its number; answers with an `emit::Target::Exit`'s.
#[repr(transparent)]
#[derive(Clone, Copy)]
pub struct Code(unsafe extern "C" fn(*mut u8, *mut u8, *mut u8, *mut u8, u64) -> u32);

impl Code {
    /// # Safety
    /// The `Backend` that wrote it is alive, on this thread, and it takes these.
    pub unsafe fn run(self, pointers: [*mut u8; POINTERS], number: u64) -> u32 {
        let [a, b, c, d] = pointers;
        // SAFETY: the caller's.
        unsafe { (self.0)(a, b, c, d, number) }
    }
}

/// Holds the functions written so far, which go with it.
pub struct Backend {
    places: Vec<usize>,
    tail_calls: bool,
}

impl Backend {
    /// The browser takes what care it wants, more with what runs often.
    pub fn new(_care: Care) -> Option<Backend> {
        // SAFETY: only asks.
        Some(Backend { places: Vec::new(), tail_calls: unsafe { rewind_wasm_has_tail_calls() } != 0 })
    }

    /// Writes a function of `blocks` blocks with `body`. None when the browser refuses it.
    pub fn write(&mut self, blocks: usize, start: Start, body: impl FnOnce(&mut Writer)) -> Option<Code> {
        let mut writer = Writer::start(blocks, start, self.tail_calls);
        body(&mut writer);
        let module = writer.finish();
        // SAFETY: the bytes are read before it returns.
        let place = unsafe { rewind_wasm_install(module.as_ptr(), module.len()) };
        if place == 0 {
            return None;
        }
        self.places.push(place);
        // SAFETY: on wasm a function pointer is a place in the table, and this one was just filled with `Code`'s type.
        Some(Code(unsafe { std::mem::transmute::<usize, unsafe extern "C" fn(*mut u8, *mut u8, *mut u8, *mut u8, u64) -> u32>(place) }))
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
pub enum Long {
    Known(u64),
    Local(u32),
}

/// An address: known now, or in a local.
#[derive(Clone, Copy)]
pub enum Place {
    Known(usize),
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
    /// Of the arms being written, the local for what they give.
    joins: Vec<u32>,
    tail_calls: bool,
}

fn at(offset: usize, align: u32) -> MemArg { MemArg { offset: offset as u64, align, target: MemArgTarget::Memory(0), ordering: None } }

fn lanes_of(v: [u32; 4]) -> i128 { v.iter().rev().fold(0u128, |all, lane| all << 32 | u128::from(*lane)) as i128 }

impl Writer {
    fn start(blocks: usize, start: Start, tail_calls: bool) -> Writer {
        let mut w = Writer { code: Vec::new(), locals: vec![ValType::I32], blocks, index: 0, joins: Vec::new(), tail_calls };
        if start == Start::Number {
            w.op().local_get(POINTERS as u32).i32_wrap_i64().local_set(NEXT);
        }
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

    fn keep_long(&mut self) -> Long {
        let index = self.local(ValType::I64);
        self.op().local_set(index);
        Long::Local(index)
    }

    fn push_long(&mut self, value: Long) -> &mut Self {
        match value {
            Long::Known(value) => self.op().i64_const(value as i64),
            Long::Local(index) => self.op().local_get(index),
        };
        self
    }

    fn keep_place(&mut self) -> Place {
        let index = self.local(ValType::I32);
        self.op().local_set(index);
        Place::Local(index)
    }

    /// Pushes what `at` bytes from `place` is reached with, and gives its offset.
    fn push_place(&mut self, place: Place, offset: usize, align: u32) -> MemArg {
        match place {
            Place::Known(address) => {
                self.op().i32_const(0);
                at(address + offset, align)
            }
            Place::Local(index) => {
                self.op().local_get(index);
                at(offset, align)
            }
        }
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

    fn push_address(&mut self, place: Place) -> &mut Self {
        match place {
            Place::Known(address) => self.op().i32_const(address as i32),
            Place::Local(index) => self.op().local_get(index),
        };
        self
    }

    /// What the arm being written gives.
    fn give(&mut self, value: Option<Long>) {
        if let (Some(value), Some(given)) = (value, self.joins.last().copied()) {
            self.push_long(value).op().local_set(given);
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
        self.bytes(a, b, std::array::from_fn(|i| words[i / 4] * 4 + (i % 4) as u8))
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
    type Long = Long;
    type Ptr = Place;

    fn start_block(&mut self, index: usize) {
        if index > 0 {
            // The last block's own loop, then the block this one starts after.
            self.op().end().end();
        }
        self.index = index;
        self.op().loop_(BlockType::Empty);
    }

    fn leave_when(&mut self, when: Int, exit: u32) {
        self.push_int(when).op().if_(BlockType::Empty).i32_const(exit as i32).return_().end();
    }

    fn split(&mut self, rare: Int) {
        let given = self.local(ValType::I64);
        self.joins.push(given);
        self.push_int(rare).op().if_(BlockType::Empty);
    }

    fn usually(&mut self, rare: Option<Long>) {
        self.give(rare);
        self.op().else_();
    }

    fn join(&mut self, usual: Option<Long>) -> Option<Long> {
        self.give(usual);
        self.op().end();
        let given = self.joins.pop().expect("after a split");
        usual.map(|_| Long::Local(given))
    }

    fn go(&mut self, to: Target) { self.go_from(to, self.joins.len() as u32) }

    fn go_through(&mut self, slot: Place, key: Int, exit: u32) {
        if !self.tail_calls {
            return self.go(Target::Exit(exit));
        }
        let at = self.push_place(slot, offset_of!(Slot, key), WORD_ALIGN);
        self.op().i32_load(at);
        self.push_int(key).op().i32_ne().if_(BlockType::Empty).i32_const(exit as i32).return_().end();
        for pointer in 0..POINTERS as u32 {
            self.op().local_get(pointer);
        }
        let at = self.push_place(slot, offset_of!(Slot, number), WORD_ALIGN);
        self.op().i64_load32_u(at);
        let at = self.push_place(slot, offset_of!(Slot, code), WORD_ALIGN);
        self.op().i32_load(at).return_call_indirect(0, TYPE_CODE);
    }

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

    fn pointer(&mut self, of: Pointer) -> Place { Place::Local(of.0 as u32) }
    fn number(&mut self) -> Long { Long::Local(POINTERS as u32) }
    fn fixed(&mut self, address: usize) -> Place { Place::Known(address) }
    fn near(&mut self, _of: Pointer, _base: usize, address: usize) -> Place { self.fixed(address) }

    fn offset(&mut self, from: Place, bytes: Int) -> Place {
        self.push_address(from).push_int(bytes).op().i32_add();
        self.keep_place()
    }

    fn choose(&mut self, when: Int, then: Place, otherwise: Place) -> Place {
        self.push_address(then).push_address(otherwise).push_int(when).op().select();
        self.keep_place()
    }

    fn through(&mut self, map: Place, address: Int) -> Place {
        self.push_address(map).push_int(address).op().i32_const(PAGE_SHIFT).i32_shr_u().i32_const(ENTRY_SHIFT).i32_shl().i32_add().i32_load(at(0, 2));
        self.push_int(address).op().i32_add();
        self.keep_place()
    }

    fn is_nowhere(&mut self, place: Place) -> Int {
        self.push_address(place).op().i32_const(31).i32_shr_u();
        self.keep_int()
    }

    fn load(&mut self, from: Place, offset: usize) -> Vector {
        let at = self.push_place(from, offset, 4);
        self.op().v128_load(at);
        self.keep(false)
    }

    fn store(&mut self, to: Place, offset: usize, value: Vector) {
        let at = self.push_place(to, offset, 4);
        self.push(value).op().v128_store(at);
    }

    fn load_words(&mut self, from: Place, offset: usize) -> Vector {
        let at = self.push_place(from, offset, 2);
        self.op().v128_load(at);
        self.keep(false)
    }

    fn load_long(&mut self, from: Place, offset: usize) -> Long {
        let at = self.push_place(from, offset, 3);
        self.op().i64_load(at);
        self.keep_long()
    }

    fn store_long(&mut self, to: Place, offset: usize, value: Long) {
        let at = self.push_place(to, offset, 3);
        self.push_long(value).op().i64_store(at);
    }

    fn load_word(&mut self, from: Place, offset: usize) -> Int {
        let at = self.push_place(from, offset, 2);
        self.op().i32_load(at);
        self.keep_int()
    }

    fn store_word(&mut self, to: Place, offset: usize, value: Int) {
        let at = self.push_place(to, offset, 2);
        self.push_int(value).op().i32_store(at);
    }

    fn load_half(&mut self, from: Place, offset: usize) -> Int {
        let at = self.push_place(from, offset, 1);
        self.op().i32_load16_u(at);
        self.keep_int()
    }

    fn store_half(&mut self, to: Place, offset: usize, value: Int) {
        let at = self.push_place(to, offset, 1);
        self.push_int(value).op().i32_store16(at);
    }

    fn load_byte(&mut self, from: Place, offset: usize) -> Int {
        let at = self.push_place(from, offset, 0);
        self.op().i32_load8_u(at);
        self.keep_int()
    }

    fn store_byte(&mut self, to: Place, offset: usize, value: Int) {
        let at = self.push_place(to, offset, 0);
        self.push_int(value).op().i32_store8(at);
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
            IntOp::Shr => self.op().i32_shr_u(),
            IntOp::Sar => self.op().i32_shr_s(),
            IntOp::Equal => self.op().i32_eq(),
            IntOp::NotEqual => self.op().i32_ne(),
            IntOp::Less => self.op().i32_lt_s(),
        };
        self.keep_int()
    }

    fn long(&mut self, value: u64) -> Long { Long::Known(value) }

    fn long_op(&mut self, op: LongOp, a: Long, b: Long) -> Long {
        if matches!(op, LongOp::AddDoubles | LongOp::MulDoubles) {
            self.push_long(a).op().f64_reinterpret_i64();
            self.push_long(b).op().f64_reinterpret_i64();
        } else {
            self.push_long(a).push_long(b);
        }
        match op {
            LongOp::Add => self.op().i64_add(),
            LongOp::Sub => self.op().i64_sub(),
            LongOp::And => self.op().i64_and(),
            LongOp::Or => self.op().i64_or(),
            LongOp::Xor => self.op().i64_xor(),
            LongOp::Shl => self.op().i64_shl(),
            LongOp::Shr => self.op().i64_shr_u(),
            LongOp::Sar => self.op().i64_shr_s(),
            LongOp::Mul => self.op().i64_mul(),
            LongOp::AddDoubles => self.op().f64_add().i64_reinterpret_f64(),
            LongOp::MulDoubles => self.op().f64_mul().i64_reinterpret_f64(),
        };
        self.keep_long()
    }

    fn long_test(&mut self, test: LongTest, a: Long, b: Long) -> Int {
        self.push_long(a).push_long(b);
        match test {
            LongTest::Equal => self.op().i64_eq(),
            LongTest::NotEqual => self.op().i64_ne(),
            LongTest::Less => self.op().i64_lt_s(),
            LongTest::AtLeast => self.op().i64_ge_s(),
            LongTest::LessUnsigned => self.op().i64_lt_u(),
            LongTest::AtLeastUnsigned => self.op().i64_ge_u(),
        };
        self.keep_int()
    }

    fn long_pick(&mut self, when: Int, a: Long, b: Long) -> Long {
        self.push_long(a).push_long(b).push_int(when).op().select();
        self.keep_long()
    }

    fn low(&mut self, of: Long) -> Int {
        self.push_long(of).op().i32_wrap_i64();
        self.keep_int()
    }

    fn widen(&mut self, value: Int, signed: bool) -> Long {
        self.push_int(value);
        if signed {
            self.op().i64_extend_i32_s();
        } else {
            self.op().i64_extend_i32_u();
        }
        self.keep_long()
    }

    fn float_to_double(&mut self, word: Int) -> Long {
        self.push_int(word).op().f32_reinterpret_i32().f64_promote_f32().i64_reinterpret_f64();
        self.keep_long()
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
        };
        self.keep(false)
    }

    fn lane_op(&mut self, op: LaneOp, lanes: Lanes, a: Vector, b: Vector) -> Vector {
        self.push(a).push(b);
        match (op, lanes) {
            (LaneOp::Add, Lanes::Bytes) => self.op().i8x16_add(),
            (LaneOp::Add, Lanes::Halves) => self.op().i16x8_add(),
            (LaneOp::Add, Lanes::Words) => self.op().i32x4_add(),
            (LaneOp::Sub, Lanes::Bytes) => self.op().i8x16_sub(),
            (LaneOp::Sub, Lanes::Halves) => self.op().i16x8_sub(),
            (LaneOp::Sub, Lanes::Words) => self.op().i32x4_sub(),
            (LaneOp::Equal, Lanes::Bytes) => self.op().i8x16_eq(),
            (LaneOp::Equal, Lanes::Halves) => self.op().i16x8_eq(),
            (LaneOp::Equal, Lanes::Words) => self.op().i32x4_eq(),
            (LaneOp::Greater, Lanes::Bytes) => self.op().i8x16_gt_s(),
            (LaneOp::Greater, Lanes::Halves) => self.op().i16x8_gt_s(),
            (LaneOp::Greater, Lanes::Words) => self.op().i32x4_gt_s(),
            (LaneOp::Min, Lanes::Bytes) => self.op().i8x16_min_s(),
            (LaneOp::Min, Lanes::Halves) => self.op().i16x8_min_s(),
            (LaneOp::Min, Lanes::Words) => self.op().i32x4_min_s(),
            (LaneOp::Max, Lanes::Bytes) => self.op().i8x16_max_s(),
            (LaneOp::Max, Lanes::Halves) => self.op().i16x8_max_s(),
            (LaneOp::Max, Lanes::Words) => self.op().i32x4_max_s(),
            (LaneOp::MinUnsigned, Lanes::Bytes) => self.op().i8x16_min_u(),
            (LaneOp::MinUnsigned, Lanes::Halves) => self.op().i16x8_min_u(),
            (LaneOp::MinUnsigned, Lanes::Words) => self.op().i32x4_min_u(),
        };
        self.keep(false)
    }

    fn clamped(&mut self, op: ClampedOp, bytes: bool, a: Vector, b: Vector) -> Vector {
        self.push(a).push(b);
        match (op, bytes) {
            (ClampedOp::Add, true) => self.op().i8x16_add_sat_s(),
            (ClampedOp::Add, false) => self.op().i16x8_add_sat_s(),
            (ClampedOp::Sub, true) => self.op().i8x16_sub_sat_s(),
            (ClampedOp::Sub, false) => self.op().i16x8_sub_sat_s(),
            (ClampedOp::AddUnsigned, true) => self.op().i8x16_add_sat_u(),
            (ClampedOp::AddUnsigned, false) => self.op().i16x8_add_sat_u(),
            (ClampedOp::SubUnsigned, true) => self.op().i8x16_sub_sat_u(),
            (ClampedOp::SubUnsigned, false) => self.op().i16x8_sub_sat_u(),
        };
        self.keep(false)
    }

    fn shifted(&mut self, op: ShiftOp, halves: bool, a: Vector, by: u32) -> Vector {
        self.push(a).op().i32_const(by as i32);
        match (op, halves) {
            (ShiftOp::Left, true) => self.op().i16x8_shl(),
            (ShiftOp::Left, false) => self.op().i32x4_shl(),
            (ShiftOp::Right, true) => self.op().i16x8_shr_u(),
            (ShiftOp::Right, false) => self.op().i32x4_shr_u(),
            (ShiftOp::RightSigned, true) => self.op().i16x8_shr_s(),
            (ShiftOp::RightSigned, false) => self.op().i32x4_shr_s(),
        };
        self.keep(false)
    }

    fn bytes(&mut self, a: Vector, b: Vector, order: [u8; 16]) -> Vector {
        self.push(a).push(b).op().i8x16_shuffle(order);
        self.keep(false)
    }

    fn signs(&mut self, of: Vector) -> Vector {
        self.push(of).op().i32_const(31).i32x4_shr_s();
        self.keep(false)
    }

    fn any(&mut self, of: Vector) -> Int {
        self.push(of).op().v128_any_true();
        self.keep_int()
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
