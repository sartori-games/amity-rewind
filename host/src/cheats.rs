//! The player's cheat codes, for a console that plays offline. The cores run them, once a frame, with the interpreters
//! they come with. What a player pastes is read and checked here first, so that a code never writes outside the
//! console's memory, never runs for longer than a moment, and never leaves its last line to be taken with the next code.

use crate::core::Core;
use crate::pad::Pad;

/// The most codes that run at once, and lines in one: the longest published ones have a few dozen.
pub const CODES_MAX: usize = 100;
const LINES_MAX: usize = 256;

/// The PS2's memory. Codes name a place in it by the address the game uses, whose top digit isn't part of the place.
const PS2_RAM_BYTES: u32 = 32 << 20;
const PS2_ADDRESS_MASK: u32 = 0x0fff_ffff;

/// How a console's codes are written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    /// PlayStation, GameShark or Action Replay: `80012345 6789`. The core keeps every address inside the memory.
    GameShark,
    /// PS2, unencrypted ("RAW"): `20123456 789ABCDE`, or the line of a PCSX2 patch file that says the same.
    Ps2Raw,
}

/// A line of a code: what to do and where, and with what.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Line {
    what: u32,
    with: u32,
}

/// `text`, one code of any number of lines, as the core takes it; none when a line can't be read or asks for something
/// this console's interpreter doesn't do. Comments (`//`) and empty lines are left out.
pub fn read(format: Format, text: &str) -> Option<String> {
    let texts = text.lines().map(|line| line.split("//").next().unwrap_or_default().trim()).filter(|line| !line.is_empty());
    let (lines, digits) = match format {
        Format::GameShark => (texts.map(|line| words(line, 4)).collect::<Option<Vec<_>>>()?, 4),
        Format::Ps2Raw => {
            let lines = texts.map(|line| words(line, 8).or_else(|| patch_line(line))).collect::<Option<Vec<_>>>()?;
            // Codes for a cheat device start by saying where it hooks into the game; an emulator needs no hook.
            (lines.into_iter().skip_while(|line| matches!(line.what >> 28, 0x9 | 0xf)).collect(), 8)
        }
    };
    if lines.is_empty() || lines.len() > LINES_MAX {
        return None;
    }
    let mut rest = lines.as_slice();
    while let Some((line, after)) = rest.split_first() {
        let more = match format {
            Format::GameShark => gameshark_operands(*line, after)?,
            Format::Ps2Raw => ps2_operands(*line, after)?,
        };
        rest = &after[more..];
    }
    let written = lines.iter().map(|line| format!("{:08X} {:0digits$X}", line.what, line.with));
    Some(written.collect::<Vec<_>>().join("\n"))
}

/// Two numbers in hex, the second of `digits`, with or without a space between them.
fn words(text: &str, digits: usize) -> Option<Line> {
    let hex: String = text.split_whitespace().collect();
    if hex.len() != 8 + digits || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some(Line { what: u32::from_str_radix(&hex[..8], 16).ok()?, with: u32::from_str_radix(&hex[8..], 16).ok()? })
}

/// A line of a PCSX2 patch file (`patch=1,EE,20123456,extended,00000063`), as the code that does the same.
fn patch_line(text: &str) -> Option<Line> {
    let mut parts = text.strip_prefix("patch=")?.split(',').map(str::trim);
    let (_place, cpu, address, size, value) = (parts.next()?, parts.next()?, parts.next()?, parts.next()?, parts.next()?);
    if cpu != "EE" || parts.next().is_some() {
        return None;
    }
    let what = u32::from_str_radix(address, 16).ok()?;
    let with = u32::from_str_radix(value, 16).ok()?;
    let place = what & PS2_ADDRESS_MASK;
    match size {
        "extended" => Some(Line { what, with }),
        "byte" => Some(Line { what: place, with: with & 0xff }),
        "short" => Some(Line { what: 0x1000_0000 | place, with: with & 0xffff }),
        "word" => Some(Line { what: 0x2000_0000 | place, with }),
        _ => None,
    }
}

/// How many of the lines `after` belong to `line`; none when the console's interpreter doesn't know it or it isn't whole.
fn gameshark_operands(line: Line, after: &[Line]) -> Option<usize> {
    let aligned = line.what & 1 == 0;
    match line.what >> 24 {
        // Writes, adds or takes away, a byte or two of them (1F: in the scratchpad).
        0x30 | 0x20 | 0x21 => Some(0),
        0x80 | 0x10 | 0x11 | 0x1f if aligned => Some(0),
        // Conditions, for the line after them.
        0xe0..=0xe3 if !after.is_empty() => Some(0),
        0xd0..=0xd4 if aligned && !after.is_empty() => Some(0),
        // The next line again and again, further on each time.
        0x50 => match after.first()?.what >> 24 {
            0x30 => Some(1),
            0x80 if after[0].what & 1 == 0 && aligned => Some(1),
            _ => None,
        },
        // Copies to the next line's address.
        0xc2 => (after.first()?.what >> 24 == 0x80).then_some(1),
        _ => None,
    }
}

