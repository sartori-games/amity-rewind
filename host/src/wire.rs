//! What the game window and `rewind-host` say to each other over their loopback WebSocket.
//! The TypeScript side mirrors this file (amity-games: `packages/rewind/src/host/wire.ts`); change both together.
//!
//! Control travels as JSON text messages; the hot path (pads, pictures, netplay packets,
//! machine states) as binary messages whose first byte is a tag.

use serde::{Deserialize, Serialize};

use crate::consoles::Kind;
use crate::core::PixelFormat;
use crate::savefile::Thumbnail;
use crate::netplay::Seat;
use crate::pad::{Pad, PAD_BYTES};
use crate::settings::Selection;

/// Bumped when either side's messages change shape. 2 added speed, rewind and slot files; every message of 1 still
/// means what it did, so a window that knows 2 also drives a host of 1, without those. 3 added the player's settings,
/// the sound's volume and delay, several seats on one machine, kinds of machine, pictures from a GPU (`pixel_format_byte` 3) and the shape they are shown at,
/// whom a match waits for (`stats`) and the sound for the window to pass on.
pub const PROTOCOL_VERSION: u32 = 3;

pub const TAG_PAD: u8 = 1;
pub const TAG_NET: u8 = 2;
pub const TAG_STATE: u8 = 3;
pub const TAG_PICTURE: u8 = 4;
/// Sound, host to window: always from the browser's build, from the desktop's helper, which plays its own (`audio.rs`),
/// while the window asks (`share-sound`).
pub const TAG_SOUND: u8 = 5;
/// A whole file: window to host, the one an `import-*` command takes next; host to window, `[id u32][bytes]`
/// answering an `export-*`.
pub const TAG_FILE: u8 = 6;
/// A slot's thumbnail, answering `list-slots`: `[id u32][slot u8][width u16][height u16][format u8][rows packed]`.
pub const TAG_THUMB: u8 = 7;

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum Command {
    /// Checks a file without booting anything: a BIOS dump's model, or a disc's identity.
    Identify { id: u32, bios: Option<String>, disc: Option<String> },
    /// Loads the console with the player's files. `card` names the host's memory card by the disc's
    /// identity (store.rs); a guest passes none and plays on the card that arrives with the host's state.
    /// `clock` is the console's clock at power on (Unix seconds), chosen by the match's host; a
    /// window that sends none (Rewind 0.2) gets this machine's clock. `kind` says which computers must
    /// compute the same console (consoles.rs); a window that sends none (protocol 2 and older) sends `solo`, true for
    /// one that plays alone, or nothing for the portable one.
    Boot { bios: String, disc: String, players: usize, card: Option<String>, clock: Option<u64>, solo: Option<bool>, kind: Option<Kind>, #[serde(default)] settings: Selection },
    /// The player's settings (settings.rs), all of them: the running console takes on those it can, the next boot the rest.
    Settings { settings: Selection },
    /// How loud the console plays, 0 to 1, and how much sound it keeps queued against late frames.
    #[serde(rename_all = "camelCase")]
    Sound { volume: f32, queue_ms: u32 },
    /// Starts (or restarts) play. `local` are the seats this machine plays, which `TAG_PAD` then numbers by their
    /// place in it (alone, by seat); with `online` the other seats are peers reached through `TAG_NET`. `from_state`
    /// loads the last `TAG_STATE` first. `match_id` is the same on every peer and new for every (re)start.
    /// `machines` names, for each seat, the machine that plays it by the lowest of that machine's seats: the only one
    /// `TAG_NET` then uses for it. A window that sends none (protocol 2 and older) plays one seat on each.
    /// `kind`: what the match's console must be from here on, `portable` or `native`; none leaves it as it is.
    #[serde(rename_all = "camelCase")]
    Play { match_id: u32, players: usize, local: Vec<Seat>, machines: Option<Vec<Seat>>, online: bool, input_delay: usize, from_state: bool, kind: Option<Kind> },
    /// Replies with a `TAG_STATE` of the machine as it is now, for the window to hand to peers.
    Snapshot,
    Pause,
    Resume,
    Reset,
    /// Offline only: the slots of the disc the card is named for (store.rs), answered by `saved` with the same `id`.
    /// Protocol 1's window sends no `id`.
    SaveSlot { slot: u8, id: Option<u32> },
    LoadSlot { slot: u8, id: Option<u32> },
    /// Offline only: back to the moment before the last `load-slot`; a second one goes forward to what it loaded again.
    UndoLoad { id: u32 },
    /// Offline only: plays `speed` times as fast, within `SPEED_MIN..=SPEED_MAX`; above 1, a whole number of frames
    /// per frame of real time.
    SetSpeed { speed: f64 },
    /// Offline only, on consoles that keep a history: runs backwards while `on`.
    Rewind { on: bool },
    /// The slots `disc` has, as `slots` and a `TAG_THUMB` each; with or without a console booted.
    ListSlots { id: u32, disc: String },
    DeleteSlot { id: u32, disc: String, slot: u8 },
    /// Answers with a `TAG_FILE` of the slot's file, or of the memory card.
    ExportSlot { id: u32, disc: String, slot: u8 },
    ExportCard { id: u32, disc: String },
    /// The running console's card, which came with the state it plays from and is another player's to keep: a
    /// `TAG_FILE` when it changed since the last time asked, `saved` when it didn't.
    LoanedCard { id: u32 },
    /// Takes the last `TAG_FILE` as the slot, or as the card (refused while that disc's console runs), once it checks out.
    ImportSlot { id: u32, disc: String, slot: u8 },
    ImportCard { id: u32, disc: String },
    /// Offline only: the cheat codes to run from here on, all of them, each as the player typed it (cheats.rs); going
    /// online ends them. Answered by `cheats`.
    Cheats { id: u32, codes: Vec<String> },
    /// The window no longer has the last picture: it goes out again, though nothing in it changed.
    Redraw,
    /// While `on`, the console's sound goes to the window too (`TAG_SOUND`), for it to send on: the desktop's helper
    /// otherwise only plays it. The browser's build always sends it.
    ShareSound { on: bool },
    Stop,
}

/// The least and the most sound a window may ask to keep queued.
pub const SOUND_QUEUE_MIN_MS: u32 = 40;
pub const SOUND_QUEUE_MAX_MS: u32 = 200;

/// The slowest and fastest an offline console plays.
pub const SPEED_MIN: f64 = 0.25;
pub const SPEED_MAX: f64 = 8.0;

/// A slot that holds a save, as `slots` lists it.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SlotInfo {
    pub slot: u8,
    /// Unix seconds.
    pub saved_at: u64,
}

