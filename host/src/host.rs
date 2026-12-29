//! One game window's console session, whatever carries its messages: the desktop's helper speaks to
//! the window over a loopback WebSocket (`server.rs`), the browser's build over a Worker's messages
//! (`web.rs`). Both feed `Host` the window's messages, call `tick` once per frame of real time, and
//! deliver what it puts in its `Outbox`. Pacing belongs to them: `frame_time` says how long a frame is.

use std::io::{Read, Write};
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::ahead::RunAhead;
use crate::cheats;
use crate::consoles::{Console, Kind, CPU};
use crate::core::MAX_PORTS;
use crate::history::History;
use crate::machine::{Boot, Machine};
use crate::media;
use crate::netplay::{NetEvent, Netplay, Roster, Seat, Stall};
use crate::pad::{Motors, Pad};
use crate::savefile;
use crate::store;
use crate::settings::{self, Selection};
use crate::wire::{self, Command, Event, Inbound, SlotInfo, Waited};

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
    /// Plays from here on at `volume` (0 to 1), `queue_s` of sound behind the console.
    fn set_sound(&mut self, volume: f32, queue_s: f64);
    /// The window wants the sound as well, or no longer. Nothing to do where it gets it anyway.
    fn share_sound(&mut self, _on: bool) {}
    /// Whether the window took what it was sent: until then a new picture waits, and an even newer one replaces it.
    fn caught_up(&self) -> bool {
        true
    }
}

/// The picture the window shows: which of the core's it is, and what its pixels hash to.
#[derive(Clone, Copy, Default)]
struct SentPicture {
    serial: u64,
    digest: u64,
}

enum Mode {
    Offline,
    Online(Netplay),
}

/// How fast an offline console plays (`set-speed`).
#[derive(Clone, Copy)]
struct Speed {
    /// Frames emulated per frame of real time; only the last is drawn and heard, so sound never piles up.
    frames: u32,
    /// Frames of real time per emulated frame: above 1 in slow motion, whose sound plays stretched to fit.
    pace: f64,
}

impl Speed {
    const NORMAL: Speed = Speed { frames: 1, pace: 1.0 };

    fn of(speed: f64) -> Option<Speed> {
        // `contains` is false for NaN too.
        if !(wire::SPEED_MIN..=wire::SPEED_MAX).contains(&speed) {
            return None;
        }
        Some(if speed >= 1.0 { Speed { frames: speed.round() as u32, pace: 1.0 } } else { Speed { frames: 1, pace: 1.0 / speed } })
    }
}

struct Session {
    machine: Machine,
    mode: Option<Mode>,
    paused: bool,
    /// The host's memory card file; guests have none and never write one.
    card_path: Option<PathBuf>,
    /// The card as it was last written there; a guest's, as it was last sent to its owner.
    card_written: Vec<u8>,
    /// A peer's machine state waiting for the next `play { fromState }`.
    pending_state: Option<wire::MachineState>,
    /// The shape the window last heard; none before the first picture.
    aspect: Option<f32>,
    /// What the window last heard of each of its pads' motors.
    motors: [Motors; MAX_PORTS],
    /// The disc's identity the card and slots are named for; none for a guest.
    disc_id: Option<String>,
    /// Offline only, like everything below.
    speed: Speed,
    ahead: RunAhead,
    /// The recent past, on consoles that keep one.
    history: Option<History>,
    /// Running backwards through `history`, silent: the memory card as it was when that began.
    rewinding: Option<Vec<u8>>,
    /// The console as it was before the last slot loaded over it.
    before_load: Option<Vec<u8>>,
}

impl Session {
    /// Its console is this computer's alone: it never plays online, never takes a peer's state and never gives its own.
    fn is_solo(&self) -> bool {
        self.machine.runs.kind == Kind::Solo
    }
}

pub struct Host<O: Outbox> {
    pub out: O,
    console: &'static Console,
    work_dir: PathBuf,
    session: Option<Session>,
    pads: [Pad; MAX_PORTS],
    audio_buf: Vec<i16>,
    last_picture: SentPicture,
    stats: Stats,
    /// The current frame has waited for a peer: counted once in `stats.stalled`, however many tries it takes.
    waiting: bool,
    /// Cleared by `stop`: the transport closes once it has delivered what is queued.
    pub open: bool,
    /// The last `TAG_FILE`, for the `import-*` command that follows it.
    pending_file: Option<Vec<u8>>,
}