/// As `gameshark_operands`, and also none when the line reaches outside the memory. A pointer is followed as the game
/// has it, so where it leads can't be known here; the core skips one that is empty.
fn ps2_operands(line: Line, after: &[Line]) -> Option<usize> {
    let Line { what, with } = line;
    let place = what & PS2_ADDRESS_MASK;
    let holds = |start: u32, bytes: u64| u64::from(start) + bytes <= u64::from(PS2_RAM_BYTES);
    let one = |start: u32, bytes: u32| holds(start, bytes.into()) && start.is_multiple_of(bytes);
    let conditional = |place: u32, bytes: u32, lines: u32| (one(place, bytes) && lines.max(1) as usize <= after.len()).then_some(0);
    match what >> 28 {
        0x0 => one(place, 1).then_some(0),
        0x1 => one(place, 2).then_some(0),
        0x2 => one(place, 4).then_some(0),
        // Adds or takes away; the amount of a four-byte one is on a line of its own.
        0x3 => match what >> 16 {
            0x3000 | 0x3010 => one(with, 1).then_some(0),
            0x3020 | 0x3030 => one(with, 2).then_some(0),
            0x3040 | 0x3050 => (one(with, 4) && !after.is_empty()).then_some(1),
            _ => None,
        },
        // Many words, `step` words apart.
        0x4 => {
            let (count, step) = (u64::from(with >> 16), u64::from(with & 0xffff));
            (count > 0 && one(place, 4) && holds(place, (count - 1) * step * 4 + 4) && !after.is_empty()).then_some(1)
        }
        // Copies bytes to the next line's address.
        0x5 => (holds(place, with.into()) && holds(after.first()?.what, with.into())).then_some(1),
        // Writes where a pointer leads: the first line after it has their count and one offset, the others two each.
        0x6 => {
            let pointers = after.first()?.what;
            let more = 1 + (pointers & 0xffff).saturating_sub(1).div_ceil(2) as usize;
            (one(place, 4) && pointers >> 16 <= 2 && more <= after.len()).then_some(more)
        }
        // Sets, clears or flips bits.
        0x7 => match with >> 16 {
            0x00 | 0x20 | 0x40 => one(place, 1).then_some(0),
            0x10 | 0x30 | 0x50 => one(place, 2).then_some(0),
            _ => None,
        },
        // Conditions, for a number of the lines after them.
        0xd => match with >> 16 & 0xf {
            0 => conditional(place, 2, with >> 24),
            1 => conditional(place, 1, with >> 24),
            _ => None,
        },
        0xe => match what >> 24 & 0xf {
            0 => conditional(with & PS2_ADDRESS_MASK, 2, what >> 16 & 0xff),
            1 => conditional(with & PS2_ADDRESS_MASK, 1, what >> 16 & 0xff),
            _ => None,
        },
        _ => None,
    }
}

/// How many frames `check` lets a code run, and how many it watches the memory for a place no game uses.
const CHECK_FRAMES: usize = 5;
const CHECK_WATCHED_FRAMES: usize = 60;
/// Bytes of such a place; the code writes in its middle.
const CHECK_QUIET_BYTES: usize = 256;

/// Runs codes on the console as it is now, a game under way: one must reach its memory, one whose condition fails must
/// not, and neither may once they are gone.
pub fn check(core: &mut Core, format: Format) -> Result<(), String> {
    let before = core.system_ram().to_vec();
    run(core, CHECK_WATCHED_FRAMES);
    let quiet = |(a, b): (&[u8], &[u8])| a.iter().chain(b).all(|byte| *byte == 0);
    // From the end: the start is the console's own.
    let parts = before.chunks_exact(CHECK_QUIET_BYTES).zip(core.system_ram().chunks_exact(CHECK_QUIET_BYTES));
    let free = parts.enumerate().filter(|(_, part)| quiet(*part)).last().ok_or("no memory the game leaves alone")?;
    let place = free.0 * CHECK_QUIET_BYTES + CHECK_QUIET_BYTES / 2;
    let other = place + 4;
    let text = match format {
        Format::GameShark => format!("80{place:06X} 1234\nD0{place:06X} 4321\n80{other:06X} 1234"),
        Format::Ps2Raw => format!("1{place:07X} 00001234\nD{place:07X} 00004321\n1{other:07X} 00001234"),
    };
    let code = read(format, &text).ok_or("the check's own code can't be read")?;
    let two = |core: &Core, at: usize| u16::from_le_bytes([core.system_ram()[at], core.system_ram()[at + 1]]);
    let mut start = Vec::new();
    core.save_state(&mut start).map_err(|e| e.to_string())?;
    core.set_cheats(&[code]);
    run(core, CHECK_FRAMES);
    let (written, held) = (two(core, place), two(core, other));
    core.set_cheats(&[]);
    core.load_state(&start).map_err(|e| e.to_string())?;
    run(core, CHECK_FRAMES);
    let after = two(core, place);
    if (written, held, after) != (0x1234, 0, 0) {
        return Err(format!("cheat codes: wrote {written:04X}, behind a false condition {held:04X}, once gone {after:04X}"));
    }
    println!("cheat codes: reach the memory, wait for their condition and end");
    Ok(())
}

