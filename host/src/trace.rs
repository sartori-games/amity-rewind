//! `rewind-host trace`: what two machines compare to find where they part ways.
//!
//! Boots a disc and runs it on scripted pads, printing one line per frame with a hash of the
//! console's system RAM: the same hash lockstep peers trade. Two machines (another CPU, another
//! build of the core) run it with the same flags and `diff` the output; the first differing line
//! is the first frame they disagree on, and `--dump-at` writes the whole state there to diff bytes.
//! `--from` starts from a state another machine dumped (`--start` names its frame): a peer joining a
//! match from the host's state must go on exactly as the host does.

use std::path::Path;

use crate::bench::scripted_pads;
use crate::consoles::{Console, Kind};
use crate::core::{Picture, PixelFormat};
use crate::machine::{Boot, Machine};
use crate::settings::Selection;

/// A state to start from, saved after frame `frame - 1` by a `--dump-at` run.
pub struct Resume<'a> {
    pub frame: usize,
    /// Frames played from the boot before it is loaded, as the host of a match has: its recompilers hold blocks a
    /// peer that just booted doesn't, and both must go on the same.
    pub warm: usize,
    /// What kind those frames run as, when the match then moves to another.
    pub warm_as: Option<Kind>,
    pub path: &'a Path,
}

/// The frame and file of `--dump-at` / `--dump`; `ram_only` writes the system RAM instead of the
/// whole state, which two CPUs can compare byte by byte (state layouts differ between builds).
pub struct Dump<'a> {
    pub frame: usize,
    pub path: &'a Path,
    pub ram_only: bool,
}

/// What each line's hash covers: the system RAM, which two CPUs compare (state layouts differ
/// between builds of a core), or the whole saved state, which peers of one core compare: it holds
/// the video memory, the sound chip and the coprocessors too.
#[derive(Clone, Copy)]
pub enum Hash {
    Ram,
    State,
}

/// Where `--shots` writes a picture every `every` frames, to see where the scripted pads took the game.
pub struct Shots<'a> {
    pub dir: &'a Path,
    pub every: usize,
}

pub fn run(
    console: &'static Console,
    bios: &Path,
    disc: &Path,
    frames: usize,
    players: usize,
    resume: Option<Resume<'_>>,
    dump: Option<Dump<'_>>,
    shots: Option<Shots<'_>>,
    hash: Hash,
    kind: Kind,
    settings: &Selection,
) -> Result<(), String> {
    let work_dir = std::env::temp_dir().join(format!("rewind-trace-{}", std::process::id()));
    let mut machine = Machine::boot(Boot { console, bios, disc, players, clock: crate::machine::FIXED_CLOCK, kind: resume.as_ref().and_then(|r| r.warm_as).unwrap_or(kind), settings, work_dir: &work_dir })?;
    let mut pads = Vec::with_capacity(players);
    let mut state = Vec::new();
    let first = match resume {
        Some(r) => {
            let core = &mut machine.core;
            for frame in 0..r.warm {
                scripted_pads(&mut pads, players, frame, 1);
                core.set_pads(&pads);
                core.run_frame(true);
            }
            if r.warm_as.is_some() {
                machine.share_as(console, kind);
            }
            let core = &mut machine.core;
            let saved = std::fs::read(r.path).map_err(|e| format!("reading {}: {e}", r.path.display()))?;
            core.load_state(&saved).map_err(|e| e.to_string())?;
            r.frame
        }
        None => 0,
    };
    let core = &mut machine.core;
    for frame in first..frames {
        scripted_pads(&mut pads, players, frame, 1);
        core.set_pads(&pads);
        core.run_frame(true);
        let digest = match hash {
            Hash::Ram => xxhash_rust::xxh3::xxh3_128(core.system_ram()),
            Hash::State => {
                core.save_state(&mut state).map_err(|e| e.to_string())?;
                crate::machine::state_checksum(&state)
            }
        };
        println!("{frame} {digest:032x}");
        if let Some(s) = shots.as_ref().filter(|s| s.every > 0 && frame % s.every == 0) {
            let path = s.dir.join(format!("{frame:06}.ppm"));
            core.collect_picture(true);
            core.with_picture(|p| std::fs::write(&path, ppm(p))).map_err(|e| format!("writing {}: {e}", path.display()))?;
        }
        if let Some(d) = dump.as_ref().filter(|d| d.frame == frame) {
            let bytes = if d.ram_only {
                core.system_ram()
            } else {
                core.save_state(&mut state).map_err(|e| e.to_string())?;
                &state
            };
            std::fs::write(d.path, bytes).map_err(|e| format!("writing {}: {e}", d.path.display()))?;
        }
    }
    let _ = std::fs::remove_dir_all(&work_dir);
    Ok(())
}

/// The picture as a binary PPM.
pub fn ppm(p: &Picture) -> Vec<u8> {
    let mut out = format!("P6\n{} {}\n255\n", p.width, p.height).into_bytes();
    out.reserve((p.width * p.height * 3) as usize);
    for px in p.pixels.chunks_exact(p.format.bytes_per_pixel()) {
        match p.format {
            // XRGB8888 is a little-endian u32: B, G, R, X in memory.
            PixelFormat::Xrgb8888 => out.extend_from_slice(&[px[2], px[1], px[0]]),
            PixelFormat::Rgba8888 => out.extend_from_slice(&px[..3]),
            PixelFormat::Rgb1555 | PixelFormat::Rgb565 => out.extend_from_slice(&rgb_of_16_bits(u16::from_le_bytes([px[0], px[1]]), p.format)),
        }
    }
    out
}

/// The most a five-bit and a six-bit channel hold.
const MAX_5_BITS: u32 = 31;
const MAX_6_BITS: u32 = 63;

fn rgb_of_16_bits(px: u16, format: PixelFormat) -> [u8; 3] {
    let px = u32::from(px);
    let (red, green, green_max) = match format {
        PixelFormat::Rgb565 => (px >> 11, px >> 5 & MAX_6_BITS, MAX_6_BITS),
        _ => (px >> 10 & MAX_5_BITS, px >> 5 & MAX_5_BITS, MAX_5_BITS),
    };
    [(red, MAX_5_BITS), (green, green_max), (px & MAX_5_BITS, MAX_5_BITS)].map(|(value, max)| (value * 255 / max) as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_16_bit_picture_keeps_its_colours() {
        let picture = |format, px: u16| ppm(&Picture { width: 1, height: 1, format, pixels: px.to_le_bytes().to_vec(), serial: 1 });
        assert!(picture(PixelFormat::Rgb565, 0xf800).ends_with(&[255, 0, 0]));
        assert!(picture(PixelFormat::Rgb565, 0x07e0).ends_with(&[0, 255, 0]));
        assert!(picture(PixelFormat::Rgb1555, 0x7c1f).ends_with(&[255, 0, 255]));
    }
}
