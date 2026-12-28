//! The player's own files: checking a BIOS dump, and naming a disc by its content.
//!
//! Nothing here copies or sends a file anywhere. Peers compare a disc's identity (a hash) to know
//! they hold the same game; the bytes themselves never leave the machine.

use std::fs::File;
use std::io::{self, BufRead, BufReader, Read};
use std::path::{Path, PathBuf};

use md5::Md5;
use sha2::{Digest, Sha256};

use crate::consoles::{BiosCheck, Console};

/// Read size for hashing: big enough that a 700 MB disc hashes at disk speed.
const HASH_CHUNK_BYTES: usize = 1 << 20;

#[derive(Debug)]
pub enum MediaError {
    Io(PathBuf, io::Error),
    BiosSize { found: u64, expected: std::ops::RangeInclusive<u64> },
    BiosUnknown,
    UnsupportedDisc,
    EmptyPlaylist,
    CueWithoutTracks,
}

impl std::fmt::Display for MediaError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MediaError::Io(path, e) => write!(f, "{}: {e}", path.display()),
            MediaError::BiosSize { found, expected } => {
                write!(f, "BIOS is {found} bytes, expected {} to {}", expected.start(), expected.end())
            }
            MediaError::BiosUnknown => write!(f, "not a known BIOS dump"),
            MediaError::UnsupportedDisc => write!(f, "unsupported disc format"),
            MediaError::EmptyPlaylist => write!(f, "the playlist names no disc"),
            MediaError::CueWithoutTracks => write!(f, "the cue sheet names no track file"),
        }
    }
}

impl std::error::Error for MediaError {}

fn open(path: &Path) -> Result<File, MediaError> {
    File::open(path).map_err(|e| MediaError::Io(path.to_owned(), e))
}

