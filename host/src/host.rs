//! One game window's console session, whatever carries its messages: the desktop's helper speaks to
//! the window over a loopback WebSocket (`server.rs`), the browser's build over a Worker's messages
//! (`web.rs`). Both feed `Host` the window's messages, call `tick` once per frame of real time, and
//! deliver what it puts in its `Outbox`. Pacing belongs to them: `frame_time` says how long a frame is.

use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::consoles::Console;
use crate::core::{PixelFormat, MAX_PORTS};
use crate::machine::{Boot, Machine};
use crate::media;
use crate::netplay::{NetEvent, Netplay, Roster, Stall};
use crate::pad::Pad;
use crate::store;
use crate::wire::{self, Command, Event, Inbound};

/// How often the window hears the session's numbers.
const STATS_INTERVAL: Duration = Duration::from_secs(1);

/// Where a session's messages and sound go.
pub trait Outbox {
    /// A JSON event (`wire::Event`).
    fn text(&mut self, text: String);
    /// A tagged binary message (`wire::TAG_*`).
    fn binary(&mut self, bytes: Vec<u8>);
    /// Interleaved stereo samples the core made this frame, at `rate` Hz.
    fn sound(&mut self, samples: &[i16], rate: f64);
}

enum Mode {
    Offline,
    Online(Netplay),
}

struct Session {
    machine: Machine,
    mode: Option<Mode>,
    paused: bool,
    /// The host's memory card file; guests have none and never write one.
    card_path: Option<PathBuf>,
    card_written: Vec<u8>,
    /// A peer's machine state waiting for the next `play { fromState }`.
    pending_state: Option<wire::MachineState>,
    /// The disc's identity the card and slots are named for; none for a guest.
    disc_id: Option<String>,
    /// Booted on the console's solo options: its machine is this computer's alone, so it never plays
    /// online, never takes a peer's state and never gives its own (peers run the portable machine).
    solo: bool,
}

pub struct Host<O: Outbox> {
    pub out: O,
    console: &'static Console,
    work_dir: PathBuf,
    session: Option<Session>,
    pads: [Pad; MAX_PORTS],
    audio_buf: Vec<i16>,
    last_picture: u64,
    stats: Stats,
    /// The current frame has waited for a peer: counted once in `stats.stalled`, however many tries it takes.
    waiting: bool,
    /// Cleared by `stop`: the transport closes once it has delivered what is queued.
    pub open: bool,
}

#[derive(Default)]
struct Stats {
    since: Option<Instant>,
    frames: u32,
    /// Frames that waited for a peer at least once.
    stalled: u32,
    rollback_max: usize,
}

fn pixel_format_byte(format: PixelFormat) -> u8 {
    match format {
        PixelFormat::Rgb1555 => 0,
        PixelFormat::Xrgb8888 => 1,
        PixelFormat::Rgb565 => 2,
    }
}

/// Writes through a temporary file, so a crash never leaves a half-written memory card.
fn write_atomically(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let temp = path.with_extension("tmp");
    std::fs::write(&temp, bytes)?;
    std::fs::rename(temp, path)
}

impl<O: Outbox> Host<O> {
    pub fn new(out: O, console: &'static Console, work_dir: PathBuf) -> Host<O> {
        Host {
            out,
            console,
            work_dir,
            session: None,
            pads: [Pad::default(); MAX_PORTS],
            audio_buf: Vec::new(),
            last_picture: 0,
            stats: Stats::default(),
            waiting: false,
            open: true,
        }
    }

    pub fn hello(&mut self) {
        self.send_event(&Event::Hello { protocol: wire::PROTOCOL_VERSION });
    }

    fn send_event(&mut self, event: &Event<'_>) {
        self.out.text(serde_json::to_string(event).expect("events serialize"));
    }

    fn error(&mut self, id: Option<u32>, message: impl Into<String>) {
        self.send_event(&Event::Error { id, message: message.into() });
    }

    /// A JSON command from the window.
    pub fn text(&mut self, text: &str) {
        match serde_json::from_str::<Command>(text) {
            Ok(command) => self.command(command),
            Err(e) => self.error(None, format!("bad command: {e}")),
        }
    }

    pub fn binary(&mut self, bytes: &[u8]) {
        match wire::parse_binary(bytes) {
            Some(Inbound::Pad { index, pad }) if index < MAX_PORTS => self.pads[index] = pad,
            Some(Inbound::Net { from, payload }) => {
                if let Some(Session { mode: Some(Mode::Online(net)), .. }) = &self.session {
                    net.relay.borrow_mut().receive(from, payload);
                }
            }
            Some(Inbound::State(body)) => match (wire::decode_state(body, self.console.state_max_bytes), &mut self.session) {
                (Some(state), Some(session)) => session.pending_state = Some(state),
                (None, _) => self.error(None, "malformed machine state"),
                (_, None) => self.error(None, "no console booted"),
            },
            _ => self.error(None, "malformed binary message"),
        }
    }

