//! The consoles Rewind emulates. A new console plugs in as one more `Console` in `CONSOLES`:
//! its core, the BIOS dumps it accepts, the disc formats it opens and its core options.

/// A BIOS dump the console accepts, recognised by the MD5 of the whole file.
/// Rewind never ships a BIOS: the player points at their own dump and it is checked against this list.
pub struct KnownBios {
    pub md5: &'static str,
    /// What the dump is, shown to the player once it is recognised.
    pub label: &'static str,
    /// The file name the core looks for in its system directory.
    pub core_file_name: &'static str,
}

pub struct Console {
    /// Stable id used on the wire and in the game window (`ps1`).
    pub id: &'static str,
    /// The core library's stem: `<stem>.dylib`, `.so` or `.dll` next to the host binary.
    pub core_stem: &'static str,
    pub bios: &'static [KnownBios],
    /// Exact size of every accepted dump, checked before hashing so a wrong file fails fast.
    pub bios_bytes: u64,
    /// Lower-case extensions the player can open; the first ones are listed first in the picker.
    pub disc_extensions: &'static [&'static str],
    /// Core options fixed for every session; rollback needs them identical on every peer.
    pub options: &'static [(&'static str, &'static str)],
    /// The option that turns on the four-player adapter, and its values.
    pub multitap: Option<Multitap>,
    pub max_players: usize,
}

pub struct Multitap {
    pub key: &'static str,
    pub off: &'static str,
    pub on: &'static str,
    /// Players a console handles without the adapter.
    pub players_without: usize,
}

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
    ("pcsx_rearmed_fractional_framerate", "auto"),
    ("pcsx_rearmed_show_overscan", "disabled"),
];

pub const CONSOLES: &[Console] = &[Console {
    id: "ps1",
    core_stem: "pcsx_rearmed_libretro",
    bios: PS1_BIOS,
    bios_bytes: PS1_BIOS_BYTES,
    disc_extensions: &["cue", "chd", "m3u", "bin"],
    options: PS1_OPTIONS,
    multitap: Some(Multitap { key: "pcsx_rearmed_multitap", off: "disabled", on: "port 1", players_without: 2 }),
    max_players: 4,
}];

pub fn console(id: &str) -> Option<&'static Console> {
    CONSOLES.iter().find(|c| c.id == id)
}
