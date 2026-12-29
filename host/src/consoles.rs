//! The consoles Rewind emulates. A new console plugs in as one more `Console` in `CONSOLES`:
//! its core, the BIOS dumps it accepts, the disc formats it opens, its core options and the
//! netcode its machine can afford.

use std::ffi::c_uint;
use std::ops::RangeInclusive;

use crate::cheats;
use crate::libretro as lr;
use crate::settings::{PS1_SETTINGS, PS2_SETTINGS, Setting};

/// A BIOS dump the console accepts, recognised by the MD5 of the whole file.
/// Rewind never ships a BIOS: the player points at their own dump and it is checked against this list.
pub struct KnownBios {
    pub md5: &'static str,
    /// What the dump is, shown to the player once it is recognised.
    pub label: &'static str,
    /// The file name the core looks for in its system directory.
    pub core_file_name: &'static str,
}

/// How a console's BIOS dump is recognised.
pub enum BiosCheck {
    /// One of a fixed list of dumps, by MD5.
    Known(&'static [KnownBios]),
    /// Any PS2 BIOS: there are hundreds of revisions, so the ROM's own directory and version
    /// string identify it (`media::read_ps2_rom`), as PCSX2 does.
    Ps2Rom,
}

/// How peers stay in step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Netcode {
    /// Predict late input, then load a saved state and replay: needs states that save, load and
    /// replay well inside one frame.
    Rollback,
    /// Wait for every peer's input before running a frame, hiding latency behind input delay.
    /// For machines whose state is too big to save every frame.
    Lockstep,
}

/// Which computers compute the same console as this one, which decides the core options it runs with.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// Every computer, whatever its processor.
    Portable,
    /// Those with this processor's instruction set (`CPU`).
    Native,
    /// None has to: it plays alone for its whole life.
    Solo,
}

/// This processor's instruction set, as peers compare it to know whether they can share a `Kind::Native` console.
pub const CPU: &str = std::env::consts::ARCH;

pub struct Console {
    /// Stable id used on the wire and in the game window (`ps1`).
    pub id: &'static str,
    /// The core library's stem: `<stem>.dylib`, `.so` or `.dll` next to the host binary.
    pub core_stem: &'static str,
    pub bios: BiosCheck,
    /// Sizes an accepted dump may have, checked before reading so a wrong file fails fast.
    pub bios_bytes: RangeInclusive<u64>,
    /// Where under the system directory the core looks for its BIOS.
    pub bios_dir: &'static str,
    /// The option that names the BIOS file, for cores that don't look for a fixed name.
    pub bios_option: Option<&'static str>,
    /// The core option that sets the console's clock at power on, for cores that read the host's
    /// clock otherwise: every peer must boot at the same time, since games seed randomness from it.
    pub clock_option: Option<&'static str>,
    /// The libretro device every port is plugged with: the core's own name for its DualShock.
    pub pad_device: c_uint,
    /// Lower-case extensions the player can open; the first ones are listed first in the picker.
    pub disc_extensions: &'static [&'static str],
    /// Core options fixed for every session; rollback needs them identical on every peer.
    pub options: &'static [(&'static str, &'static str)],
    /// Options that replace `options` on every kind but `Kind::Portable`. The core takes them on while it runs, both
    /// ways: a match moves between the two kinds when a computer of another processor joins or leaves.
    pub native_options: &'static [(&'static str, &'static str)],
    /// Options that replace those on a `Kind::Solo` console: no other computer has to compute the same one.
    pub solo_options: &'static [(&'static str, &'static str)],
    /// Options that replace those on a solo machine that draws with this computer's GPU; empty for a core that only
    /// draws in memory.
    pub gpu_options: &'static [(&'static str, &'static str)],
    /// Options that replace `options` by how many threads this computer runs at once: how the work is shared out, never
    /// what the console computes.
    pub thread_options: fn(usize) -> &'static [(&'static str, &'static str)],
    /// What its player may change.
    pub settings: &'static [Setting],
    /// How its cheat codes are written.
    pub cheats: cheats::Format,
    /// The four-player adapters its controller ports take.
    pub multitap: Multitap,
    pub netcode: Netcode,
    /// The largest machine state or memory card a peer may send, uncompressed.
    pub state_max_bytes: usize,
    /// Bytes of the console's memory card: an imported card of any other size is refused.
    pub card_bytes: usize,
    /// How far back an offline console can rewind; none when its state is too big to capture every few frames.
    pub rewind: Option<RewindSpec>,
}

