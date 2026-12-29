# PS2: the EE and the vector units, compiled the same everywhere

## Why

In a match between a Mac, a PC and a browser every processor of the PS2 runs on an interpreter, since LRPS2's recompilers
compute different machines on arm64 and x86-64. The vector units (VU0, VU1) were most of that machine's time: GTA Liberty
City Stories runs some 1,200 VU1 programs a frame, about 1.35 million pairs of instructions, most of them in three vertex
loops of 5, 5 and 14 pairs. With those compiled it was the EE, at some two million instructions a frame. So both have a
compiler of our own, whose code computes what the interpreter computes, bit for bit, on whatever it runs. The IOP, a
tenth of the EE's work, stays interpreted.

## The rule

Compiled or interpreted, a processor ends with the same registers, memory, flags, pipelines and clock. That is what lets
computers with a compiler play with one without (a processor Cranelift doesn't write for, a system that refuses new
executable memory), and what lets the two take turns within one program.

## How it fits together

- **The core offers, the helper compiles** (`pcsx2/VUcompiled.h`, patches/ps2/0031; `pcsx2/EEcompiled.h`, 0032). The core
  stays C and knows nothing of code generation: at a game's loading it hands the frontend its registers, a description of
  any instruction and a few functions, by a private environment call. Its interpreter then asks the frontend to go on
  with the program, and does what is left to it.
- **One front end for each** (`host/src/vu`, `host/src/ee`), generic over what writes the operations
  (`host/src/jit/emit.rs`): Cranelift for x86-64 and arm64 (`native.rs`), a WebAssembly module put in the page's function
  table in a browser (`wasm.rs`).
- **Regions**: blocks that lead to one another become one function, which goes round a loop without leaving.
- **On a computer the code is written by a thread of its own** (`queue.rs`), with care, while the interpreter goes on: a
  game never waits for it. When it comes doesn't matter to a match. A vector unit's is first written at once and quickly,
  since interpreting costs it far more. A browser's threads share no code, so there the thread that needs it writes it.
- **Memory for code** (`arena.rs`) comes in pieces of a few megabytes, so that functions share pages and stay near each
  other. A Mac's arm64 gives it as `MAP_JIT`, which an app under the hardened runtime needs the entitlement
  `com.apple.security.cs.allow-jit` for; without it the interpreters run everything.
- **States** hold nothing of it. Saving one first puts the vector units' pipelines in the only order that says what is in
  flight.

## The vector units

- **Floats** are IEEE single, rounded toward zero, denormals read and written as zero, never a fused multiply-add. The PS2
  has no infinity and no NaN: an operand with exponent 255 counts as the largest finite float of its sign. Of the MAC
  flags only zero and sign are kept. It is the same rule for the interpreter (`pcsx2/VUvec.h`, patches/ps2/0030) and the
  compiler; wasm, which only rounds to nearest and keeps denormals, gets there with a few more operations.
- **A plan before any code** (`vu/plan.rs`). A block's stalls and the moments its results land depend only on its
  instructions and on what was in flight when it started. The plan settles both, so that the written code has no
  pipelines: just constants. A block is known by its address, what was in flight, and the program's own words.
- Left to the interpreter: code met for the first time, programs that write themselves, the last cycles before the unit
  must stop.
- **VU0 runs 64 cycles ahead** of the EE (patches/ps2/0033): its programs are short and the EE looks at it all the time.

## The EE

- **A block checks its own words** as it starts, and leaves when they are no longer the ones it was made from: programs
  load over each other and nothing tells. The versions of an address are kept, so that going back to one costs a look.
- **Memory** is reached through the core's map of pages, as the interpreter does. Hardware, and an address that isn't
  aligned, go through the core's function; what raises an exception is left to the interpreter, at that instruction.
- **The clock** is moved where the interpreter moves it: at a branch taken. There the code leaves when events are due.
- **Functions go on with each other** by a table of slots, by address, without coming back (a tail call; a browser
  without them comes back).
- **A loop that only waits** for an event is told by its instructions, once, when it is written; the core then compares its
  registers round by round.
- Only what runs often is written: a place is interpreted 200 times first.
- **The FPU's sums, products and comparisons** are done in doubles, where they are exact whatever the processor's
  rounding, and cut to a float as the console cuts them: the same to the bit as `ps2float.c`, which still does zeros, the
  greatest exponent, results out of range and the products the console's multiplier gets wrong.
