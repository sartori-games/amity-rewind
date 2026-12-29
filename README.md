# Rewind

The console emulator behind Rewind, an [Amity](https://playamity.com) Arcade game: play the discs you own
with friends in an Amity call, each of you on your own machine, as if you shared one console.

Rewind ships no BIOS and no games. Each player points it at their own BIOS dump and their own disc
image; peers compare a hash of the disc to know they hold the same game, and the disc itself never
leaves the machine.

## How it works

- **`rewind-host`** (Rust, `host/`) is a small libretro frontend that runs one console in its own
  process, started by the Amity desktop app for its game window. They talk over a loopback WebSocket
  (`host/src/wire.rs`): pads in, pictures and netplay packets out. Sound goes straight to the
  system's output device.
- **Online play**: every player runs the same console on the same disc, and only pads travel
  (through the Amity call's data channel), run by [GGRS](https://github.com/gschup/ggrs).
  - The PS1 uses **rollback**: GGRS predicts late input and replays when it was wrong; peers
    compare state checksums twice a second.
  - The PS2 uses **lockstep**: its state is about 50 MB, too big to save every frame, so each
    frame waits for every pad, and an input delay of the one-way trip and a frame keeps it at full
    speed; peers compare a hash of the
    console's RAM every two seconds.
  - Either way, peers that ever disagree restart from the host's machine.
- **Consoles** plug in as one entry in `host/src/consoles.rs`, each core pinned to one commit and
  patched (`patches/`):
  - PlayStation: [PCSX-ReARMed](https://github.com/libretro/pcsx_rearmed), patched so a saved
    state replays identically on every machine.
  - PlayStation 2: [LRPS2](https://github.com/libretro/ps2) with its software renderer, native on
    every machine. Patched to hand the memory card to the frontend, to boot with the clock the
    match's host picks, and to run every processor on its interpreter when a match needs it: LRPS2's
    arm64 and x86-64 recompilers compute different machines, its interpreters the same one. So there are three
    kinds of machine (`consoles.rs` `Kind`):
    - `portable`, the interpreters, and compilers of our own for the EE and the vector units that compute what theirs do
      (`docs/ps2-compilers.md`): any computers in one match;
    - `native`, the recompilers: a match between computers of one instruction set (the `cpu` of the helper's `hello`),
      several times as fast. A running console moves between these two with the state a match starts from (`play { kind }`);
    - `solo`: nobody has to compute it, so it adds a thread for VU1 and the GPU's renderer, and the helper refuses to take
      it online.
- **The helper runs as the game in front** (`host/src/priority.rs`): the desktop starts it without a
  window, which macOS and Windows read as background work. It asks for the user-interactive QoS on
  macOS (the core's threads inherit it, patches/ps2/0014) and opts out of power throttling (EcoQoS)
  on Windows.
- **The macOS PS2 core is built with LTO** (`scripts/build-core.sh`, patches/ps2/0016): fewer instructions
  per frame on both machines, the same machine bit for bit. GCC's builds (Windows, Linux) stay without it.

- **A solo PS2 is measured as it is played** (`rewind-host pace`): back-to-back frames from a saved state, with the
  silence a sound queue would have had. GTA Liberty City Stories on an M5, driving through the woods (its heaviest
  scene) and on foot: 28 and 53 fps in v0.3.0, 70 and 175 with patches/ps2/0017 to 0022. 0017 put the EE back on its
  recompiler, 0018 and 0019 stopped texture uploads waiting for the draws in flight, 0021 generates the arm64
  scanline code. 0017 also changes the portable machine (a v0.3.0 peer differs from the frame the game starts), so a
  helper with it only plays online with its own kind; the others leave it identical.
- **The sound stretches before it breaks** (`host/src/stretch.rs`): when frames come late the queue is played slower
  at the same pitch, down to half speed, and a stall longer than the queue fades out instead of clicking.

## Build

```bash
cargo build --release --manifest-path host/Cargo.toml
scripts/build-core.sh ps1          # the core, next to the binary
scripts/build-core.sh ps2          # needs CMake
scripts/build-all.sh               # every platform's package, from one Mac (Docker for Linux)
```

A Mac's package also carries MoltenVK (`scripts/moltenvk.sh`), which the PS2 core draws through. `rewind-host gpu` names
the GPU found, there as anywhere, and fails where only the processor can draw.

## Check

```bash
cargo test --manifest-path host/Cargo.toml
host/target/release/rewind-host bench --console ps1 --bios <your bios> --disc <your disc> --players 4
node tools/netplay-sim.mjs --bios <your bios> --disc <your disc> --players 4 --latency-ms 40 --loss 0.02
node tools/netplay-sim.mjs --console ps2 --bios <your bios> --disc <your disc> --input-delay 6
```

`bench` measures a frame, a replayed frame, a save and a load, and fails if replaying from a state
ever lands somewhere else, if a console that just started doesn't go on from that state as the one that saved it did
(somebody joining a match under way), or if a machine that guesses every pad wrong for twenty seconds and corrects itself is not
the one that heard them in time. It also fails if a replayed frame is heard, and if running ahead (`host/src/ahead.rs`: a
console alone may show its picture a frame or two early, and the game answers a button sooner) changes the game or shows
a picture that isn't the later one, or if a cheat code doesn't reach the console's memory or outlives its end
(`host/src/cheats.rs`: a console alone runs the codes its player types, checked first). `netplay-sim` plays a match between local processes over a simulated
network and fails on any desync. A homebrew program (a PS-EXE) works as the disc. `bench` and `trace` take
`--machine native` or `solo` to run that kind of machine instead of the portable one.

On an Apple M-series machine a PS1 frame takes about 1.1 ms (interpreter), a save or load about
0.07 ms, a state 4.3 MB: a rollback of 8 frames fits inside one 60 Hz frame.

## In the browser

The same `rewind-host`, compiled to WebAssembly, runs in a Worker of a browser's game window. It is the
same code down to the core: PCSX-ReARMed at the same commit with the same patches, the same session
(`host/src/host.rs`) and the same GGRS (vendored for the emscripten target, `host/vendor/ggrs/REWIND.md`).
Only the edges differ: the desktop's helper talks over a loopback WebSocket and plays its own sound
(`server.rs`, `audio.rs`); the browser's build hands its messages and sound to the Worker (`web.rs`).
A browser and a desktop therefore play the same match, peer to peer.

```bash
brew install emscripten && rustup target add wasm32-unknown-emscripten
scripts/build-web.sh ps1                  # dist/web-ps1/{worker,node}
scripts/parity.sh <desktop build> dist/web-ps1/node --console ps1 --bios <your bios> --disc <your disc> --frames 3600 --hash state
node tools/netplay-sim.mjs --bios <your bios> --disc <your disc> --players 4 --web-seats 2 --web dist/web-ps1/node
```

`--hash state` compares the whole machine every frame (video memory, sound chip and coprocessors as
well as RAM), and `--from`/`--dump-at` resume one build from the other's state: a browser joining a
desktop's match mid-way loads the desktop's state. `--web-seats` seats the browser's build in a match
against desktop helpers, the way a game window's Worker drives it (`tools/web-peer.mjs`).

Measured on an Apple M5 (2026-12-14), four homebrew programs (PeterLemon/PSX: PSXNICCC, Cube, an MDEC
and a GPU test), 4 players: the desktop's arm64 build and the browser's build identical for 3600
frames, the state dumped at frame 1800 equal byte for byte and resumed across in both directions for
1800 more; online, 2 desktops and 2 browsers at 60±20 ms and 3 % loss, no desync. A PS1 frame takes
about 3.9 ms in the browser's build (1.3 ms native).

Since then (2026-12-21, same machine, PSXNICCC, 4 players) the browser's core is built at -O3 with LTO and
`patches/pcsx_rearmed/0002` stops the interpreter scanning every pending event after each branch while none
is due: a browser's frame went from 2.6 to 2.2 ms, a desktop's from 1.14 to 1.02 ms. The patch keeps its
bookkeeping out of the saved state, so states stay byte for byte those of v0.2.0's helper: the five
homebrew programs identical to it for 3600 frames (RAM every frame, the whole state at the end), and 2
v0.2.0 desktops with 2 patched browsers at 60±20 ms and 3 % loss, no desync.

Then (2026-12-28, i9-14900K, Jackie Chan Stuntmaster, 4 players) `0005` runs the commonest instructions in the
interpreter's loop instead of through its tables, and a match hashes only the states its peers compare: a browser's frame
went from 6.0 to 4.7 ms. A machine that still can't replay in time reads its peers' packets every second or third frame
and corrects several guesses at once (`steps_to_hold` in `host/src/netplay.rs`). Two browsers against two desktops, every
pad mashed 20 times a second at 60±20 ms and 3 % loss: from 48 to 56 fps, as the desktops; both on one core, from 36 to 51.
The whole state stayed the same for 7200 frames of the game and 900 of each program of
[ps1-tests](https://github.com/JaCzekanski/ps1-tests), which also showed a Windows and a browser disagreeing on a copy
within the video memory that overlaps itself: `0006`. Run them after any change to the core; `trace` takes each as a disc.

## The PS2 determinism lab

Every PS2 in a match must compute the same machine. Computers of one instruction set do on the recompilers: 200 frames
of GTA LCS driving, the whole state hashed at each, came out the same on Windows and Linux, on an i9-14900K and on
Nehalem (no AVX) and EPYC processors under qemu, on a console that had just booted and on one that had played for a
while. Two Macs weren't compared yet; peers compare their RAM as they play, and the window moves a match that falls out
of step to the interpreters. A Mac's arm64 and a PC's x86-64 only agree on the interpreters, so a match with both runs
every processor on them (`pcsx2_portable_cpu`), with idle loops skipped to the next event, the same way everywhere
(patches/ps2/0007: GTA Liberty City Stories went from 18 to under 4 ms a frame on an M-series Mac). Each core patch is checked by running the same scripted session on two
builds and comparing a hash of the console's RAM every frame:

```bash
REWIND_LAB=1 scripts/build-core.sh ps2 darwin-arm64 lab/arm   # plus rewind-host for that target
REWIND_LAB=1 scripts/build-core.sh ps2 darwin-x64 lab/x86     # Rosetta runs this side; only the test uses it
scripts/parity.sh lab/arm lab/x86 --console ps2 --bios <your bios> --disc <your disc> --frames 3600
```

`rewind-host trace` is the session both sides run: `--dump-at N --dump-ram <file>` writes the RAM at
frame N to diff bytes, `--dump <file>` the whole state, and `--from <state> --start <frame>` resumes
from another machine's state, the way a peer joins a match (`--warm N` after playing N frames of its own, `--warm-as
<machine>` on another kind, as a host does). `--shots <dir> --shot-every N` saves a picture
every N frames (PPM), to see where the scripted pads took the game. A lab build (`REWIND_LAB=1`) also reads:

- `REWIND_PS2_INTERP=ee,iop,vu0,vu1`: those units on their interpreters, the rest recompiled, to
  find which recompiler two machines disagree in;
- `REWIND_PS2_CYCLES`: the EE and IOP clocks at every frame;
- `REWIND_PS2_IOPTRACE`: every interpreted IOP instruction with both clocks;
- `REWIND_PS2_WATCH=<hex address>`: every EE store to that address, with its PC and clock.
- `REWIND_PS2_PCSAMPLE`: every 65536th EE instruction's address and word, to see where a game
  spends its time (`sort | uniq -c`).
- `REWIND_PS2_VU1TRACE`: each VU1 program's start, length, clock and a hash of the VU's state when
  it ends, to name the first program two engines disagree on;
- `REWIND_PS2_VU1PC`: every 1024th VU1 instruction pair's address and words.

A recompiler joins the portable machine once `parity.sh` reports it identical to the interpreter on every architecture
over long sessions of real games. The vector units' (`docs/ps2-compilers.md`) took GTA LCS's heaviest scene from 106 to
12 ms a frame on an i9-14900K, and to 30 in a browser's build, where the console takes 16.7. Windows, Linux and the
browser's build agreed on 1800 frames of the game around it; on arm64 only the compiler's own tests ran yet.

## License

GPL-2.0-or-later, like PCSX-ReARMed. See `LICENSE`. LRPS2, which the PS2 core is built from, is
GPL-3.0, so the release packages that carry it are distributed under GPL-3.0 (which
GPL-2.0-or-later allows); its source is the pinned commit plus `patches/ps2/`.
