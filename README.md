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
- **Online play is rollback**: every player runs the same console on the same disc, and only pads
  travel (through the Amity call's data channel). [GGRS](https://github.com/gschup/ggrs) predicts
  late input and replays when it was wrong; peers compare state checksums twice a second and
  restart from the host's machine if they ever disagree.
- **Consoles** plug in as one entry in `host/src/consoles.rs`. The first is the PlayStation, on
  [PCSX-ReARMed](https://github.com/libretro/pcsx_rearmed), pinned to one commit and patched
  (`patches/pcsx_rearmed/`) so a saved state replays identically on every machine.

## Build

```bash
cargo build --release --manifest-path host/Cargo.toml
scripts/build-core.sh ps1          # the core, next to the binary
```

## Check

```bash
cargo test --manifest-path host/Cargo.toml
host/target/release/rewind-host bench --console ps1 --bios <your bios> --disc <your disc> --players 4
node tools/netplay-sim.mjs --bios <your bios> --disc <your disc> --players 4 --latency-ms 40 --loss 0.02
```

`bench` measures a frame, a replayed frame, a save and a load, and fails if replaying from a state
ever lands somewhere else. `netplay-sim` plays a match between local processes over a simulated
network and fails on any desync. A homebrew program (a PS-EXE) works as the disc.

On an Apple M-series machine a PS1 frame takes about 1.1 ms (interpreter), a save or load about
0.07 ms, a state 4.3 MB: a rollback of 8 frames fits inside one 60 Hz frame.

## License

GPL-2.0-or-later, like PCSX-ReARMed. See `LICENSE`.