#[derive(Default)]
struct Stats {
    since: Option<Instant>,
    frames: u32,
    /// Frames that waited for a peer at least once.
    stalled: u32,
    rollback_max: usize,
    /// How long frames were held for each other machine's pads, by its address.
    waited: [Duration; MAX_PORTS],
    /// When the frame now held was last tried.
    held_since: Option<Instant>,
}

impl Stats {
    /// The frame waits for `machines` still, or again.
    fn hold(&mut self, machines: impl Iterator<Item = Seat>, now: Instant) {
        let since = self.held_since.replace(now).unwrap_or(now);
        for machine in machines {
            self.waited[usize::from(machine)] += now - since;
        }
    }
}

/// What a memory card of the wrong size is kept as, beside the new one.
const DAMAGED_CARD_EXTENSION: &str = "damaged";

/// Writes through a temporary file, on the disk before it takes the old one's name: neither a crash nor a power cut
/// leaves a half-written memory card.
fn write_atomically(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let temp = path.with_extension("tmp");
    let mut file = std::fs::File::create(&temp)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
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
            last_picture: SentPicture::default(),
            stats: Stats::default(),
            waiting: false,
            open: true,
            pending_file: None,
        }
    }

    pub fn hello(&mut self) {
        self.send_event(&Event::Hello { protocol: wire::PROTOCOL_VERSION, cpu: CPU });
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
            Some(Inbound::File(body)) if body.len() <= savefile::file_max_bytes(self.console.state_max_bytes) => {
                self.pending_file = Some(body.to_vec());
            }
            Some(Inbound::File(_)) => self.error(None, "file too large"),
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
            Command::Boot { bios, disc, players, card, clock, solo, kind, settings } => {
                let kind = kind.unwrap_or(if solo == Some(true) { Kind::Solo } else { Kind::Portable });
                self.boot(&bios, &disc, players, card, clock, kind, &settings)
            }
            Command::Settings { settings } => {
                let console = self.console;
                self.with_session(|s| {
                    s.machine.core.set_options(settings::live_options(console, s.machine.runs, &settings));
                    s.ahead.frames = settings::run_ahead(console, s.machine.runs.kind, &settings);
                });
            }
            Command::Sound { volume, queue_ms } => {
                let queue_ms = queue_ms.clamp(wire::SOUND_QUEUE_MIN_MS, wire::SOUND_QUEUE_MAX_MS);
                // `clamp` lets a NaN through; `max` takes the number.
                self.out.set_sound(volume.max(0.0).min(1.0), f64::from(queue_ms) / 1000.0);
            }
            Command::Play { match_id, players, local, machines, online, input_delay, from_state, kind } => {
                let machines = machines.unwrap_or_else(|| (0..players.min(MAX_PORTS) as Seat).collect());
                let netcode = self.console.netcode;
                self.play(Roster { match_id, players, local, machines, input_delay, fps: 0, netcode }, online, from_state, kind)
            }
            Command::Snapshot => self.snapshot(),
            Command::Pause => {
                self.with_session(|s| s.paused = true);
                self.tell_motors();
            }
            Command::Resume => self.with_session(|s| s.paused = false),
            Command::Reset => {
                let done = self.offline(|_, s| {
                    s.machine.core.reset();
                    Ok(())
                });
                self.answer(None, done);
            }
            Command::SaveSlot { slot, id } => {
                let done = self.offline(|console, s| save_slot(console, s, slot));
                self.answer(id, done);
            }
            Command::LoadSlot { slot, id } => {
                let done = self.offline(|console, s| load_slot(console, s, slot));
                self.answer(id, done);
            }
            Command::UndoLoad { id } => {
                let done = self.offline(|_, s| {
                    let state = s.before_load.take().ok_or("no load to undo")?;
                    load_over(s, &state)
                });
                self.answer(Some(id), done);
            }
            Command::SetSpeed { speed } => {
                let Some(speed) = Speed::of(speed) else { return self.error(None, "speed out of range") };
                if let Err(e) = self.offline(|_, s| {
                    s.speed = speed;
                    Ok(())
                }) {
                    self.error(None, e);
                }
            }
            Command::Rewind { on } => {
                let done = self.offline(|_, s| {
                    if on && s.history.is_none() {
                        return Err("this console can't rewind".into());
                    }
                    s.rewinding = on.then(|| s.machine.core.save_ram().to_vec());
                    Ok(())
                });
                if let Err(e) = done {
                    self.error(None, e);
                }
            }
            Command::ListSlots { id, disc } => self.list_slots(id, &disc),
            Command::DeleteSlot { id, disc, slot } => {
                let done = store::slot(&disc, slot).and_then(|path| match std::fs::remove_file(path) {
                    Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
                    _ => Ok(()),
                });
                self.answer(Some(id), done);
            }
            Command::ExportSlot { id, disc, slot } => {
                let file = store::slot(&disc, slot).and_then(|path| std::fs::read(path).map_err(|e| e.to_string()));
                self.send_file(id, file);
            }
            Command::ExportCard { id, disc } => {
                if self.session.as_ref().is_some_and(|s| s.disc_id.as_deref() == Some(disc.as_str())) {
                    self.flush_card(false);
                }
                let file = store::card(&disc).and_then(|path| std::fs::read(path).map_err(|e| e.to_string()));
                self.send_file(id, file);
            }
            Command::LoanedCard { id } => match self.loaned_card() {
                Ok(Some(card)) => self.send_file(id, Ok(card)),
                unchanged => self.answer(Some(id), unchanged.map(|_| ())),
            },
            Command::ImportSlot { id, disc, slot } => {
                let file = self.pending_file.take();
                let done = self.import_slot(file, &disc, slot);
                self.answer(Some(id), done);
            }
            Command::ImportCard { id, disc } => {
                let file = self.pending_file.take();
                let done = self.import_card(file, &disc);
                self.answer(Some(id), done);
            }
            Command::Cheats { id, codes } => self.set_cheats(id, &codes),
            Command::Redraw => {
                self.last_picture = SentPicture::default();
                self.deliver_picture();
            }
            Command::ShareSound { on } => self.out.share_sound(on),
            Command::Stop => self.stop(),
        }
    }

    fn stop(&mut self) {
        self.flush_card(true);
        self.send_event(&Event::Stopped);
        self.open = false;
    }

    fn with_session(&mut self, f: impl FnOnce(&mut Session)) {
        match &mut self.session {
            Some(session) => f(session),
            None => self.error(None, "no console booted"),
        }
    }

    /// Slots, resets, speed and rewind would put one peer's machine out of step with the others: offline only.
    fn offline(&mut self, f: impl FnOnce(&Console, &mut Session) -> Result<(), String>) -> Result<(), String> {
        match &mut self.session {
            Some(session) if !matches!(session.mode, Some(Mode::Online(_))) => f(self.console, session),
            Some(_) => Err("not during an online match".into()),
            None => Err("no console booted".into()),
        }
    }

    /// Says how a command that waits for its answer went: `saved`, or an `error` with its `id`.
    fn answer(&mut self, id: Option<u32>, done: Result<(), String>) {
        match done {
            Ok(()) => self.send_event(&Event::Saved { id }),
            Err(e) => self.error(id, e),
        }
    }

    fn send_file(&mut self, id: u32, file: Result<Vec<u8>, String>) {
        match file {
            Ok(bytes) => self.out.binary(wire::file_message(id, &bytes)),
            Err(e) => self.error(Some(id), e),
        }
    }

    /// Runs the `codes` this console can read, and says which it can't.
    fn set_cheats(&mut self, id: u32, codes: &[String]) {
        let mut refused = Vec::new();
        let done = self.offline(|console, s| {
            let mut read = Vec::with_capacity(codes.len());
            for (i, code) in codes.iter().enumerate() {
                match cheats::read(console.cheats, code).filter(|_| read.len() < cheats::CODES_MAX) {
                    Some(code) => read.push(code),
                    None => refused.push(i),
                }
            }
            s.machine.core.set_cheats(&read);
            Ok(())
        });
        match done {
            Ok(()) => self.send_event(&Event::Cheats { id, refused }),
            Err(e) => self.error(Some(id), e),
        }
    }

    /// The slots `disc` holds, each with its thumbnail first, then `slots` with their times. A file this version
    /// can't read is no save to offer, and is left alone.
    fn list_slots(&mut self, id: u32, disc: &str) {
        let mut slots = Vec::new();
        for slot in 0..=store::AUTO_SLOT {
            let path = match store::slot(disc, slot) {
                Ok(path) => path,
                Err(e) => return self.error(Some(id), e),
            };
            let Ok(head) = read_head(&path) else { continue };
            if let Ok(file) = savefile::read(&head, self.console.id, disc) {
                self.out.binary(wire::thumb_message(id, slot, &file.thumb));
                slots.push(SlotInfo { slot, saved_at: file.saved_at });
            }
        }
        self.send_event(&Event::Slots { id, slots });
    }

    fn import_slot(&self, file: Option<Vec<u8>>, disc: &str, slot: u8) -> Result<(), String> {
        let file = file.ok_or("no file received")?;
        // Inflating the state checks every byte of the file before it is kept.
        savefile::read(&file, self.console.id, disc)?.state(self.console.state_max_bytes)?;
        write_atomically(&store::slot(disc, slot)?, &file).map_err(|e| e.to_string())
    }

    fn import_card(&self, file: Option<Vec<u8>>, disc: &str) -> Result<(), String> {
        let file = file.ok_or("no file received")?;
        if file.len() != self.console.card_bytes {
            return Err("not a memory card of this console".into());
        }
        // The running console keeps its card in memory and would write over this one.
        if self.session.as_ref().is_some_and(|s| s.disc_id.as_deref() == Some(disc)) {
            return Err("not while this disc plays".into());
        }
        write_atomically(&store::card(disc)?, &file).map_err(|e| e.to_string())
    }

    fn boot(&mut self, bios: &str, disc: &str, players: usize, card: Option<String>, clock: Option<u64>, kind: Kind, settings: &Selection) {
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
            kind,
            settings,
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
                // What helpers up to 0.4.0 left for a PS1 game.
                Ok(saved) if saved.is_empty() => {}
                // A cut-short card may still be mended, and this file is about to be written over: it moves aside.
                Ok(_) => {
                    if let Err(e) = std::fs::rename(path, path.with_extension(DAMAGED_CARD_EXTENSION)) {
                        return self.error(None, format!("setting a damaged memory card aside: {e}"));
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return self.error(None, format!("reading the memory card: {e}")),
            }
            card_written = ram.to_vec();
        }
        let fps = machine.core.fps();
        let booted = Event::Booted { bios: &machine.bios_label, fps, rewind: self.console.rewind.is_some(), gpu: machine.gpu.as_deref() };
        self.send_event(&booted);
        self.session = Some(Session {
            machine,
            mode: None,
            paused: false,
            card_path,
            card_written,
            pending_state: None,
            aspect: None,
            motors: [Motors::default(); MAX_PORTS],
            disc_id: card,
            speed: Speed::NORMAL,
            ahead: RunAhead::by(settings::run_ahead(self.console, kind, settings)),
            history: None,
            rewinding: None,
            before_load: None,
        });
    }

    fn play(&mut self, mut roster: Roster, online: bool, from_state: bool, kind: Option<Kind>) {
        let Some(session) = &mut self.session else { return self.error(None, "no console booted") };
        if session.is_solo() && (online || from_state) {
            return self.error(None, "a solo machine plays alone");
        }
        if let Some(kind) = kind.filter(|kind| *kind != session.machine.runs.kind) {
            if kind == Kind::Solo || session.is_solo() {
                return self.error(None, "a console is solo from its boot to its end");
            }
            session.machine.share_as(self.console, kind);
        }
        if from_state {
            let Some(state) = session.pending_state.take() else { return self.error(None, "no machine state received") };
            // Exactly the machine that saved it, card included: the peer it came from plays on without loading.
            if let Err(e) = session.machine.core.restore(&state.core, &state.card) {
                return self.error(None, e.to_string());
            }
        }
        // What each number means changes with the roster: nothing held under the last one may play under this.
        self.pads = [Pad::default(); MAX_PORTS];
        if online {
            // Every peer runs the same machine, and a code only its owner has would part them.
            session.machine.core.set_cheats(&[]);
            roster.fps = session.machine.core.fps().round() as usize;
            match Netplay::start(&roster) {
                Ok(net) => session.mode = Some(Mode::Online(net)),
                Err(e) => return self.error(None, format!("starting netplay: {e}")),
            }
        } else {
            session.mode = Some(Mode::Offline);
        }
        session.speed = Speed::NORMAL;
        session.rewinding = None;
        session.before_load = None;
        // Only an offline console rewinds; its history starts with each play, so a match's past never carries over.
        session.history = match (&self.console.rewind, online) {
            (Some(spec), false) => Some(History::new(spec, session.machine.core.state_size())),
            _ => None,
        };
        session.paused = false;
    }

    fn snapshot(&mut self) {
        let Some(session) = &mut self.session else { return self.error(None, "no console booted") };
        if session.is_solo() {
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

    /// The card a guest's console plays on, if it changed since this was last asked.
    fn loaned_card(&mut self) -> Result<Option<Vec<u8>>, String> {
        let session = self.session.as_mut().ok_or("no console booted")?;
        if session.card_path.is_some() {
            return Err("this console's card is its own player's".into());
        }
        let card = session.machine.core.save_ram();
        if card == session.card_written.as_slice() {
            return Ok(None);
        }
        session.card_written = card.to_vec();
        Ok(Some(card.to_vec()))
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
            Some(Mode::Offline) => play_offline(session, &self.pads),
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
                        self.stats.held_since = None;
                        true
                    }
                    Err(Stall::WaitingForPeers) => {
                        self.stats.hold(net.awaited(), Instant::now());
                        false
                    }
                    // Everyone waits for everyone.
                    Err(Stall::Synchronizing) => false,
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
            self.tell_motors();
            self.present();
        }
        if self.session.as_ref().is_some_and(|s| s.machine.core.lost_gpu()) {
            // The game would go on unseen: better to say so, with its card saved.
            self.error(None, "the GPU stopped answering");
            self.stop();
        }
        ran
    }

    /// Tells the window of each of its pads whose motors the last frame changed. Nothing shakes while the game
    /// stands still or runs backwards.
    fn tell_motors(&mut self) {
        let Some(session) = &mut self.session else { return };
        let ports = if session.paused || session.rewinding.is_some() { [Motors::default(); MAX_PORTS] } else { session.machine.core.motors() };
        let mut changed = Vec::new();
        for (pad, heard) in session.motors.iter_mut().enumerate() {
            let port = match &session.mode {
                Some(Mode::Online(net)) => net.local().get(pad).map(|seat| usize::from(*seat)),
                _ => Some(pad),
            };
            let motors = port.map_or(Motors::default(), |port| ports[port]);
            if std::mem::replace(heard, motors) != motors {
                changed.push(Event::Rumble { pad, strong: motors.strong, weak: motors.weak });
            }
        }
        for event in &changed {
            self.send_event(event);
        }
    }

    fn present(&mut self) {
        let Some(session) = &mut self.session else { return };
        let core = &mut session.machine.core;
        let rate = core.sample_rate() / session.speed.pace;
        core.take_audio(&mut self.audio_buf);
        if !self.audio_buf.is_empty() && session.rewinding.is_none() {
            self.out.sound(&self.audio_buf, rate);
        }
        self.deliver_picture();
    }

    /// Sends the picture that is ready, if one is. A core that draws on the GPU finishes its picture a little after
    /// its frame: true says one is still coming, for the transport to call again while it waits for the next frame.
    pub fn deliver_picture(&mut self) -> bool {
        let Some(session) = &mut self.session else { return false };
        let core = &mut session.machine.core;
        let coming = core.collect_picture(false);
        if !self.out.caught_up() {
            return coming;
        }
        let shown = self.last_picture;
        let picture = core.with_picture(|p| {
            if p.serial == shown.serial || p.width == 0 {
                return None;
            }
            // Many games draw every second or third frame, and the console shows each again meanwhile: the window has
            // it already, and a large one costs more to send than to recognise.
            let digest = xxhash_rust::xxh3::xxh3_64_with_seed(&p.pixels, u64::from(p.width));
            let message = (digest != shown.digest).then(|| wire::picture_message(p.width, p.height, wire::pixel_format_byte(p.format), &p.pixels));
            Some((SentPicture { serial: p.serial, digest }, message))
        });
        let aspect = core.aspect();
        if let Some((sent, message)) = picture {
            self.last_picture = sent;
            let Some(message) = message else { return coming };
            if session.aspect.replace(aspect) != Some(aspect) {
                self.send_event(&Event::Aspect { ratio: aspect });
            }
            self.out.binary(message);
        }
        coming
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
        let waited = self.stats.waited.iter().enumerate().filter(|(_, held)| !held.is_zero());
        let event = Event::Stats {
            fps: f64::from(self.stats.frames) / elapsed.as_secs_f64(),
            rollback_frames: self.stats.rollback_max,
            stalled_frames: self.stats.stalled,
            waited: waited.map(|(seat, held)| Waited { seat: seat as Seat, ms: held.as_millis() as u32 }).collect(),
        };
        self.stats = Stats { since: Some(now), held_since: self.stats.held_since, ..Stats::default() };
        self.send_event(&event);
    }

    pub fn frame_time(&self) -> Option<Duration> {
        let session = self.session.as_ref()?;
        let pace = match &session.mode {
            None => return None,
            Some(Mode::Offline) => session.speed.pace,
            Some(Mode::Online(net)) => net.pace(),
        };
        (!session.paused).then(|| Duration::from_secs_f64(pace / session.machine.core.fps()))
    }

}