    fn command(&mut self, command: Command) {
        match command {
            Command::Identify { id, bios: Some(bios), disc: None } => {
                match media::identify_bios(self.console, Path::new(&bios)) {
                    Ok(known) => self.send_event(&Event::Identity { id, bios: Some(&known.label), disc: None }),
                    Err(e) => self.error(Some(id), e.to_string()),
                }
            }
            Command::Identify { id, bios: None, disc: Some(disc) } => {
                match media::disc_identity(self.console, Path::new(&disc)) {
                    Ok(hash) => self.send_event(&Event::Identity { id, bios: None, disc: Some(hash) }),
                    Err(e) => self.error(Some(id), e.to_string()),
                }
            }
            Command::Identify { id, .. } => self.error(Some(id), "identify takes exactly one of bios or disc"),
            Command::Boot { bios, disc, players, card, clock, solo } => {
                self.boot(&bios, &disc, players, card, clock, solo.unwrap_or(false))
            }
            Command::Play { match_id, players, local, online, input_delay, from_state } => {
                self.play(Roster { match_id, players, local, input_delay, fps: 0, netcode: self.console.netcode }, online, from_state)
            }
            Command::Snapshot => self.snapshot(),
            Command::Pause => self.with_session(|s| s.paused = true),
            Command::Resume => self.with_session(|s| s.paused = false),
            Command::Reset => self.offline_only(|s| {
                s.machine.core.reset();
                Ok(())
            }),
            Command::SaveSlot { slot } => self.offline_only(|s| {
                let path = store::slot(s.disc_id.as_deref().ok_or("no saves without a card")?, slot)?;
                let mut state = Vec::new();
                s.machine.core.save_state(&mut state).map_err(|e| e.to_string())?;
                write_atomically(&path, &state).map_err(|e| e.to_string())
            }),
            Command::LoadSlot { slot } => self.offline_only(|s| {
                let path = store::slot(s.disc_id.as_deref().ok_or("no saves without a card")?, slot)?;
                let state = std::fs::read(&path).map_err(|e| e.to_string())?;
                s.machine.core.load_state(&state).map_err(|e| e.to_string())
            }),
            Command::Stop => {
                self.flush_card(true);
                self.send_event(&Event::Stopped);
                self.open = false;
            }
        }
    }

    fn with_session(&mut self, f: impl FnOnce(&mut Session)) {
        match &mut self.session {
            Some(session) => f(session),
            None => self.error(None, "no console booted"),
        }
    }

    /// Slots and resets would put one peer's machine out of step with the others: offline only.
    fn offline_only(&mut self, f: impl FnOnce(&mut Session) -> Result<(), String>) {
        let result = match &mut self.session {
            Some(session) if !matches!(session.mode, Some(Mode::Online(_))) => f(session),
            Some(_) => Err("not during an online match".into()),
            None => Err("no console booted".into()),
        };
        match result {
            Ok(()) => self.send_event(&Event::Saved),
            Err(e) => self.error(None, e),
        }
    }

    fn boot(&mut self, bios: &str, disc: &str, players: usize, card: Option<String>, clock: Option<u64>, solo: bool) {
        // Booting twice would load a second core into this process; the window starts a new host instead.
        if self.session.is_some() {
            return self.error(None, "already booted");
        }
        let booted = Machine::boot(Boot {
            console: self.console,
            bios: Path::new(bios),
            disc: Path::new(disc),
            players,
            clock: clock.unwrap_or_else(unix_now),
            solo,
            work_dir: &self.work_dir,
        });
        let mut machine = match booted {
            Ok(machine) => machine,
            Err(e) => return self.error(None, e),
        };
        let card_path = match card.as_deref().map(store::card).transpose() {
            Ok(path) => path,
            Err(e) => return self.error(None, e),
        };
        let mut card_written = Vec::new();
        if let Some(path) = &card_path {
            let ram = machine.core.save_ram();
            match std::fs::read(path) {
                Ok(saved) if saved.len() == ram.len() => ram.copy_from_slice(&saved),
                // A card of another size isn't this console's: leave it alone and start blank.
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return self.error(None, format!("reading the memory card: {e}")),
            }
            card_written = ram.to_vec();
        }
        let fps = machine.core.fps;
        let booted = Event::Booted { bios: &machine.bios_label, fps };
        self.send_event(&booted);
        self.session = Some(Session { machine, mode: None, paused: false, card_path, card_written, pending_state: None, disc_id: card, solo });
    }

    fn play(&mut self, mut roster: Roster, online: bool, from_state: bool) {
        let Some(session) = &mut self.session else { return self.error(None, "no console booted") };
        if session.solo && (online || from_state) {
            return self.error(None, "a solo machine plays alone");
        }
        if from_state {
            let Some(state) = session.pending_state.take() else { return self.error(None, "no machine state received") };
            let core = &mut session.machine.core;
            if let Err(e) = core.load_state(&state.core) {
                return self.error(None, e.to_string());
            }
            let ram = core.save_ram();
            if state.card.len() == ram.len() {
                ram.copy_from_slice(&state.card);
            }
        }
        if online {
            roster.fps = session.machine.core.fps.round() as usize;
            match Netplay::start(&roster) {
                Ok(net) => session.mode = Some(Mode::Online(net)),
                Err(e) => return self.error(None, format!("starting netplay: {e}")),
            }
        } else {
            session.mode = Some(Mode::Offline);
        }
        session.paused = false;
    }