/// How long this machine's frames were held for another's pads since the last `stats`.
#[derive(Debug, Serialize)]
pub struct Waited {
    /// The other machine's address: its lowest seat.
    pub seat: Seat,
    pub ms: u32,
}

#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum Event<'a> {
    /// `cpu`: this processor's instruction set (consoles.rs `CPU`).
    Hello { protocol: u32, cpu: &'a str },
    Identity { id: u32, bios: Option<&'a str>, disc: Option<String> },
    /// `rewind`: whether this console can rewind offline (consoles.rs `rewind`). `gpu`: what draws the picture, none
    /// when the processor does.
    Booted { bios: &'a str, fps: f64, rewind: bool, gpu: Option<&'a str> },
    /// The shape the pictures from here on are shown at, width over height.
    Aspect { ratio: f32 },
    Error { id: Option<u32>, message: String },
    Peer { seat: Seat, status: &'static str },
    Desync { frame: i32 },
    /// How the motors of one of this computer's pads run from now on, by the window's number for the pad.
    Rumble { pad: usize, strong: u8, weak: u8 },
    #[serde(rename_all = "camelCase")]
    Stats { fps: f64, rollback_frames: usize, stalled_frames: u32, waited: Vec<Waited> },
    /// A slot or card command done; `id` is the command's, none for protocol 1's.
    Saved { id: Option<u32> },
    Slots { id: u32, slots: Vec<SlotInfo> },
    /// The codes of a `cheats` command that don't run, by their place in it: not written as this console's are.
    Cheats { id: u32, refused: Vec<usize> },
    Stopped,
}

/// A binary message from the window, borrowed from the frame it arrived in.
#[derive(Debug, PartialEq)]
pub enum Inbound<'a> {
    Pad { index: usize, pad: Pad },
    Net { from: Seat, payload: &'a [u8] },
    State(&'a [u8]),
    File(&'a [u8]),
}

pub fn parse_binary(bytes: &[u8]) -> Option<Inbound<'_>> {
    let (&tag, body) = bytes.split_first()?;
    match tag {
        TAG_PAD => {
            let (&index, rest) = body.split_first()?;
            let pad: &[u8; PAD_BYTES] = rest.try_into().ok()?;
            Some(Inbound::Pad { index: usize::from(index), pad: Pad::from_bytes(pad) })
        }
        TAG_NET => {
            let (&from, payload) = body.split_first()?;
            Some(Inbound::Net { from, payload })
        }
        TAG_STATE => Some(Inbound::State(body)),
        TAG_FILE => Some(Inbound::File(body)),
        _ => None,
    }
}

pub fn net_message(to: Seat, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(2 + payload.len());
    out.extend_from_slice(&[TAG_NET, to]);
    out.extend_from_slice(payload);
    out
}

/// How a picture's pixel format travels: wire.ts reads the same numbers.
pub fn pixel_format_byte(format: PixelFormat) -> u8 {
    match format {
        PixelFormat::Rgb1555 => 0,
        PixelFormat::Xrgb8888 => 1,
        PixelFormat::Rgb565 => 2,
        PixelFormat::Rgba8888 => 3,
    }
}

/// Bytes of a pixel in a format `pixel_format_byte` names; none for a number that names none.
pub fn bytes_per_pixel(format: u8) -> Option<usize> {
    match format {
        0 | 2 => Some(2),
        1 | 3 => Some(4),
        _ => None,
    }
}

/// `[TAG_FILE][id u32][bytes]`.
pub fn file_message(id: u32, bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(5 + bytes.len());
    out.push(TAG_FILE);
    out.extend_from_slice(&id.to_le_bytes());
    out.extend_from_slice(bytes);
    out
}

/// `[TAG_THUMB][id u32][slot u8][width u16][height u16][format u8][rows packed]`.
pub fn thumb_message(id: u32, slot: u8, thumb: &Thumbnail<'_>) -> Vec<u8> {
    let mut out = Vec::with_capacity(11 + thumb.pixels.len());
    out.push(TAG_THUMB);
    out.extend_from_slice(&id.to_le_bytes());
    out.push(slot);
    out.extend_from_slice(&thumb.width.to_le_bytes());
    out.extend_from_slice(&thumb.height.to_le_bytes());
    out.push(thumb.format);
    out.extend_from_slice(&thumb.pixels);
    out
}

/// `[TAG_PICTURE][width u16][height u16][format u8][rows packed, no pitch]`, little-endian.
pub fn picture_message(width: u32, height: u32, format: u8, pixels: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(6 + pixels.len());
    out.push(TAG_PICTURE);
    out.extend_from_slice(&(width as u16).to_le_bytes());
    out.extend_from_slice(&(height as u16).to_le_bytes());
    out.push(format);
    out.extend_from_slice(pixels);
    out
}

/// `[TAG_SOUND][rate u32][interleaved stereo i16 samples]`, little-endian.
pub fn sound_message(rate: f64, samples: &[i16]) -> Vec<u8> {
    let mut out = Vec::with_capacity(5 + samples.len() * 2);
    out.push(TAG_SOUND);
    out.extend_from_slice(&(rate.round() as u32).to_le_bytes());
    for sample in samples {
        out.extend_from_slice(&sample.to_le_bytes());
    }
    out
}

/// A machine as peers exchange it: the core's state and the memory card, each LZ4-compressed.
/// `[magic][state lz4 with size][card lz4 with size]`, the lengths as u32 before each part.
const STATE_MAGIC: &[u8; 4] = b"RWS1";
pub struct MachineState {
    pub core: Vec<u8>,
    pub card: Vec<u8>,
}

pub fn encode_state(core: &[u8], card: &[u8]) -> Vec<u8> {
    let mut out = vec![TAG_STATE];
    out.extend_from_slice(STATE_MAGIC);
    for part in [core, card] {
        let packed = lz4_flex::compress_prepend_size(part);
        out.extend_from_slice(&(packed.len() as u32).to_le_bytes());
        out.extend_from_slice(&packed);
    }
    out
}

/// Decodes a state sent by a peer. Untrusted: every length is checked before use, and a part
/// that would inflate past `max_bytes` (the console's `state_max_bytes`) is refused.
pub fn decode_state(body: &[u8], max_bytes: usize) -> Option<MachineState> {
    let mut rest = body.strip_prefix(STATE_MAGIC)?;
    let mut parts = [Vec::new(), Vec::new()];
    for part in &mut parts {
        let (len, tail) = rest.split_first_chunk::<4>()?;
        let len = u32::from_le_bytes(*len) as usize;
        let packed = tail.get(..len)?;
        let (declared, _) = packed.split_first_chunk::<4>()?;
        if u32::from_le_bytes(*declared) as usize > max_bytes {
            return None;
        }
        *part = lz4_flex::decompress_size_prepended(packed).ok()?;
        rest = &tail[len..];
    }
    let [core, card] = parts;
    rest.is_empty().then_some(MachineState { core, card })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The PS1's cap, for tests that need one.
    const STATE_MAX_BYTES: usize = 16 << 20;

    #[test]
    fn sound_carries_its_rate_and_samples_little_endian() {
        let message = sound_message(44_100.0, &[1, -2]);
        assert_eq!(message, [TAG_SOUND, 0x44, 0xac, 0, 0, 1, 0, 0xfe, 0xff]);
    }

    #[test]
    fn a_state_survives_the_trip() {
        let core: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
        let card = vec![7u8; 128 * 1024];
        let message = encode_state(&core, &card);
        let Some(Inbound::State(body)) = parse_binary(&message) else { panic!("not a state") };
        let state = decode_state(body, STATE_MAX_BYTES).unwrap();
        assert_eq!(state.core, core);
        assert_eq!(state.card, card);
    }

    #[test]
    fn refuses_truncated_or_padded_states() {
        let message = encode_state(&[1, 2, 3], &[4]);
        let body = &message[1..];
        assert!(decode_state(&body[..body.len() - 1], STATE_MAX_BYTES).is_none());
        let mut padded = body.to_vec();
        padded.push(0);
        assert!(decode_state(&padded, STATE_MAX_BYTES).is_none());
        assert!(decode_state(b"XXXX", STATE_MAX_BYTES).is_none());
    }

    #[test]
    fn refuses_a_state_that_claims_to_inflate_past_the_cap() {
        let mut body = STATE_MAGIC.to_vec();
        let bomb = ((STATE_MAX_BYTES + 1) as u32).to_le_bytes();
        body.extend_from_slice(&8u32.to_le_bytes());
        body.extend_from_slice(&bomb);
        body.extend_from_slice(&[0; 4]);
        assert!(decode_state(&body, STATE_MAX_BYTES).is_none());
    }

    #[test]
    fn events_keep_protocol_one_fields_and_add_their_own() {
        let saved = serde_json::to_string(&Event::Saved { id: None }).unwrap();
        assert_eq!(saved, r#"{"type":"saved","id":null}"#);
        let slots = serde_json::to_string(&Event::Slots { id: 1, slots: vec![SlotInfo { slot: 2, saved_at: 9 }] }).unwrap();
        assert_eq!(slots, r#"{"type":"slots","id":1,"slots":[{"slot":2,"savedAt":9}]}"#);
    }

    #[test]
    fn a_file_comes_in_whole_and_goes_out_with_its_id() {
        assert_eq!(parse_binary(&[TAG_FILE, 1, 2]), Some(Inbound::File(&[1, 2])));
        assert_eq!(file_message(258, &[9]), [TAG_FILE, 2, 1, 0, 0, 9]);
    }

    #[test]
    fn reads_a_pad_and_rejects_a_short_one() {
        let message = [TAG_PAD, 1, 0x01, 0x80, 127, 0x80, 0, 0];
        assert_eq!(
            parse_binary(&message),
            Some(Inbound::Pad { index: 1, pad: Pad { buttons: 0x8001, left_x: 127, left_y: -128, right_x: 0, right_y: 0 } })
        );
        assert_eq!(parse_binary(&message[..7]), None);
        assert_eq!(parse_binary(&[99]), None);
    }

    #[test]
    fn commands_parse_from_the_window_json() {
        let play: Command = serde_json::from_str(
            r#"{"type":"play","matchId":7,"players":3,"local":[1],"online":true,"inputDelay":2,"fromState":true}"#,
        )
        .unwrap();
        assert!(matches!(play, Command::Play { players: 3, online: true, input_delay: 2, from_state: true, .. }));
        // Protocol 1's window sends slots without an id.
        let slot: Command = serde_json::from_str(r#"{"type":"save-slot","slot":3}"#).unwrap();
        assert!(matches!(slot, Command::SaveSlot { slot: 3, id: None }));
        let slot: Command = serde_json::from_str(r#"{"type":"load-slot","slot":8,"id":4}"#).unwrap();
        assert!(matches!(slot, Command::LoadSlot { slot: 8, id: Some(4) }));
        let speed: Command = serde_json::from_str(r#"{"type":"set-speed","speed":0.5}"#).unwrap();
        assert!(matches!(speed, Command::SetSpeed { speed: 0.5 }));
        let loaned: Command = serde_json::from_str(r#"{"type":"loaned-card","id":3}"#).unwrap();
        assert!(matches!(loaned, Command::LoanedCard { id: 3 }));
        let import: Command = serde_json::from_str(r#"{"type":"import-card","id":2,"disc":"ab"}"#).unwrap();
        assert!(matches!(import, Command::ImportCard { id: 2, .. }));
        // Slots are numbers in the helper's own folder: a path is refused.
        assert!(serde_json::from_str::<Command>(r#"{"type":"save-slot","path":"/tmp/a"}"#).is_err());
    }

    #[test]
    fn a_boot_without_settings_is_an_older_windows_and_names_stay_text() {
        let older: Command = serde_json::from_str(r#"{"type":"boot","bios":"b","disc":"d","players":1}"#).unwrap();
        assert!(matches!(older, Command::Boot { settings, .. } if settings.is_empty()));
        let set: Command = serde_json::from_str(r#"{"type":"settings","settings":{"resolution":"2x"}}"#).unwrap();
        assert!(matches!(set, Command::Settings { settings } if settings["resolution"] == "2x"));
        assert!(serde_json::from_str::<Command>(r#"{"type":"settings","settings":{"resolution":2}}"#).is_err());
    }

    #[test]
    fn a_boot_is_portable_unless_the_window_says_solo() {
        let older: Command = serde_json::from_str(r#"{"type":"boot","bios":"b","disc":"d","players":2,"card":"c"}"#).unwrap();
        assert!(matches!(older, Command::Boot { solo: None, kind: None, .. }));
        let solo: Command = serde_json::from_str(r#"{"type":"boot","bios":"b","disc":"d","players":1,"solo":true}"#).unwrap();
        assert!(matches!(solo, Command::Boot { solo: Some(true), card: None, .. }));
        let native: Command = serde_json::from_str(r#"{"type":"boot","bios":"b","disc":"d","players":2,"solo":false,"kind":"native"}"#).unwrap();
        assert!(matches!(native, Command::Boot { kind: Some(Kind::Native), .. }));
    }
}