/// How an offline console keeps its recent past (history.rs).
pub struct RewindSpec {
    /// Frames between two captures: the step a rewind goes back by.
    pub every_frames: u32,
    /// The ring the captures share; the oldest go first when it fills.
    pub bytes_max: usize,
}

/// The core option that plugs in the four-player adapters, and how far each of its values goes.
pub struct Multitap {
    pub key: &'static str,
    /// The most players each value takes, fewest first: a machine boots with the first that seats everyone, since a
    /// game that doesn't know the adapter only finds player 2 without it.
    pub seats: &'static [(usize, &'static str)],
}

impl Multitap {
    /// The most players the console seats.
    pub fn max_players(&self) -> usize {
        self.seats.last().map_or(0, |(players, _)| *players)
    }

    /// The option's value for `players`, none when the console doesn't seat that many.
    pub fn value(&self, players: usize) -> Option<&'static str> {
        self.seats.iter().find(|(most, _)| players <= *most).map(|(_, value)| *value)
    }
}

/// One adapter, in the first port: pads 1 to 4 are its slots A to D.
const PS1_MULTITAP: Multitap = Multitap { key: "pcsx_rearmed_multitap", seats: &[(2, "disabled"), (4, "port 1")] };
/// Then one in each port: pads 5 to 8 are the second's slots.
const PS2_MULTITAP: Multitap =
    Multitap { key: "pcsx2_multitap", seats: &[(2, "disabled"), (4, "port 1"), (8, "ports 1 and 2")] };

/// 512 KiB: every retail PS1 BIOS is one 4 Mbit ROM.
const PS1_BIOS_BYTES: u64 = 512 * 1024;

/// The dumps libretro's PCSX-ReARMed documentation lists, by region and model.
const PS1_BIOS: &[KnownBios] = &[
    KnownBios { md5: "8dd7d5296a650fac7319bce665a6a53c", label: "SCPH-5500 (NTSC-J)", core_file_name: "scph5500.bin" },
    KnownBios { md5: "490f666e1afb15b7362b406ed1cea246", label: "SCPH-5501 (NTSC-U)", core_file_name: "scph5501.bin" },
    KnownBios { md5: "32736f17079d0b2b7024407c39bd3050", label: "SCPH-5502 (PAL)", core_file_name: "scph5502.bin" },
    KnownBios { md5: "924e392ed05558ffdb115408c263dccf", label: "SCPH-1001 (NTSC-U)", core_file_name: "scph1001.bin" },
    KnownBios { md5: "1e68c231d0896b7eadcad1d7d8e76129", label: "SCPH-7001 (NTSC-U)", core_file_name: "scph7001.bin" },
    KnownBios { md5: "6e3735ff4c7dc899ee98981385f6f3d0", label: "SCPH-101 (NTSC-U)", core_file_name: "scph101.bin" },
];

/// PCSX-ReARMed with every option that can make two machines disagree pinned:
/// threads off (their timing is the host's, not the game's), the interpreter on every platform
/// (a dynarec counts cycles differently, and peers on Apple silicon have none), no frame skipping,
/// and a BIOS required (`auto` picks the dump we expose; there is never an HLE fallback).
const PS1_OPTIONS: &[(&str, &str)] = &[
    ("pcsx_rearmed_bios", "auto"),
    ("pcsx_rearmed_show_bios_bootlogo", "disabled"),
    ("pcsx_rearmed_drc", "disabled"),
    ("pcsx_rearmed_drc_thread", "disabled"),
    ("pcsx_rearmed_gpu_thread_rendering", "disabled"),
    ("pcsx_rearmed_spu_thread", "disabled"),
    ("pcsx_rearmed_cd_readahead", "0"),
    ("pcsx_rearmed_cd_turbo", "disabled"),
    ("pcsx_rearmed_frameskip_type", "disabled"),
    ("pcsx_rearmed_psxclock", "auto"),
    ("pcsx_rearmed_region", "auto"),
    ("pcsx_rearmed_vibration", "enabled"),
    // Unanswered, the core plugs no card in at all.
    ("pcsx_rearmed_memcard1", "libretro"),
    ("pcsx_rearmed_memcard2", "none"),
    ("pcsx_rearmed_fractional_framerate", "auto"),
    ("pcsx_rearmed_show_overscan", "disabled"),
];

/// 4 to 8 MiB: a retail PS2 BIOS is one 32 Mbit ROM; some dumps carry more. LRPS2 lists the same range.
const PS2_BIOS_BYTES: RangeInclusive<u64> = 4 * 1024 * 1024..=8 * 1024 * 1024;

