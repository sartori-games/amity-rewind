# PS2: the vector units, compiled the same everywhere

## Why them

In a match between a Mac, a PC and a browser every processor of the PS2 runs on an interpreter, since LRPS2's recompilers
compute different machines on arm64 and x86-64. The vector units (VU0, VU1) were most of that machine's time: GTA Liberty
City Stories runs some 1,200 VU1 programs a frame, about 1.35 million pairs of instructions, most of them in three vertex
loops of 5, 5 and 14 pairs. So they have a compiler of our own, whose code computes what the interpreter computes, bit
for bit, on whatever it runs.

## The rule

Compiled or interpreted, a unit ends with the same registers, memory, flags, pipelines and clock. That is what lets
computers with a compiler play with one without (a processor Cranelift doesn't write for, a system that refuses new
executable memory), and what lets the two take turns within one program.

## Floats

IEEE single, rounded toward zero, denormals read and written as zero, never a fused multiply-add. The PS2 has no infinity
and no NaN: an operand with exponent 255 counts as the largest finite float of its sign. Of the MAC flags only zero and
sign are kept. It is the same rule for the interpreter (`pcsx2/VUvec.h`, patches/ps2/0030) and the compiler; wasm, which
only rounds to nearest and keeps denormals, gets there with a few more operations (`host/src/vu/wasm.rs`).

## How it fits together

- **The core offers, the helper compiles** (patches/ps2/0031, `pcsx2/VUcompiled.h`). The core stays C and knows nothing of
  code generation: at a game's loading it hands the frontend its registers, a description of any instruction and a few
  functions, by a private environment call. Before each stretch its interpreter asks the frontend to go on with the
  program, and steps the pairs left to it: code met for the first time, programs that write themselves, the last cycles
  before the unit must stop.
- **A plan before any code** (`host/src/vu/plan.rs`). A block's stalls and the moments its results land depend only on its
  instructions and on what was in flight when it started. The plan settles both, so that the written code has no
  pipelines: just constants. A block is known by its address, what was in flight, and the program's own words.
- **One front end** (`write.rs`), generic over what writes the operations (`emit.rs`): Cranelift for x86-64 and arm64
  (`native.rs`), a WebAssembly module put in the page's function table in a browser (`wasm.rs`).
- **Regions** (`run.rs`): a few blocks that lead to one another become one function, which goes round a loop without leaving.
- **States** hold nothing of it. Saving one first puts the pipelines in the only order that says what is in flight.

## Checking it

- `cargo test` runs random programs' code against the same operations carried out one by one, on the processor of the
  machine that tests.
- With the feature `vu-check` every stretch of a real game runs both ways, and the first difference stops the helper with
  the program's listing; `REWIND_VU_FUZZ=<programs>` does that with random programs instead (`check.rs`, `fuzz.rs`). In a
  browser's build too.
- `scripts/parity.sh` compares two builds, as for any core patch.

## What it gave

GTA LCS on an i9-14900K, the portable machine's mean frame over 200 frames of the game's heaviest scene and of a light one,
measured one after another on 2026-12-29. The console's own frame is 16.7 ms.

| | Heavy | Light |
|---|---|---|
| patches up to 0028 | 106 ms | 4.7 ms |
| 0029, 0030: the interpreters, by lanes | 24 ms | |
| 0031: compiled | 12 ms | 1.9 ms |
| compiled, in Node's wasm | 30 ms | 5.0 ms |

What is left of the thread is mostly the EE's interpreter.