/// One frame of real time offline: `speed.frames` frames forward, or one step back while rewinding. True when the
/// frame's time was spent, even holding still at the start of the history.
fn play_offline(session: &mut Session, pads: &[Pad]) -> bool {
    let core = &mut session.machine.core;
    if let Some(card) = &session.rewinding {
        let Some(state) = session.history.as_mut().and_then(History::step_back) else { return true };
        // The history holds states this core saved a moment ago; one it refuses leaves the console where it was.
        if core.load_state(state).is_ok() {
            // Draws the moment it went back to.
            core.run_frame(true);
            // The card stays as the player left it, whatever that frame wrote on it the first time.
            core.save_ram().copy_from_slice(card);
        }
        return true;
    }
    core.set_pads(pads);
    let frames = session.speed.frames;
    let frame_time = Duration::from_secs_f64(1.0 / core.fps());
    for frame in 1..=frames {
        let started = Instant::now();
        // Fast forward shows one frame in several: there is no answer to bring forward.
        if frames > 1 {
            core.run_frame(frame == frames);
        } else if session.ahead.run_frame(core).is_err() {
            // It just saved the state it can't load: left ahead of itself, it plays on from there.
            session.ahead.frames = 0;
        }
        if let Some(history) = &mut session.history
            && let Some(buffer) = history.frame_played(busy(started.elapsed(), frame_time))
            && core.save_state(buffer).is_ok()
        {
            history.commit();
        }
    }
    true
}