/// LRPS2 with every option that can make two machines disagree pinned: the software renderer
/// (a GPU renderer's readbacks differ between GPUs and drivers), VU1 on a thread of its own on every
/// computer or on none (patches/ps2/0036), no cheats, no game patches, no HLE shortcuts and the nominal EE clock.
/// Fast boot skips the BIOS's intro, which also makes a match start sooner.
const PS2_OPTIONS: &[(&str, &str)] = &[
    ("pcsx2_renderer", "Software (SW)"),
    ("pcsx2_fastboot", "enabled"),
    ("pcsx2_fastcdvd", "disabled"),
    ("pcsx2_mtvu", "always"),
    ("pcsx2_ee_cycle_rate", "100% (Normal Speed)"),
    ("pcsx2_ee_cycle_skip", "disabled"),
    ("pcsx2_hle_emulation", "disabled"),
    ("pcsx2_enable_cheats", "disabled"),
    ("pcsx2_game_enhancements_hint", "disabled"),
    ("pcsx2_uncapped_framerate_hint", "disabled"),
    ("pcsx2_widescreen_hint", "disabled"),
    ("pcsx2_shared_memory_cards", "enabled"),
    ("pcsx2_use_external_gameindex", "disabled"),
    // Every processor on its interpreter (patches/ps2/0004): LRPS2's arm64 and x86-64 recompilers
    // compute different machines, its interpreters the same one, so a Mac and a PC stay in step.
    ("pcsx2_portable_cpu", "enabled"),
];

/// Between computers of one instruction set, LRPS2's recompilers compute one machine: GTA LCS driving hashed the same,
/// its whole state, frame by frame, on Windows and Linux, on an i9-14900K and on emulated Nehalem (no AVX) and EPYC
/// processors, and from a state loaded into a console that had run for a while or had just booted (`rewind-host trace
/// --machine native`). They ran that drive at 95 to 157 fps where the interpreters ran it at 13.
#[cfg(not(target_os = "emscripten"))]
const PS2_NATIVE_OPTIONS: &[(&str, &str)] = &[("pcsx2_portable_cpu", "disabled")];
/// The browser's core has no recompilers (patches/ps2/0011): it runs the portable machine whatever its kind.
#[cfg(target_os = "emscripten")]
const PS2_NATIVE_OPTIONS: &[(&str, &str)] = &[];

/// What the PS2 adds alone, beside the recompilers.
///
/// VU1 gets a thread of its own (MTVU) on x86-64: driving in GTA Liberty City Stories went from 80 to 107 fps back to
/// back (i9-14900K, software). On an M5 it stalled the same game for seconds at a time, before patches/ps2/0025; it
/// stays off there until measured again.
///
/// Three rasterizer threads, not the two an online machine runs: on an M5's 4 performance cores GTA
/// LCS's heaviest drive ran at 65 fps back to back with two, 70 with three and 72 with four, which leaves no core free.
#[cfg(not(target_os = "emscripten"))]
const PS2_SOLO_OPTIONS: &[(&str, &str)] = &[
    ("pcsx2_sw_renderer_threads", "3"),
    ("pcsx2_mtvu", if cfg!(target_arch = "x86_64") { "enabled" } else { "disabled" }),
];
/// A browser's threads are too few to give VU1 one.
#[cfg(target_os = "emscripten")]
const PS2_SOLO_OPTIONS: &[(&str, &str)] = &[];

/// Rasterizer threads in a browser, beside the three that run the EE, VU1 and the GS. GTA LCS's heaviest drive took
/// 30 ms a frame with two, 23 with three and 20.5 with four, and 20 with five (Node, i9-14900K, a busy computer).
/// One in four of the computer's: a phone's eight are half of them slow ones.
#[cfg(target_os = "emscripten")]
fn ps2_thread_options(threads: usize) -> &'static [(&'static str, &'static str)] {
    match threads / 4 {
        0..=2 => &[],
        3 => &[("pcsx2_sw_renderer_threads", "3")],
        _ => &[("pcsx2_sw_renderer_threads", "4")],
    }
}
/// Beside the browser's build the rasterizer has AVX2 or NEON, and more of its threads bought nothing.
#[cfg(not(target_os = "emscripten"))]
fn ps2_thread_options(_threads: usize) -> &'static [(&'static str, &'static str)] {
    &[]
}

