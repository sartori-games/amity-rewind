# PS2: a VU1 recompiler that computes what the interpreter computes

## Why VU1 first

With every processor on its interpreter (`pcsx2_portable_cpu`) and idle loops skipped, a Mac and a
PC run the PS2 in step. In GTA Liberty City Stories' gameplay a frame takes about 50 ms on an
M-series Mac. A profile of the emulated CPU's thread:

| Where | Share of the thread |
|---|---|
| VU1 micro programs (`interp_vu1_execute`, called by VIF1's `MSCAL`) | ~77 % |
| the EE, the IOP, DMA and the rest | ~23 % |

The GS's software rasterizer runs on its own threads and mostly waits. VU1 transforms the vertices;
its interpreter decodes every instruction, keeps the FMAC/IALU pipelines and stalls one instruction
at a time, and computes every float through the bit-exact `ps2float` model. A VU1 ten times faster
puts that frame near 16 ms.

## The rule

The recompiler is correct when `scripts/parity.sh` reports it identical to the interpreter, on
arm64 and x86-64, over long sessions of real games. Faster is not enough: a lockstep match needs
every machine to land on the same RAM, VU memory and cycle count.

## Where VU1's time goes, per instruction

`ps2float`'s multiply is already an integer product plus a few bit operations (and, since
patches/ps2/0009, skips its Booth tree 127 times in 128); it shows up because it is called once per
vector component, through a function, with the MAC and status flags updated after each, then the
pipelines walked and the next pair decoded. The cost is the interpreter's shape, not the arithmetic:
a recompiled block that inlines the four components, keeps flags in registers and has its stalls
resolved ahead of time removes most of it, whichever float model it computes.

## What GTA LCS runs on VU1

The lab's VU1 trace over gameplay: about 1,200 programs a frame, almost all one program (start
0x0030) of ~1,400 instruction pairs a run, about 1.35 million pairs a frame. Its time goes to three
vertex loops of 5, 5 and 14 pairs (0x1160, 0x2810, 0x0a68 in its micro memory): small blocks run
millions of times, the case a recompiler serves best (28 ns a pair interpreted; a compiled pair
should cost a few).

## Floats: portable, not bit-exact to the PS2

The interpreter computes every VU float through `ps2float`, a bit-exact model of the PS2's
multiplier and adder: portable, but it alone is about a third of VU1's time, so even a recompiler
with everything else resolved would leave GTA LCS near 40 fps. Rewind's goal is the PC's
performance with every peer in step, not the PS2's last bit, so the recompiler defines its own
float semantics once, for both architectures:

- IEEE single-precision operations on the host's FPU, never fused (no FMA the program didn't write);
- the microVU clamp: the PS2 has no infinity or NaN, so results are clamped to ±max float;
- NaNs canonicalised before they are stored (x86-64 makes a negative default NaN, arm64 a positive one);
- denormals flushed to zero on input and output, the PS2's rule, set the same way on both FPUs;
- the MAC, status and clip flags computed from those results.

The interpreter stays the reference for everything else (cycles, pipelines, flags' timing, memory);
the lab compares the recompiler against an interpreter switched to the same float semantics.

## Design

- **One front end, defined once.** A VU micro program (16 KiB of code, VU1 memory) is decoded
  into blocks. For each instruction pair (upper and lower op) the front end emits a small IR with
  the exact semantics the interpreter has: the `ps2float` operations as calls or inlined integer
  code, the MAC, status and clip flag updates, Q and P with their latencies, the branch delay slot
  and the E-bit.
- **Pipelines resolved statically.** The interpreter's FMAC/IALU queues only depend on the
  instruction sequence and the queue state at block entry. A block is compiled for its entry state
  (as microVU does with `lpState`), so stalls and cycle counts become constants of the block.
- **Cranelift back ends** for x86-64 and arm64 from the same IR (the host is Rust; the core calls
  it through a function pointer the frontend registers, falling back to the interpreter for what
  the recompiler doesn't cover yet).
- **Cache.** Compiled blocks are keyed by a hash of the micro program and the entry state; the
  machine's state never includes them, so a loaded state behaves as a fresh one.

## Steps

1. A hook in the core: VU1 execution goes through a frontend-registered executor (patch), with the
   interpreter as the default and the reference. A lab switch runs both and compares VU registers,
   flags, memory and cycle after every program, naming the first instruction that differs.
2. Pre-decoded programs in C (no JIT yet): decode once per micro program upload, dispatch through
   a table with the pipeline analysis precomputed. Portable and exact; measures how much of the
   cost was decoding and bookkeeping.
3. Cranelift: the same blocks compiled to native code, instruction family by family (moves and
   integer ops, loads and stores, FMAC, flags, Q/P, branches), each family landing only when the
   lab's comparison and `parity.sh` agree.
4. Then the EE, the same way.
