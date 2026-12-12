//! The player's own files: checking a BIOS dump, and naming a disc by its content.
//!
//! Nothing here copies or sends a file anywhere. Peers compare a disc's identity (a hash) to know
//! they hold the same game; the bytes themselves never leave the machine.

use std::fs::File;
use std::io::{self, BufRead, BufReader, Read};
use std::path::{Path, PathBuf};

use md5::Md5;
use sha2::{Digest, Sha256};

use crate::consoles::{Console, KnownBios};

/// Read size for hashing: big enough that a 700 MB disc hashes at disk speed.
const HASH_CHUNK_BYTES: usize = 1 << 20;

#[derive(Debug)]
pub enum MediaError {
    Io(PathBuf, io::Error),
    BiosSize { found: u64, expected: u64 },
    BiosUnknown,
    UnsupportedDisc,
    EmptyPlaylist,
    CueWithoutTracks,
}

impl std::fmt::Display for MediaError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MediaError::Io(path, e) => write!(f, "{}: {e}", path.display()),
            MediaError::BiosSize { found, expected } => write!(f, "BIOS is {found} bytes, expected {expected}"),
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

/// Recognises a BIOS dump: right size, then its MD5 against the console's list.
pub fn identify_bios(console: &'static Console, path: &Path) -> Result<&'static KnownBios, MediaError> {
    let size = std::fs::metadata(path).map_err(|e| MediaError::Io(path.to_owned(), e))?.len();
    if size != console.bios_bytes {
        return Err(MediaError::BiosSize { found: size, expected: console.bios_bytes });
    }
    let mut digest = Md5::new();
    feed(&mut digest, path, &mut vec![0; HASH_CHUNK_BYTES])?;
    let md5 = hex(&digest.finalize());
    console.bios.iter().find(|b| b.md5 == md5).ok_or(MediaError::BiosUnknown)
}

/// Makes `system_dir` hold the player's BIOS, and only it, under the name the core looks for.
/// A link, not a copy: the dump stays where the player keeps it.
pub fn stage_bios(bios: &KnownBios, dump: &Path, system_dir: &Path) -> io::Result<()> {
    if system_dir.exists() {
        std::fs::remove_dir_all(system_dir)?;
    }
    std::fs::create_dir_all(system_dir)?;
    let target = system_dir.join(bios.core_file_name);
    #[cfg(unix)]
    return std::os::unix::fs::symlink(dump, target);
    // Symlinks need a privilege on Windows; a private copy of 512 KiB is the fallback.
    #[cfg(windows)]
    return std::fs::copy(dump, target).map(|_| ());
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
        "chd" | "bin" | "iso" => Ok(vec![disc.to_owned()]),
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