fn run(core: &mut Core, frames: usize) {
    core.set_pads(&[Pad::default()]);
    for _ in 0..frames {
        core.run_frame(false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ps1(text: &str) -> Option<String> {
        read(Format::GameShark, text)
    }

    fn ps2(text: &str) -> Option<String> {
        read(Format::Ps2Raw, text)
    }

    #[test]
    fn a_code_reads_however_it_was_typed() {
        assert_eq!(ps1("8009c6e4 03e7").as_deref(), Some("8009C6E4 03E7"));
        assert_eq!(ps1(" 8009C6E403E7 // lives\r\n\n30001234 0001").as_deref(), Some("8009C6E4 03E7\n30001234 0001"));
        assert_eq!(ps2("203B1234\t0000000F").as_deref(), Some("203B1234 0000000F"));
        for wrong in ["", "// nothing", "8009C6E4", "8009C6E4 03E", "8009C6E4 03G7", "Infinite lives"] {
            assert_eq!(ps1(wrong), None, "{wrong}");
        }
    }

    #[test]
    fn a_patch_file_says_the_same_as_a_code() {
        assert_eq!(ps2("patch=1,EE,203B1234,extended,0000000F"), ps2("203B1234 0000000F"));
        assert_eq!(ps2("patch=1,EE,003B1234,word,F"), ps2("203B1234 0000000F"));
        assert_eq!(ps2("patch=0,EE,203B1234,short,0001000F"), ps2("103B1234 0000000F"));
        assert_eq!(ps2("patch=1,EE,003B1235,byte,0F"), ps2("003B1235 0000000F"));
        assert_eq!(ps2("patch=1,IOP,003B1234,word,F"), None);
    }

    #[test]
    fn a_line_that_needs_another_is_never_left_without() {
        assert!(ps1("D0012344 0001\n80012346 0002").is_some());
        assert_eq!(ps1("80012346 0002\nD0012344 0001"), None);
        assert!(ps1("50000A02 0000\n80012340 0063").is_some());
        assert_eq!(ps1("50000A02 0000\nD0012340 0063"), None);
        assert_eq!(ps1("C2012340 0010"), None);
        assert!(ps2("30400000 00123450\n00000010 00000000").is_some());
        assert_eq!(ps2("30400000 00123450"), None);
        assert!(ps2("E0020001 00123450\n20123454 00000001\n20123458 00000001").is_some());
        assert_eq!(ps2("E0020001 00123450\n20123454 00000001"), None);
        assert_eq!(ps2("D0123450 03000001\n20123454 00000001"), None);
    }

    #[test]
    fn a_pointer_takes_as_many_lines_as_it_has_offsets() {
        assert!(ps2("60123450 00000063\n00020001 00000010").is_some());
        assert_eq!(ps2("60123450 00000063\n00020002 00000010"), None);
        assert!(ps2("60123450 00000063\n00020003 00000010\n00000020 00000030").is_some());
        assert_eq!(ps2("60123450 00000063\n00030001 00000010"), None);
    }

    #[test]
    fn a_ps2_code_stays_inside_the_memory() {
        assert!(ps2("21FFFFFC 00000001").is_some());
        assert_eq!(ps2("22000000 00000001"), None);
        assert_eq!(ps2("20123452 00000001"), None, "a word at half of one");
        assert!(ps2("41FFFFF0 00040001\n00000001 00000000").is_some());
        assert_eq!(ps2("41FFFFF0 00050001\n00000001 00000000"), None);
        assert_eq!(ps2("50100000 FFFFFFFF\n00200000 00000000"), None);
        assert_eq!(ps2("50100000 00000010\n01FFFFF8 00000000"), None);
        assert_eq!(ps2("30000001 12000000"), None);
    }

    #[test]
    fn a_devices_hook_is_left_out_and_what_no_core_does_is_refused() {
        assert_eq!(ps2("F0100008 0028DC5F\n203B1234 0000000F"), ps2("203B1234 0000000F"));
        assert_eq!(ps2("F0100008 0028DC5F"), None);
        assert_eq!(ps2("C0123450 00000001\n203B1234 0000000F"), None);
        assert_eq!(ps1("C1000000 0100"), None);
    }

    #[test]
    fn a_code_ends() {
        let long = vec!["30001234 0001"; LINES_MAX + 1].join("\n");
        assert_eq!(ps1(&long), None);
    }
}
