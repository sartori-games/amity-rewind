//! A save slot's file, as the helper keeps it and as the player exports it: the console and disc it belongs to, when
//! it was saved, a small picture of the screen at that moment, and the machine's state, LZ4-packed.
//!
//! `[magic][format u8][console id: len u8, bytes][disc id: 64 hex][saved_at u64 Unix s]`
//! `[thumbnail: width u16, height u16, pixel format u8, rows packed][state: LZ4 with its size first]`, little-endian.
//!
//! A file the player imports is outside data: every length is checked before use, it must name this console and the
//! disc it goes to, and its state must inflate to no more than the console's cap. The core still has the last word:
//! it refuses a state it can't load.

use crate::core::Picture;
use crate::store::is_disc_id;
use crate::wire::{bytes_per_pixel, pixel_format_byte};

const MAGIC: &[u8; 4] = b"RWSV";
/// Bumped when the layout changes; a file of another format is refused, not guessed at.
const FORMAT: u8 = 1;
/// The widest thumbnail: a slot list shows it at about this size.
const THUMB_MAX_WIDTH: u32 = 160;
/// The tallest a thumbnail may claim, so a crafted file can't make the window draw a huge one.
const THUMB_MAX_SIDE: u16 = 256;
const DISC_ID_BYTES: usize = 64;
/// The longest a header and thumbnail can be: magic, format, console id, disc, time, thumbnail size, its pixels.
pub const HEAD_MAX_BYTES: usize = 4 + 1 + 1 + 255 + DISC_ID_BYTES + 8 + 5 + THUMB_MAX_SIDE as usize * THUMB_MAX_SIDE as usize * 4;

/// The largest slot file a console's states can make: its header and a state LZ4 couldn't shrink.
pub fn file_max_bytes(state_max_bytes: usize) -> usize {
    HEAD_MAX_BYTES + 4 + lz4_flex::block::get_maximum_output_size(state_max_bytes)
}

/// The screen, scaled down, in the core's own pixel format (wire.rs `pixel_format_byte`).
#[derive(Debug, PartialEq)]
pub struct Thumbnail<'a> {
    pub width: u16,
    pub height: u16,
    pub format: u8,
    pub pixels: std::borrow::Cow<'a, [u8]>,
}

/// The picture scaled down by a whole step to at most THUMB_MAX_WIDTH wide, nearest pixel; empty before the first frame.
pub fn thumbnail(picture: &Picture) -> Thumbnail<'static> {
    let format = pixel_format_byte(picture.format);
    if picture.width == 0 || picture.height == 0 {
        return Thumbnail { width: 0, height: 0, format, pixels: Vec::new().into() };
    }
    let step = picture.width.div_ceil(THUMB_MAX_WIDTH);
    let (width, height) = (picture.width / step, picture.height / step);
    let bpp = picture.format.bytes_per_pixel();
    let row_bytes = picture.width as usize * bpp;
    let mut pixels = Vec::with_capacity(width as usize * height as usize * bpp);
    for y in 0..height as usize {
        let row = &picture.pixels[y * step as usize * row_bytes..];
        for x in 0..width as usize {
            let at = x * step as usize * bpp;
            pixels.extend_from_slice(&row[at..at + bpp]);
        }
    }
    Thumbnail { width: width as u16, height: height as u16, format, pixels: pixels.into() }
}

pub fn encode(console: &str, disc: &str, saved_at: u64, thumb: &Thumbnail<'_>, state: &[u8]) -> Vec<u8> {
    let packed = lz4_flex::compress_prepend_size(state);
    let mut out = Vec::with_capacity(96 + thumb.pixels.len() + packed.len());
    out.extend_from_slice(MAGIC);
    out.push(FORMAT);
    out.push(console.len() as u8);
    out.extend_from_slice(console.as_bytes());
    out.extend_from_slice(disc.as_bytes());
    out.extend_from_slice(&saved_at.to_le_bytes());
    out.extend_from_slice(&thumb.width.to_le_bytes());
    out.extend_from_slice(&thumb.height.to_le_bytes());
    out.push(thumb.format);
    out.extend_from_slice(&thumb.pixels);
    out.extend_from_slice(&packed);
    out
}

/// A slot file read up to its state, which stays packed until `state` is called.
pub struct SlotFile<'a> {
    pub saved_at: u64,
    pub thumb: Thumbnail<'a>,
    packed: &'a [u8],
}

/// Takes `n` bytes off the front of `rest`.
fn take<'a>(rest: &mut &'a [u8], n: usize) -> Result<&'a [u8], &'static str> {
    let (head, tail) = rest.split_at_checked(n).ok_or("the file ends early")?;
    *rest = tail;
    Ok(head)
}

fn take_u16(rest: &mut &[u8]) -> Result<u16, &'static str> {
    Ok(u16::from_le_bytes(take(rest, 2)?.try_into().expect("two bytes")))
}