fn feed<D: Digest>(digest: &mut D, path: &Path, buf: &mut [u8]) -> Result<(), MediaError> {
    let mut file = open(path)?;
    loop {
        let n = file.read(buf).map_err(|e| MediaError::Io(path.to_owned(), e))?;
        if n == 0 {
            return Ok(());
        }
        digest.update(&buf[..n]);
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// A BIOS dump the console accepts.
#[derive(Debug, PartialEq, Eq)]
pub struct BiosMatch {
    /// What the dump is, shown to the player.
    pub label: String,
    /// The name the dump is staged under, in the console's `bios_dir`.
    pub file_name: &'static str,
}

/// The name a PS2 dump is staged under: LRPS2 takes any name, through its `pcsx2_bios` option.
const PS2_STAGED_NAME: &str = "rewind-bios.bin";
/// The ROMVER file: `VVVVRTYYYYMMDD`, version, region, console type and date.
const ROMVER_BYTES: usize = 14;
/// One ROMDIR entry: a 10-byte name, a 2-byte extended-info size, a 4-byte file size.
const ROMDIR_ENTRY_BYTES: usize = 16;
const ROMDIR_NAME_BYTES: usize = 10;

/// Recognises a BIOS dump: right size, then the console's own check.
pub fn identify_bios(console: &'static Console, path: &Path) -> Result<BiosMatch, MediaError> {
    let size = std::fs::metadata(path).map_err(|e| MediaError::Io(path.to_owned(), e))?.len();
    if !console.bios_bytes.contains(&size) {
        return Err(MediaError::BiosSize { found: size, expected: console.bios_bytes.clone() });
    }
    match &console.bios {
        BiosCheck::Known(list) => {
            let mut digest = Md5::new();
            feed(&mut digest, path, &mut vec![0; HASH_CHUNK_BYTES])?;
            let md5 = hex(&digest.finalize());
            let known = list.iter().find(|b| b.md5 == md5).ok_or(MediaError::BiosUnknown)?;
            Ok(BiosMatch { label: known.label.to_owned(), file_name: known.core_file_name })
        }
        BiosCheck::Ps2Rom => {
            let rom = std::fs::read(path).map_err(|e| MediaError::Io(path.to_owned(), e))?;
            let label = read_ps2_rom(&rom).ok_or(MediaError::BiosUnknown)?;
            Ok(BiosMatch { label, file_name: PS2_STAGED_NAME })
        }
    }
}

/// A PS2 BIOS's version and region, from the ROMVER file its ROMDIR lists, as PCSX2 reads it:
/// `PS2 BIOS 2.00 (Europe)`. None when the ROM has no ROMDIR or no readable ROMVER.
pub fn read_ps2_rom(rom: &[u8]) -> Option<String> {
    let mut reset_name = [0u8; ROMDIR_NAME_BYTES];
    reset_name[..5].copy_from_slice(b"RESET");
    let dir = rom.chunks_exact(ROMDIR_ENTRY_BYTES).position(|e| e[..ROMDIR_NAME_BYTES] == reset_name)? * ROMDIR_ENTRY_BYTES;
    // Each entry's file follows the last one's, from the ROM's start, on 16-byte boundaries.
    let mut offset = 0usize;
    for entry in rom[dir..].chunks_exact(ROMDIR_ENTRY_BYTES) {
        let name = &entry[..ROMDIR_NAME_BYTES];
        if name[0] == 0 {
            return None;
        }
        let size = u32::from_le_bytes(entry[12..16].try_into().expect("4 bytes")) as usize;
        if name.starts_with(b"ROMVER\0") {
            let romver = rom.get(offset..offset.checked_add(ROMVER_BYTES)?)?;
            return romver_label(romver);
        }
        offset = offset.checked_add(size.next_multiple_of(ROMDIR_ENTRY_BYTES))?;
    }
    None
}

fn romver_label(romver: &[u8]) -> Option<String> {
    let digits = std::str::from_utf8(&romver[..4]).ok().filter(|d| d.bytes().all(|b| b.is_ascii_digit()))?;
    let major: u32 = digits[..2].parse().ok()?;
    let region = match romver[4] {
        b'J' => "Japan",
        b'A' => "USA",
        b'E' => "Europe",
        b'H' => "Asia",
        b'C' => "China",
        b'T' => "T10K",
        b'X' => "Test",
        b'P' => "Free",
        _ => return None,
    };
    Some(format!("PS2 BIOS {major}.{} ({region})", &digits[2..]))
}

/// Makes `system_dir` hold the player's BIOS, and only it, under the name the core looks for.
/// A link, not a copy, where the system lets us: the dump stays where the player keeps it.
pub fn stage_bios(console: &Console, bios: &BiosMatch, dump: &Path, system_dir: &Path) -> io::Result<()> {
    if system_dir.exists() {
        std::fs::remove_dir_all(system_dir)?;
    }
    let dir = system_dir.join(console.bios_dir);
    std::fs::create_dir_all(&dir)?;
    let target = dir.join(bios.file_name);
    #[cfg(unix)]
    if std::os::unix::fs::symlink(dump, &target).is_ok() {
        return Ok(());
    }
    // Symlinks need a privilege on Windows, for the browser's build run there by Node too: a private copy, 4 MiB at most.
    std::fs::copy(dump, target).map(|_| ())
}

fn extension(path: &Path) -> String {
    path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default()
}

/// The track files a cue sheet names, resolved next to the sheet.
fn cue_tracks(cue: &Path) -> Result<Vec<PathBuf>, MediaError> {
    let dir = cue.parent().unwrap_or(Path::new("."));
    let mut tracks = Vec::new();
    for line in BufReader::new(open(cue)?).lines() {
        let line = line.map_err(|e| MediaError::Io(cue.to_owned(), e))?;
        let Some(rest) = line.trim_start().strip_prefix("FILE ") else { continue };
        // FILE "name with spaces.bin" BINARY, or FILE name.bin BINARY
        let name = match rest.strip_prefix('"') {
            Some(quoted) => quoted.split('"').next().unwrap_or_default(),
            None => rest.split_whitespace().next().unwrap_or_default(),
        };
        if !name.is_empty() {
            tracks.push(dir.join(name));
        }
    }
    if tracks.is_empty() {
        return Err(MediaError::CueWithoutTracks);
    }
    Ok(tracks)
}

/// The discs an `.m3u` playlist lists, in order, resolved next to it.
pub fn playlist_discs(m3u: &Path) -> Result<Vec<PathBuf>, MediaError> {
    let dir = m3u.parent().unwrap_or(Path::new("."));
    let mut discs = Vec::new();
    for line in BufReader::new(open(m3u)?).lines() {
        let line = line.map_err(|e| MediaError::Io(m3u.to_owned(), e))?;
        let entry = line.trim();
        if !entry.is_empty() && !entry.starts_with('#') {
            discs.push(dir.join(entry));
        }
    }
    if discs.is_empty() {
        return Err(MediaError::EmptyPlaylist);
    }
    Ok(discs)
}

/// The data files that make up one disc image: a cue sheet's tracks, or the file itself.
fn disc_files(disc: &Path) -> Result<Vec<PathBuf>, MediaError> {
    match extension(disc).as_str() {
        "cue" => cue_tracks(disc),
        "chd" | "bin" | "iso" | "cso" => Ok(vec![disc.to_owned()]),
        _ => Err(MediaError::UnsupportedDisc),
    }
}

/// A game's identity: SHA-256 over the data of every disc it spans, in order.
/// Two players match only when their images hold the same bytes in the same format
/// (a `.chd` and the `.cue`/`.bin` it was made from differ). File names don't count.
pub fn disc_identity(console: &Console, path: &Path) -> Result<String, MediaError> {
    let ext = extension(path);
    if !console.disc_extensions.contains(&ext.as_str()) {
        return Err(MediaError::UnsupportedDisc);
    }
    let discs = if ext == "m3u" { playlist_discs(path)? } else { vec![path.to_owned()] };
    let mut digest = Sha256::new();
    let mut buf = vec![0; HASH_CHUNK_BYTES];
    for disc in &discs {
        for file in disc_files(disc)? {
            feed(&mut digest, &file, &mut buf)?;
        }
    }
    Ok(hex(&digest.finalize()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::consoles::console;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rewind-media-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn rejects_a_bios_of_the_wrong_size_before_hashing() {
        let dir = scratch("bios-size");
        let path = dir.join("bios.bin");
        std::fs::write(&path, [0u8; 16]).unwrap();
        let ps1 = console("ps1").unwrap();
        assert!(matches!(identify_bios(ps1, &path), Err(MediaError::BiosSize { found: 16, .. })));
    }

    #[test]
    fn rejects_an_unknown_dump_of_the_right_size() {
        let dir = scratch("bios-unknown");
        let path = dir.join("bios.bin");
        std::fs::write(&path, vec![0u8; 512 * 1024]).unwrap();
        assert!(matches!(identify_bios(console("ps1").unwrap(), &path), Err(MediaError::BiosUnknown)));
    }

    /// A ROM laid out like a PS2 BIOS: RESET at 0, its ROMDIR, then ROMVER.
    fn ps2_rom(romver: &[u8; ROMVER_BYTES]) -> Vec<u8> {
        let mut rom = vec![0u8; 4 * 1024 * 1024];
        let entry = |name: &[u8], size: u32| {
            let mut e = [0u8; ROMDIR_ENTRY_BYTES];
            e[..name.len()].copy_from_slice(name);
            e[12..].copy_from_slice(&size.to_le_bytes());
            e
        };
        // RESET's file is 0x2700 bytes and holds the ROMDIR at 0x2700 - 0x100, as real ROMs do.
        let dir = 0x2600;
        let entries = [entry(b"RESET", 0x2700), entry(b"ROMDIR", 0x40), entry(b"EXTINFO", 0x13), entry(b"ROMVER", 0x10)];
        for (i, e) in entries.iter().enumerate() {
            rom[dir + i * ROMDIR_ENTRY_BYTES..][..ROMDIR_ENTRY_BYTES].copy_from_slice(e);
        }
        // ROMVER follows RESET (0x2700), ROMDIR (0x40) and EXTINFO (0x13, padded to 0x20).
        rom[0x2760..0x2760 + ROMVER_BYTES].copy_from_slice(romver);
        rom
    }

    #[test]
    fn reads_a_ps2_roms_version_and_region() {
        assert_eq!(read_ps2_rom(&ps2_rom(b"0200EC20040614")).as_deref(), Some("PS2 BIOS 2.00 (Europe)"));
        assert_eq!(read_ps2_rom(&ps2_rom(b"0160AC20020207")).as_deref(), Some("PS2 BIOS 1.60 (USA)"));
    }

    #[test]
    fn refuses_a_ps2_rom_without_a_readable_romver() {
        assert_eq!(read_ps2_rom(&ps2_rom(b"02x0EC20040614")), None);
        assert_eq!(read_ps2_rom(&ps2_rom(b"0200QC20040614")), None);
        assert_eq!(read_ps2_rom(&vec![0u8; 4 * 1024 * 1024]), None);
    }

    #[test]
    fn identifies_a_ps2_bios_file_and_stages_it_where_lrps2_looks() {
        let dir = scratch("ps2-bios");
        let path = dir.join("SCPH-70004.BIN");
        std::fs::write(&path, ps2_rom(b"0200EC20040614")).unwrap();
        let ps2 = console("ps2").unwrap();
        let bios = identify_bios(ps2, &path).unwrap();
        assert_eq!(bios.label, "PS2 BIOS 2.00 (Europe)");
        let system = dir.join("system");
        stage_bios(ps2, &bios, &path, &system).unwrap();
        assert!(system.join("pcsx2/bios").join(bios.file_name).exists());
    }

    #[test]
    fn a_cue_and_its_renamed_copy_share_an_identity() {
        let dir = scratch("cue");
        std::fs::write(dir.join("Track 01.bin"), b"track one").unwrap();
        std::fs::write(dir.join("t2.bin"), b"track two").unwrap();
        std::fs::write(dir.join("a.cue"), "FILE \"Track 01.bin\" BINARY\n  TRACK 01 MODE2/2352\nFILE t2.bin BINARY\n").unwrap();
        std::fs::write(dir.join("b.cue"), "REM other\nFILE \"Track 01.bin\" BINARY\nFILE t2.bin BINARY\n").unwrap();
        let ps1 = console("ps1").unwrap();
        let a = disc_identity(ps1, &dir.join("a.cue")).unwrap();
        assert_eq!(a, disc_identity(ps1, &dir.join("b.cue")).unwrap());
        std::fs::write(dir.join("t2.bin"), b"track 2").unwrap();
        assert_ne!(a, disc_identity(ps1, &dir.join("a.cue")).unwrap());
    }

    #[test]
    fn a_playlist_spans_its_discs_in_order() {
        let dir = scratch("m3u");
        std::fs::write(dir.join("d1.chd"), b"one").unwrap();
        std::fs::write(dir.join("d2.chd"), b"two").unwrap();
        std::fs::write(dir.join("game.m3u"), "# discs\nd1.chd\nd2.chd\n").unwrap();
        std::fs::write(dir.join("swapped.m3u"), "d2.chd\nd1.chd\n").unwrap();
        let ps1 = console("ps1").unwrap();
        assert_ne!(
            disc_identity(ps1, &dir.join("game.m3u")).unwrap(),
            disc_identity(ps1, &dir.join("swapped.m3u")).unwrap()
        );
    }

    #[test]
    fn refuses_formats_the_console_does_not_open() {
        let dir = scratch("format");
        std::fs::write(dir.join("game.pbp"), b"x").unwrap();
        assert!(matches!(disc_identity(console("ps1").unwrap(), &dir.join("game.pbp")), Err(MediaError::UnsupportedDisc)));
    }
}