    fn snapshot(&mut self) {
        let Some(session) = &mut self.session else { return self.error(None, "no console booted") };
        if session.solo {
            return self.error(None, "a solo machine plays alone");
        }
        let core = &mut session.machine.core;
        let mut state = Vec::new();
        if let Err(e) = core.save_state(&mut state) {
            return self.error(None, e.to_string());
        }
        let message = wire::encode_state(&state, core.save_ram());
        self.out.binary(message);
    }

    pub fn flush_card(&mut self, force: bool) {
        let Some(session) = &mut self.session else { return };
        let Some(path) = &session.card_path else { return };
        let ram = session.machine.core.save_ram();
        if ram == session.card_written.as_slice() && !force {
            return;
        }
        match write_atomically(path, ram) {
            Ok(()) => session.card_written = ram.to_vec(),
            Err(e) => {
                let message = format!("saving the memory card: {e}");
                self.error(None, message);
            }
        }
    }

    /// Runs one frame of real time; returns false when nothing ran (idle, paused or waiting).
    pub fn tick(&mut self) -> bool {
        let Some(session) = &mut self.session else { return false };
        if session.paused {
            return false;
        }
        let mut net_events = Vec::new();
        let ran = match &mut session.mode {
            None => return false,
            Some(Mode::Offline) => {
                session.machine.core.set_pads(&self.pads);
                session.machine.core.run_frame(true);
                true
            }
            Some(Mode::Online(net)) => {
                let core = &mut session.machine.core;
                let pads = &self.pads;
                // GGRS asserts on input it can't place; a peer's packets must not take this process down.
                let step = std::panic::catch_unwind(AssertUnwindSafe(|| {
                    net.poll();
                    let events = net.events();
                    (events, net.advance(core, pads))
                }));
                let Ok((events, advanced)) = step else {
                    session.mode = None;
                    self.error(None, "the online match ended: a peer sent data the session could not use");
                    return false;
                };
                net_events = events;
                let ran = match advanced {
                    Ok(()) => {
                        self.stats.rollback_max = self.stats.rollback_max.max(net.rollback_frames_last);
                        true
                    }
                    Err(Stall::Synchronizing | Stall::WaitingForPeers) => false,
                };
                let outgoing = std::mem::take(&mut net.relay.borrow_mut().outgoing);
                for (to, payload) in outgoing {
                    self.out.binary(wire::net_message(to, &payload));
                }
                ran
            }
        };
        for event in net_events {
            let message = match event {
                NetEvent::Synchronized(seat) => Event::Peer { seat, status: "synchronized" },
                NetEvent::Lagging(seat) => Event::Peer { seat, status: "lagging" },
                NetEvent::Resumed(seat) => Event::Peer { seat, status: "resumed" },
                NetEvent::Disconnected(seat) => Event::Peer { seat, status: "disconnected" },
                NetEvent::Desync { frame } => Event::Desync { frame },
            };
            self.send_event(&message);
        }
        if ran {
            self.present();
        }
        ran
    }

    fn present(&mut self) {
        let Some(session) = &mut self.session else { return };
        let core = &mut session.machine.core;
        let source_rate = core.sample_rate;
        core.take_audio(&mut self.audio_buf);
        if !self.audio_buf.is_empty() {
            self.out.sound(&self.audio_buf, source_rate);
        }
        let picture = core.with_picture(|p| {
            (p.serial != self.last_picture && p.width > 0)
                .then(|| (p.serial, wire::picture_message(p.width, p.height, pixel_format_byte(p.format), &p.pixels)))
        });
        if let Some((serial, message)) = picture {
            self.last_picture = serial;
            self.out.binary(message);
        }
    }

    /// Counts the frame `tick` just ran or held, for the stats the window hears.
    pub fn count_frame(&mut self, ran: bool) {
        if ran {
            self.stats.frames += 1;
            self.waiting = false;
        } else if !self.waiting {
            self.stats.stalled += 1;
            self.waiting = true;
        }
    }

    pub fn report_stats(&mut self, now: Instant) {
        let since = *self.stats.since.get_or_insert(now);
        let elapsed = now - since;
        if elapsed < STATS_INTERVAL {
            return;
        }
        let event = Event::Stats {
            fps: f64::from(self.stats.frames) / elapsed.as_secs_f64(),
            rollback_frames: self.stats.rollback_max,
            stalled_frames: self.stats.stalled,
        };
        self.stats = Stats { since: Some(now), ..Stats::default() };
        self.send_event(&event);
    }

    pub fn frame_time(&self) -> Option<Duration> {
        let session = self.session.as_ref()?;
        let pace = match &session.mode {
            None => return None,
            Some(Mode::Offline) => 1.0,
            Some(Mode::Online(net)) => net.pace(),
        };
        (!session.paused).then(|| Duration::from_secs_f64(pace / session.machine.core.fps))
    }

}

/// This machine's clock in Unix seconds, for a window that names no boot clock.
fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}