/// Reads a slot file of `console`'s, saved from the disc `disc`.
pub fn read<'a>(bytes: &'a [u8], console: &str, disc: &str) -> Result<SlotFile<'a>, &'static str> {
    let mut rest = bytes;
    if take(&mut rest, MAGIC.len())? != MAGIC {
        return Err("not a Rewind save");
    }
    if take(&mut rest, 1)?[0] != FORMAT {
        return Err("a save from another version of Rewind");
    }
    let console_len = take(&mut rest, 1)?[0] as usize;
    if take(&mut rest, console_len)? != console.as_bytes() {
        return Err("a save from another console");
    }
    let saved_disc = take(&mut rest, DISC_ID_BYTES)?;
    if !std::str::from_utf8(saved_disc).is_ok_and(is_disc_id) {
        return Err("not a Rewind save");
    }
    if saved_disc != disc.as_bytes() {
        return Err("a save from another disc");
    }
    let saved_at = u64::from_le_bytes(take(&mut rest, 8)?.try_into().expect("eight bytes"));
    let width = take_u16(&mut rest)?;
    let height = take_u16(&mut rest)?;
    let format = take(&mut rest, 1)?[0];
    let bpp = bytes_per_pixel(format).ok_or("not a Rewind save")?;
    if width > THUMB_MAX_SIDE || height > THUMB_MAX_SIDE {
        return Err("not a Rewind save");
    }
    let pixels = take(&mut rest, usize::from(width) * usize::from(height) * bpp)?;
    Ok(SlotFile { saved_at, thumb: Thumbnail { width, height, format, pixels: pixels.into() }, packed: rest })
}

impl SlotFile<'_> {
    /// The machine's state, refused when it claims to inflate past `max_bytes` or doesn't inflate whole.
    pub fn state(&self, max_bytes: usize) -> Result<Vec<u8>, &'static str> {
        let (declared, _) = self.packed.split_first_chunk::<4>().ok_or("the file ends early")?;
        if u32::from_le_bytes(*declared) as usize > max_bytes {
            return Err("the save is larger than this console's states");
        }
        lz4_flex::decompress_size_prepended(self.packed).map_err(|_| "the save is damaged")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::PixelFormat;

    const DISC: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    const STATE_MAX_BYTES: usize = 1 << 20;

    fn picture(width: u32, height: u32) -> Picture {
        let pixels = (0..width * height).flat_map(|i| (i as u16).to_le_bytes()).collect();
        Picture { width, height, format: PixelFormat::Rgb565, pixels, serial: 1 }
    }

    #[test]
    fn a_slot_survives_the_trip() {
        let state: Vec<u8> = (0..200_000u32).map(|i| (i % 13) as u8).collect();
        let thumb = thumbnail(&picture(320, 240));
        let file = encode("ps1", DISC, 1_700_000_000, &thumb, &state);
        let read = read(&file, "ps1", DISC).unwrap();
        assert_eq!(read.saved_at, 1_700_000_000);
        assert_eq!(read.thumb, thumb);
        assert_eq!(read.state(STATE_MAX_BYTES).unwrap(), state);
    }

    #[test]
    fn the_thumbnail_takes_every_nth_pixel() {
        let thumb = thumbnail(&picture(640, 480));
        assert_eq!((thumb.width, thumb.height), (160, 120));
        // Row 1 of the thumbnail is row 4 of the picture; its pixel 1 is the picture's pixel 4.
        let at = (160 + 1) * 2;
        assert_eq!(&thumb.pixels[at..at + 2], &((4 * 640 + 4) as u16).to_le_bytes());
    }

    #[test]
    fn refuses_another_console_disc_or_format() {
        let file = encode("ps1", DISC, 0, &thumbnail(&picture(0, 0)), &[1, 2, 3]);
        assert!(read(&file, "ps2", DISC).is_err());
        assert!(read(&file, "ps1", &"f".repeat(64)).is_err());
        let mut newer = file.clone();
        newer[4] = FORMAT + 1;
        assert!(read(&newer, "ps1", DISC).is_err());
        assert!(read(b"RWS", "ps1", DISC).is_err());
    }

    #[test]
    fn refuses_truncated_files_and_inflation_past_the_cap() {
        let file = encode("ps1", DISC, 0, &thumbnail(&picture(64, 48)), &vec![0; 4096]);
        for cut in [10, 80, 90, file.len() - 1] {
            let ok = read(&file[..cut], "ps1", DISC).and_then(|f| f.state(STATE_MAX_BYTES));
            assert!(ok.is_err(), "cut at {cut}");
        }
        assert!(read(&file, "ps1", DISC).unwrap().state(1024).is_err());
    }

    #[test]
    fn refuses_a_thumbnail_that_claims_to_be_huge() {
        let mut file = encode("ps1", DISC, 0, &thumbnail(&picture(0, 0)), &[0]);
        let at = 4 + 1 + 1 + 3 + 64 + 8;
        file[at..at + 2].copy_from_slice(&4000u16.to_le_bytes());
        assert!(read(&file, "ps1", DISC).is_err());
    }
}