- **The 128-bit instructions** on lanes and bytes are written as vector operations (`ee/quad.rs`), and so are the moves to
  and from VU0's registers while it runs no program. While it does, the core's function has it catch up first.
- Left to the interpreter: exceptions, events, the instructions that change how memory looks, and the first runs. Calls to
  the core's functions, in the middle of a block: divisions and roots, the 128-bit multiplications and divisions, the
  unaligned loads and stores, VU0's macro instructions, CACHE and COP0. SYSCALL and ERET are calls that end a block.

## The IOP

It stays interpreted, in one loop that runs to the next branch (patches/ps2/0037) where it had been a call for every
instruction.

## Checking it

- `cargo test` runs random programs' code against the same operations carried out one by one, on the processor of the
  machine that tests.
- With the feature `vu-check` every stretch and every block of a real game runs both ways, and the first difference stops
  the helper with the program's listing; `REWIND_VU_FUZZ=<unit>:<programs>` does that with random vector programs instead
  (`check.rs`, `fuzz.rs`). In a browser's build too. On 2026-12-29 the checking build itself came to stand still on GTA's
  opening video, where the game polls D3_CHCR (0x1000b000) for a transfer from the IPU that never ends, and mostly on its heavy
  scene; the light one runs through. The cause isn't known; the plain build runs all three.
- With the same feature, `REWIND_EE_FUZZ=<rounds>` runs that many random instructions of the EE's that only touch
  registers, compiled and by the core's own function (`ee/fuzz.rs`).
- `scripts/parity.sh` compares two builds, as for any core patch.

## What it gave

GTA LCS on an i9-14900K, the portable machine's mean frame over the game's heaviest scene and a light one, on 2026-12-29.
The console's own frame is 16.7 ms. The last two rows were measured on a busier computer than the others, whose 12 and
30 ms were 18.6 and 36 there.

| | Heavy | Light |
|---|---|---|
| patches up to 0028 | 106 ms | 4.7 ms |
| 0029, 0030: the interpreters, by lanes | 24 ms | |
| 0031: the vector units compiled | 12 ms | 1.9 ms |
| the same in Node's wasm | 30 ms | 5.0 ms |
| 0032, 0033: the EE too | 13.1 ms | |
| the same in Node's wasm | 30.0 ms | |

On the quieter computer, the heavy frame: 0032 and 0033 took it from 11.1 to 6.7 ms (Node: 27 to 21), and telling the GS
thread by the batch (0034) to 6.2 (19.5). Asking once for each block, and room for 60,000 of them, took the mean of the
first 25 seconds of play from 10.1 to 6.8 ms: the code met first is there in half a second, and is not thrown away.

The 128-bit instructions, the float conversions and VU0's registers came after 0037. The mean of 200 frames, each at its best of four
rounds taken in turns on a busy computer, in the game's opening video, its heavy scene and a light one: 9.05 to 8.36 ms, 6.98 to
6.83 and 1.33 to 1.27. In Node the heavy scene went from 21.1 to 19.0.

## VU1 on a thread of its own

VU1 only writes to the GS and hands the EE next to nothing, so it runs beside the EE (LRPS2's MTVU). What little it hands
over used to arrive when the worker was done, which no two computers agree on, so matches went without the thread. Since
patches/ps2/0036 every program leaves its results (GS SIGNAL, FINISH and LABEL, the T and D bits) in a ring, and the EE
takes them at a moment the console alone decides:

- when the game looks: a read or a write of the GS's CSR, SIGLBLID or IMR, or of FBRST;
- by an event, if one of them may interrupt: 65,536 cycles after the program starts for a game whose VU1 has interrupted
  within its last 65,536 programs, a quarter of a frame for the many that never do;
- when 1,024 wait: the older half.

If the worker is not done by then the EE waits for it. A state holds the results not taken, so a computer that joins goes
on as the others do. Each unit has a compiler of its own (`COMPILERS` in `run.rs`), since each runs on one thread.

Every machine other computers share has the thread, whatever its processor (`pcsx2_mtvu` "always"): a program that
ends "at once" for one and is waited for by another would be two machines.

With VU1 gone from the EE's thread, a browser waited for its rasterizer, so there it has up to four threads
(`ps2_thread_options`). GTA's heaviest frame, 0035 against 0036 on a quiet i9-14900K: 6.35 to 5.5 ms, and 26.7 to 16.0 ms in
Node's wasm.