/// GSdx on Vulkan, at twice the console's resolution. Driving in GTA LCS with the computer busy, it ran at 77 fps where
/// the software renderer ran at 58, and 3x cost no more (i9-14900K, RTX 4070 Ti); 2x is what the window's connection
/// carries on a slower machine too (4.6 MB a picture).
#[cfg(not(target_os = "emscripten"))]
const PS2_GPU_OPTIONS: &[(&str, &str)] = &[("pcsx2_renderer", "Vulkan"), ("pcsx2_upscale_multiplier", "2x")];
#[cfg(target_os = "emscripten")]
const PS2_GPU_OPTIONS: &[(&str, &str)] = &[];

/// Bytes of a PS1 state are about 4.3 MB and a card 128 KiB; 16 MiB leaves room.
const PS1_STATE_MAX_BYTES: usize = 16 << 20;
/// A PS2 state is about 50 MB (32 MiB of EE RAM, the GS's 4 MiB, the rest) and a card 8.25 MiB.
const PS2_STATE_MAX_BYTES: usize = 96 << 20;

/// A PS1 memory card: 128 KiB, the format every PS1 emulator reads.
const PS1_CARD_BYTES: usize = 128 * 1024;
/// A PS2 memory card as LRPS2 keeps it: 8 MiB of pages and their ECC, 8.25 MiB.
const PS2_CARD_BYTES: usize = 8_650_752;

/// The PS1's past: a capture every other frame (a state is 4.3 MB, a save 0.07 ms), in a ring that holds tens of
/// seconds of play in a few hundred kilobytes a second of deltas.
const PS1_REWIND: RewindSpec = RewindSpec { every_frames: 2, bytes_max: 64 << 20 };
/// The PS2's, sparse: a 49 MB state takes 5.5 ms to capture and 21 ms to step back to (Apple M-series, `bench` on a
/// retail disc), so one capture every ten frames costs about half a millisecond a frame. Sixty captures fit in well
/// under the ring, at most 1.6 MB a delta.
#[cfg(not(target_os = "emscripten"))]
const PS2_REWIND: Option<RewindSpec> = Some(RewindSpec { every_frames: 10, bytes_max: 96 << 20 });
/// None in the browser. There (the web build's `bench` under Node, Apple M-series, same disc) a frame on the
/// interpreters already takes 28 to 45 ms against 16.7, a capture 17 to 19 ms more and a step back 33 to 39 ms; and
/// the threaded core doesn't always land exactly on a state it loads (two runs of three missed), so a step back may
/// not be the moment it captured.
#[cfg(target_os = "emscripten")]
const PS2_REWIND: Option<RewindSpec> = None;

pub const CONSOLES: &[Console] = &[
    Console {
        id: "ps1",
        core_stem: "pcsx_rearmed_libretro",
        bios: BiosCheck::Known(PS1_BIOS),
        bios_bytes: PS1_BIOS_BYTES..=PS1_BIOS_BYTES,
        bios_dir: "",
        bios_option: None,
        clock_option: None,
        pad_device: lr::DEVICE_DUALSHOCK,
        disc_extensions: &["cue", "chd", "m3u", "bin"],
        options: PS1_OPTIONS,
        native_options: &[],
        solo_options: &[],
        gpu_options: &[],
        thread_options: |_| &[],
        settings: PS1_SETTINGS,
        cheats: cheats::Format::GameShark,
        multitap: PS1_MULTITAP,
        netcode: Netcode::Rollback,
        state_max_bytes: PS1_STATE_MAX_BYTES,
        card_bytes: PS1_CARD_BYTES,
        rewind: Some(PS1_REWIND),
    },
    Console {
        id: "ps2",
        core_stem: "pcsx2_libretro",
        bios: BiosCheck::Ps2Rom,
        bios_bytes: PS2_BIOS_BYTES,
        bios_dir: "pcsx2/bios",
        bios_option: Some("pcsx2_bios"),
        clock_option: Some("pcsx2_boot_time"),
        pad_device: lr::DEVICE_JOYPAD,
        disc_extensions: &["iso", "chd", "cso", "cue", "m3u", "bin"],
        options: PS2_OPTIONS,
        native_options: PS2_NATIVE_OPTIONS,
        solo_options: PS2_SOLO_OPTIONS,
        gpu_options: PS2_GPU_OPTIONS,
        thread_options: ps2_thread_options,
        settings: PS2_SETTINGS,
        cheats: cheats::Format::Ps2Raw,
        multitap: PS2_MULTITAP,
        netcode: Netcode::Lockstep,
        state_max_bytes: PS2_STATE_MAX_BYTES,
        card_bytes: PS2_CARD_BYTES,
        rewind: PS2_REWIND,
    },
];

pub fn console(id: &str) -> Option<&'static Console> {
    CONSOLES.iter().find(|c| c.id == id)
}
