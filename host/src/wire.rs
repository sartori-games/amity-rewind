//! What the game window and `rewind-host` say to each other over their loopback WebSocket.
//! The TypeScript side mirrors this file (`game/src/host-wire.ts`); change both together.
//!
//! Control travels as JSON text messages; the hot path (pads, pictures, netplay packets,
//! machine states) as binary messages whose first byte is a tag.

use serde::{Deserialize, Serialize};

use crate::netplay::Seat;
use crate::pad::{Pad, PAD_BYTES};

/// Bumped when either side's messages change shape; the window refuses a host of another version.
pub const PROTOCOL_VERSION: u32 = 1;

pub const TAG_PAD: u8 = 1;
pub const TAG_NET: u8 = 2;
pub const TAG_STATE: u8 = 3;
pub const TAG_PICTURE: u8 = 4;
/// Sound, host to window, for the browser's build only: the desktop's helper plays its own (`audio.rs`).
#[cfg(any(target_os = "emscripten", test))]
pub const TAG_SOUND: u8 = 5;

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum Command {
    /// Checks a file without booting anything: a BIOS dump's model, or a disc's identity.
    Identify { id: u32, bios: Option<String>, disc: Option<String> },
    /// Loads the console with the player's files. `card` names the host's memory card by the disc's
    /// identity (store.rs); a guest passes none and plays on the card that arrives with the host's state.
    /// `clock` is the console's clock at power on (Unix seconds), chosen by the match's host; a
    /// window that sends none (Rewind 0.2) gets this machine's clock. `solo` boots a machine that plays
    /// alone for its whole life, on the console's faster options (`Console::solo_options`); a window
    /// that sends none (Rewind 0.3 and older) gets the portable machine every peer can share.
    Boot { bios: String, disc: String, players: usize, card: Option<String>, clock: Option<u64>, solo: Option<bool> },
    /// Starts (or restarts) play. `local` are the seats this machine plays; with `online` the
    /// other seats are peers reached through `TAG_NET`. `from_state` loads the last `TAG_STATE` first.
    /// `match_id` is the same on every peer and new for every (re)start.
    #[serde(rename_all = "camelCase")]
    Play { match_id: u32, players: usize, local: Vec<Seat>, online: bool, input_delay: usize, from_state: bool },
    /// Replies with a `TAG_STATE` of the machine as it is now, for the window to hand to peers.
    Snapshot,
    Pause,
    Resume,
    Reset,
    /// Offline only: the slots of the disc the card is named for (store.rs).
    SaveSlot { slot: u8 },
    LoadSlot { slot: u8 },
    Stop,
}

#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum Event<'a> {
    Hello { protocol: u32 },
    Identity { id: u32, bios: Option<&'a str>, disc: Option<String> },
    Booted { bios: &'a str, fps: f64 },
    Error { id: Option<u32>, message: String },
    Peer { seat: Seat, status: &'static str },
    Desync { frame: i32 },
    #[serde(rename_all = "camelCase")]
    Stats { fps: f64, rollback_frames: usize, stalled_frames: u32 },
    Saved,
    Stopped,
}

/// A binary message from the window, borrowed from the frame it arrived in.
#[derive(Debug, PartialEq)]
pub enum Inbound<'a> {
    Pad { index: usize, pad: Pad },
    Net { from: Seat, payload: &'a [u8] },
    State(&'a [u8]),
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
        _ => None,
    }
}

pub fn net_message(to: Seat, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(2 + payload.len());
    out.extend_from_slice(&[TAG_NET, to]);
    out.extend_from_slice(payload);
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
#[cfg(any(target_os = "emscripten", test))]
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
        let slot: Command = serde_json::from_str(r#"{"type":"save-slot","slot":3}"#).unwrap();
        assert!(matches!(slot, Command::SaveSlot { slot: 3 }));
        // Slots are numbers in the helper's own folder: a path is refused.
        assert!(serde_json::from_str::<Command>(r#"{"type":"save-slot","path":"/tmp/a"}"#).is_err());
    }

    #[test]
    fn a_boot_is_portable_unless_the_window_says_solo() {
        let older: Command = serde_json::from_str(r#"{"type":"boot","bios":"b","disc":"d","players":2,"card":"c"}"#).unwrap();
        assert!(matches!(older, Command::Boot { solo: None, .. }));
        let solo: Command = serde_json::from_str(r#"{"type":"boot","bios":"b","disc":"d","players":1,"solo":true}"#).unwrap();
        assert!(matches!(solo, Command::Boot { solo: Some(true), card: None, .. }));
    }
}