/// Whether a frame that took `took` leaves too little of its `frame_time` to also save the machine's state: a PS2's
/// takes about a third of it.
pub fn busy(took: Duration, frame_time: Duration) -> bool {
    took > frame_time / 2
}

fn save_slot(console: &Console, session: &mut Session, slot: u8) -> Result<(), String> {
    let disc = session.disc_id.as_deref().ok_or("no saves without a card")?;
    let path = store::slot(disc, slot)?;
    let core = &mut session.machine.core;
    let mut state = Vec::new();
    core.save_state(&mut state).map_err(|e| e.to_string())?;
    let thumb = core.with_picture(savefile::thumbnail);
    write_atomically(&path, &savefile::encode(console.id, disc, unix_now(), &thumb, &state)).map_err(|e| e.to_string())
}

fn load_slot(console: &Console, session: &mut Session, slot: u8) -> Result<(), String> {
    let disc = session.disc_id.as_deref().ok_or("no saves without a card")?;
    let file = std::fs::read(store::slot(disc, slot)?).map_err(|e| e.to_string())?;
    let state = savefile::read(&file, console.id, disc)?.state(console.state_max_bytes)?;
    load_over(session, &state)
}

/// Loads `state` and keeps the moment it replaces, for `undo-load`.
fn load_over(session: &mut Session, state: &[u8]) -> Result<(), String> {
    let core = &mut session.machine.core;
    let mut replaced = Vec::new();
    core.save_state(&mut replaced).map_err(|e| e.to_string())?;
    core.load_state(state).map_err(|e| e.to_string())?;
    session.before_load = Some(replaced);
    Ok(())
}

/// A slot file's first bytes: enough for its header and thumbnail, without reading a state of tens of megabytes.
fn read_head(path: &Path) -> std::io::Result<Vec<u8>> {
    let mut head = Vec::new();
    std::fs::File::open(path)?.take(savefile::HEAD_MAX_BYTES as u64).read_to_end(&mut head)?;
    Ok(head)
}

/// This machine's clock in Unix seconds, for a window that names no boot clock.
fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}
