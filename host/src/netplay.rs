//! Netplay between players who each run the same console on the same disc.
//!
//! GGRS runs it: with rollback it decides when to save, load and replay; in lockstep (a console
//! whose state is too big to save every frame) it holds each frame until every pad has arrived.
//! Its packets travel through the game window, which carries them over the Amity call's `fast`
//! data channel. A machine may play several seats (controller ports); its peers name it by the lowest
//! of them, the only address the two sides need to agree on.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::time::{Duration, Instant};

use ggrs::{
    DesyncDetection, GgrsError, GgrsEvent, GgrsRequest, Message, NonBlockingSocket, P2PSession, PlayerType,
    PredictRepeatLast, SessionBuilder, SessionState,
};

use crate::consoles::Netcode;
use crate::core::Core;
use crate::machine::state_checksum;
use crate::pad::Pad;
use crate::place::Place;

/// A controller port, 0-based; a machine's lowest one is also how its peers address it.
pub type Seat = u8;

pub struct RewindConfig;

impl ggrs::Config for RewindConfig {
    type Input = Pad;
    type InputPredictor = PredictRepeatLast;
    /// The frame whose state sits in `StateRing`; the bytes never go through GGRS.
    type State = ggrs::Frame;
    type Address = Seat;
}

/// Frames a peer may run ahead of the last confirmed input. Replaying 8 frames costs about
/// 9 ms on a PS1 (1.07 ms a frame, measured by `bench`), which still fits one 16.7 ms frame.
const MAX_PREDICTION_FRAMES: usize = 8;
/// A step that takes this much of a frame leaves the machine no time for the rest of it (the picture, the sound).
const STEP_BUDGET: f64 = 0.8;
/// Steps a slow machine may leave its peers' packets unread for: their pads then correct its guesses at most two frames
/// later than they could, well inside `MAX_PREDICTION_FRAMES`.
const HOLD_MAX_STEPS: u32 = 2;
/// Peers compare state checksums this often (frames): twice a second at 60 fps.
const DESYNC_CHECK_INTERVAL_FRAMES: u32 = 30;
/// Silence after which a peer is dropped and its port goes idle.
const DISCONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// Silence after which the window is told a peer is lagging.
const DISCONNECT_NOTIFY_DELAY: Duration = Duration::from_millis(1500);
/// Frame stretch per frame of lead over the slowest peer, and its cap: 1 % a frame up to 5 %.
const SLOWDOWN_PER_FRAME_AHEAD: f64 = 0.01;
const MAX_SLOWDOWN: f64 = 0.05;
/// Upper bound for the window's requested input delay, 133 ms. Rollback asks for 6 at most (above
/// that, predicting is the better trade); lockstep needs the one-way trip and a frame to keep full
/// speed, so 8 cover a round trip of 230 ms.
pub const MAX_INPUT_DELAY_FRAMES: usize = 8;
/// In lockstep, peers compare a hash of the console's RAM this often (frames): every 2 s at
/// 60 fps. GGRS compares only states it saved, and lockstep saves none; hashing a PS2's 32 MiB
/// takes about 2 ms, too much for every frame.
const RAM_CHECK_INTERVAL_FRAMES: i32 = 120;
/// RAM hashes kept for comparison, ours and each peer's: 16 s of lead at the interval above,
/// far more than lockstep allows a peer.
const RAM_CHECKS_KEPT: usize = 8;

/// The first byte after the match id: what the rest of a relayed packet is.
const PACKET_GGRS: u8 = 0;
const PACKET_RAM_CHECK: u8 = 1;
/// A RAM check's body: the frame (i32) and the hash (u128), little-endian.
const RAM_CHECK_BYTES: usize = 4 + 16;

/// GGRS packets waiting to leave, and those that arrived, shared with the socket GGRS owns.
/// Every packet starts with the match it belongs to: after a restart, packets of the old match
/// are still in flight, and GGRS must never see them.
pub struct Relay {
    match_id: u32,
    /// The other machines, by address.
    peers: Vec<Seat>,
    pub outgoing: Vec<(Seat, Vec<u8>)>,
    incoming: Vec<(Seat, Message)>,
    /// Steps for which GGRS isn't given what arrived (`steps_to_hold`).
    held: u32,
    /// Peers' RAM hashes not yet compared with ours, newest last.
    ram_checks: VecDeque<RamCheck>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RamCheck {
    seat: Seat,
    frame: i32,
    hash: u128,
}

impl Relay {
    /// A packet the game window received from the peer at `from`. Peers are untrusted: a packet
    /// from an address no other machine has, of another match, or that doesn't parse is dropped.
    pub fn receive(&mut self, from: Seat, bytes: &[u8]) {
        if !self.peers.contains(&from) {
            return;
        }
        let Some((match_id, rest)) = bytes.split_first_chunk::<4>() else { return };
        if u32::from_le_bytes(*match_id) != self.match_id {
            return;
        }
        let Some((&kind, body)) = rest.split_first() else { return };
        match kind {
            PACKET_GGRS => {
                if let Ok(message) = bincode::deserialize::<Message>(body) {
                    self.incoming.push((from, message));
                }
            }
            PACKET_RAM_CHECK => {
                let Ok(body) = <&[u8; RAM_CHECK_BYTES]>::try_from(body) else { return };
                let (frame, hash) = body.split_at(4);
                let frame = i32::from_le_bytes(frame.try_into().expect("4 bytes"));
                let hash = u128::from_le_bytes(hash.try_into().expect("16 bytes"));
                if self.ram_checks.len() >= RAM_CHECKS_KEPT * self.peers.len() {
                    self.ram_checks.pop_front();
                }
                self.ram_checks.push_back(RamCheck { seat: from, frame, hash });
            }
            _ => {}
        }
    }

    fn packet(&self, kind: u8) -> Vec<u8> {
        let mut bytes = self.match_id.to_le_bytes().to_vec();
        bytes.push(kind);
        bytes
    }

    /// Sends this machine's RAM hash at `frame` to every other.
    fn send_ram_check(&mut self, frame: i32, hash: u128) {
        let mut bytes = self.packet(PACKET_RAM_CHECK);
        bytes.extend_from_slice(&frame.to_le_bytes());
        bytes.extend_from_slice(&hash.to_le_bytes());
        for peer in &self.peers {
            self.outgoing.push((*peer, bytes.clone()));
        }
    }
}

struct RelaySocket(Rc<RefCell<Relay>>);

impl NonBlockingSocket<Seat> for RelaySocket {
    fn send_to(&mut self, msg: &Message, addr: &Seat) {
        let mut relay = self.0.borrow_mut();
        let mut bytes = relay.packet(PACKET_GGRS);
        bincode::serialize_into(&mut bytes, msg).expect("GGRS messages serialize");
        relay.outgoing.push((*addr, bytes));
    }

    fn receive_all_messages(&mut self) -> Vec<(Seat, Message)> {
        let mut relay = self.0.borrow_mut();
        if relay.held > 0 {
            return Vec::new();
        }
        std::mem::take(&mut relay.incoming)
    }
}

/// How many steps to let the peers' packets wait after one that took `took` of a `frame`. A step replays every frame since
/// the first wrong guess, and in a match of four one is wrong almost every frame: a machine too slow to replay five
/// frames sixty times a second can still replay seven, twenty times.
fn steps_to_hold(took: Duration, frame: Duration) -> u32 {
    let budgets = took.as_secs_f64() / (frame.as_secs_f64() * STEP_BUDGET);
    (budgets as u32).min(HOLD_MAX_STEPS)
}

/// The places kept for rollback, one buffer per frame GGRS may still load, reused forever:
/// a PS1 state is 4.3 MB, and allocating one per frame would churn 260 MB/s.
struct StateRing {
    slots: Vec<Place>,
}

impl StateRing {
    fn new() -> Self {
        // GGRS loads at most MAX_PREDICTION_FRAMES back, plus the frame it is on.
        StateRing { slots: vec![Place::default(); MAX_PREDICTION_FRAMES + 2] }
    }

    fn slot(&mut self, frame: ggrs::Frame) -> &mut Place {
        let len = self.slots.len();
        &mut self.slots[frame.rem_euclid(len as i32) as usize]
    }
}

pub struct Roster {
    /// Chosen by the match's host and the same on every peer; a restart takes a new one.
    pub match_id: u32,
    pub players: usize,
    /// Seats played on this machine (usually one).
    pub local: Vec<Seat>,
    /// For each seat, the address of the machine that plays it: the lowest of that machine's seats.
    pub machines: Vec<Seat>,
    pub input_delay: usize,
    pub fps: usize,
    pub netcode: Netcode,
}

impl Roster {
    /// The other machines' addresses, or why the roster doesn't hold up: every peer must read the same one from it.
    fn peers(&self) -> Result<Vec<Seat>, GgrsError> {
        let invalid = |info: &str| GgrsError::InvalidRequest { info: info.to_owned() };
        if self.machines.len() != self.players {
            return Err(invalid("a machine for every seat"));
        }
        if self.local.is_empty() || self.local.iter().any(|seat| usize::from(*seat) >= self.players) {
            return Err(invalid("local seats within the match"));
        }
        let mut peers = Vec::new();
        for (seat, machine) in self.machines.iter().enumerate() {
            let lowest = self.machines.iter().position(|m| m == machine).unwrap_or(seat);
            if usize::from(*machine) != lowest {
                return Err(invalid("a machine is named by its lowest seat"));
            }
            if self.local.contains(&(seat as Seat)) != self.local.contains(machine) {
                return Err(invalid("a machine's seats are all here or all away"));
            }
            if lowest == seat && !self.local.contains(machine) {
                peers.push(*machine);
            }
        }
        Ok(peers)
    }
}

/// What happened in the session that the game window should know about. A peer is named by its machine's address.
#[derive(Debug)]
pub enum NetEvent {
    Synchronized(Seat),
    Lagging(Seat),
    Resumed(Seat),
    Disconnected(Seat),
    Desync { frame: i32 },
}

pub struct Netplay {
    session: P2PSession<RewindConfig>,
    pub relay: Rc<RefCell<Relay>>,
    local: Vec<Seat>,
    states: StateRing,
    pads: Vec<Pad>,
    pub rollback_frames_last: usize,
    netcode: Netcode,
    /// The other machines, by address.
    peers: Vec<Seat>,
    /// How long a frame lasts.
    frame_time: Duration,
    /// Frames run so far; in lockstep every one is final.
    frame: i32,
    /// This machine's RAM hashes in lockstep, newest last.
    ram_checks: VecDeque<(i32, u128)>,
}

/// Why a frame did not advance.
pub enum Stall {
    Synchronizing,
    WaitingForPeers,
}

impl Netplay {
    pub fn start(roster: &Roster) -> Result<Netplay, GgrsError> {
        let peers = roster.peers()?;
        let relay = Rc::new(RefCell::new(Relay {
            match_id: roster.match_id,
            peers: peers.clone(),
            outgoing: Vec::new(),
            incoming: Vec::new(),
            held: 0,
            ram_checks: VecDeque::new(),
        }));
        let (max_prediction, desync_detection) = match roster.netcode {
            Netcode::Rollback => (MAX_PREDICTION_FRAMES, DesyncDetection::On { interval: DESYNC_CHECK_INTERVAL_FRAMES }),
            // Lockstep saves no state for GGRS to hash: `check_ram` compares instead.
            Netcode::Lockstep => (0, DesyncDetection::Off),
        };
        let mut builder = SessionBuilder::<RewindConfig>::new()
            .with_num_players(roster.players)?
            .with_max_prediction_window(max_prediction)
            .with_input_delay(roster.input_delay.min(MAX_INPUT_DELAY_FRAMES))
            .with_desync_detection_mode(desync_detection)
            .with_disconnect_timeout(DISCONNECT_TIMEOUT)
            .with_disconnect_notify_delay(DISCONNECT_NOTIFY_DELAY)
            .with_fps(roster.fps)?;
        for (seat, machine) in roster.machines.iter().enumerate() {
            let player = if roster.local.contains(machine) { PlayerType::Local } else { PlayerType::Remote(*machine) };
            builder = builder.add_player(player, seat)?;
        }
        let session = builder.start_p2p_session(RelaySocket(relay.clone()))?;
        Ok(Netplay {
            session,
            relay,
            local: roster.local.clone(),
            states: StateRing::new(),
            pads: Vec::with_capacity(roster.players),
            rollback_frames_last: 0,
            netcode: roster.netcode,
            peers,
            frame_time: Duration::from_secs_f64(1.0 / roster.fps as f64),
            frame: 0,
            ram_checks: VecDeque::with_capacity(RAM_CHECKS_KEPT),
        })
    }

    /// How much longer than nominal this machine's frames should last: a machine ahead of its
    /// peers slows down by up to `MAX_SLOWDOWN` until they catch up, too little to see or hear.
    pub fn pace(&self) -> f64 {
        let ahead = self.session.frames_ahead().max(0) as f64;
        1.0 + (ahead * SLOWDOWN_PER_FRAME_AHEAD).min(MAX_SLOWDOWN)
    }

    pub fn poll(&mut self) {
        self.session.poll_remote_clients();
    }

    pub fn events(&mut self) -> Vec<NetEvent> {
        let desync = self.compare_ram_checks().map(|frame| NetEvent::Desync { frame });
        self.session
            .events()
            .filter_map(|event| match event {
                GgrsEvent::Synchronized { addr } => Some(NetEvent::Synchronized(addr)),
                GgrsEvent::NetworkInterrupted { addr, .. } => Some(NetEvent::Lagging(addr)),
                GgrsEvent::NetworkResumed { addr } => Some(NetEvent::Resumed(addr)),
                GgrsEvent::Disconnected { addr } => Some(NetEvent::Disconnected(addr)),
                GgrsEvent::DesyncDetected { frame, .. } => Some(NetEvent::Desync { frame }),
                // Handled smoothly by `pace` instead of skipping whole frames, which shows as a hitch.
                GgrsEvent::WaitRecommendation { .. } => None,
                GgrsEvent::Synchronizing { .. } => None,
            })
            .chain(desync)
            .collect()
    }

    /// The first frame a peer's RAM hash disagrees with ours, if any. A peer's hash for a frame
    /// this machine hasn't reached waits; any other is compared (when we still hold ours) and dropped.
    fn compare_ram_checks(&mut self) -> Option<i32> {
        let mut desync: Option<i32> = None;
        self.relay.borrow_mut().ram_checks.retain(|check| {
            if check.frame > self.frame {
                return true;
            }
            let ours = self.ram_checks.iter().find(|(frame, _)| *frame == check.frame);
            if ours.is_some_and(|(_, hash)| *hash != check.hash) {
                desync = Some(desync.map_or(check.frame, |f| f.min(check.frame)));
            }
            false
        });
        desync
    }

    /// Lockstep only: hashes the console's RAM on every interval frame and tells the peers.
    fn check_ram(&mut self, core: &Core) {
        if self.netcode != Netcode::Lockstep || self.frame % RAM_CHECK_INTERVAL_FRAMES != 0 {
            return;
        }
        let hash = xxhash_rust::xxh3::xxh3_128(core.system_ram());
        if self.ram_checks.len() == RAM_CHECKS_KEPT {
            self.ram_checks.pop_front();
        }
        self.ram_checks.push_back((self.frame, hash));
        self.relay.borrow_mut().send_ram_check(self.frame, hash);
    }

    /// The ports of this computer's pads, in the order the window numbers them.
    pub fn local(&self) -> &[Seat] {
        &self.local
    }

    /// The machines a held frame waits for: those whose pads are the furthest behind. One that only waits for another
    /// itself has sent more than that other.
    pub fn awaited(&self) -> impl Iterator<Item = Seat> + '_ {
        let heard = |peer: &Seat| self.session.last_received_frame(usize::from(*peer));
        let furthest = self.peers.iter().filter_map(heard).min();
        self.peers.iter().copied().filter(move |peer| furthest.is_some() && heard(peer) == furthest)
    }

    /// Advances one frame of real time: hands GGRS this machine's pads, then saves, loads and
    /// replays as it asks. Only the newest frame is drawn and heard. A machine this takes too long on reads its peers'
    /// packets less often from then on, and so corrects several guesses at once.
    pub fn advance(&mut self, core: &mut Core, local_pads: &[Pad]) -> Result<(), Stall> {
        let started = Instant::now();
        let advanced = self.step(core, local_pads);
        let mut relay = self.relay.borrow_mut();
        relay.held = match advanced {
            // It waits for a pad that may be here already.
            Err(_) => 0,
            Ok(()) if relay.held > 0 => relay.held - 1,
            Ok(()) if self.netcode == Netcode::Rollback => steps_to_hold(started.elapsed(), self.frame_time),
            Ok(()) => 0,
        };
        advanced
    }

    fn step(&mut self, core: &mut Core, local_pads: &[Pad]) -> Result<(), Stall> {
        if self.session.current_state() != SessionState::Running {
            return Err(Stall::Synchronizing);
        }
        for (i, seat) in self.local.iter().enumerate() {
            let pad = local_pads.get(i).copied().unwrap_or_default();
            // Only fails for a handle that isn't local, and `local` is exactly the local handles.
            self.session.add_local_input(usize::from(*seat), pad).expect("local seat");
        }
        let frame_before = self.session.current_frame();
        let requests = match self.session.advance_frame() {
            Ok(requests) => requests,
            Err(GgrsError::PredictionThreshold) | Err(GgrsError::NotSynchronized) => return Err(Stall::WaitingForPeers),
            Err(e) => panic!("GGRS rejected a well-formed frame: {e}"),
        };
        // Lockstep hands back nothing until every peer's pad for the frame is in.
        if requests.is_empty() {
            return Err(Stall::WaitingForPeers);
        }
        let advances = requests.iter().filter(|r| matches!(r, GgrsRequest::AdvanceFrame { .. })).count();
        // As far ahead of its peers as it may guess, a rollback session only corrects the frames already played.
        let moved = self.session.current_frame() != frame_before;
        self.rollback_frames_last = advances - usize::from(moved);
        let mut advanced = 0;
        for request in requests {
            match request {
                GgrsRequest::SaveGameState { cell, frame } => {
                    let saved = self.states.slot(frame);
                    saved.keep(core).expect("the core saves its state");
                    // Peers compare only these frames, and hashing 4 MB takes about as long as saving them.
                    let compared = frame % DESYNC_CHECK_INTERVAL_FRAMES as i32 == 0;
                    cell.save(frame, Some(frame), compared.then(|| state_checksum(&saved.state)));
                }
                GgrsRequest::LoadGameState { cell, frame } => {
                    let loaded = cell.load().expect("GGRS loads only frames it saved");
                    debug_assert_eq!(loaded, frame);
                    self.states.slot(loaded).go_back(core).expect("the core loads its own state");
                }
                GgrsRequest::AdvanceFrame { inputs } => {
                    advanced += 1;
                    self.pads.clear();
                    self.pads.extend(inputs.iter().map(|(pad, _)| *pad));
                    core.set_pads(&self.pads);
                    core.run_frame(moved && advanced == advances);
                    if self.netcode == Netcode::Lockstep {
                        self.frame += 1;
                        self.check_ram(core);
                    }
                }
            }
        }
        // GGRS queues the pads this frame added and sends them on its next poll: poll now, so they
        // leave this tick rather than the next, a frame earlier for every peer waiting on them.
        self.session.poll_remote_clients();
        if moved { Ok(()) } else { Err(Stall::WaitingForPeers) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lockstep(local: Seat) -> Netplay {
        Netplay::start(&roster(&[local], &[0, 1])).expect("a two-seat session starts")
    }

    fn roster(local: &[Seat], machines: &[Seat]) -> Roster {
        Roster {
            match_id: 7,
            players: machines.len(),
            local: local.to_vec(),
            machines: machines.to_vec(),
            input_delay: 2,
            fps: 60,
            netcode: Netcode::Lockstep,
        }
    }

    #[test]
    fn a_machine_with_several_seats_is_one_peer() {
        assert_eq!(roster(&[1], &[0, 1, 0, 3]).peers().unwrap(), [0, 3]);
        assert_eq!(roster(&[0, 2], &[0, 1, 0, 3]).peers().unwrap(), [1, 3]);
    }

    /// Three machines find each other and play; then the last goes silent, and both others name it, though neither has the
    /// other's next pad either.
    #[test]
    fn a_match_waits_for_the_machine_whose_pads_are_missing() {
        const TICKS: usize = 200;
        let mut nets = [0, 1, 2].map(|local| Netplay::start(&roster(&[local], &[0, 1, 2])).unwrap());
        for tick in 0..TICKS {
            let playing = if tick < TICKS / 2 { 3 } else { 2 };
            for i in 0..playing {
                nets[i].poll();
                if nets[i].session.current_state() == SessionState::Running {
                    nets[i].session.add_local_input(i, Pad::default()).unwrap();
                    nets[i].session.advance_frame().unwrap();
                    nets[i].session.poll_remote_clients();
                }
                let sent = std::mem::take(&mut nets[i].relay.borrow_mut().outgoing);
                for (to, bytes) in sent {
                    nets[usize::from(to)].relay.borrow_mut().receive(i as Seat, &bytes);
                }
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(nets[0].session.current_frame() > 0);
        for net in &nets[..2] {
            assert_eq!(net.awaited().collect::<Vec<_>>(), [2]);
        }
    }

    #[test]
    fn a_roster_peers_could_read_differently_is_refused() {
        for (local, machines) in [(&[0][..], &[0, 1, 0][..]), (&[0], &[0, 2, 2]), (&[2], &[0, 1]), (&[], &[0, 1])] {
            assert!(Netplay::start(&roster(local, machines)).is_err(), "{local:?} {machines:?}");
        }
        let short = Roster { players: 3, ..roster(&[0], &[0, 1]) };
        assert!(Netplay::start(&short).is_err());
    }

    /// Plays two machines tick by tick, each packet `trip` ticks on its way, and returns the pads of every frame each ran.
    fn play(nets: &mut [Netplay; 2], held: impl Fn(usize) -> Pad, ticks: usize, trip: usize) -> [Vec<Vec<Pad>>; 2] {
        let mut heard: [Vec<Vec<Pad>>; 2] = Default::default();
        let mut under_way: VecDeque<(usize, usize, Vec<u8>)> = VecDeque::new();
        for tick in 0..ticks {
            while under_way.front().is_some_and(|(due, ..)| *due <= tick) {
                let (_, to, bytes) = under_way.pop_front().expect("a packet is due");
                let from = nets[1 - to].local[0];
                nets[to].relay.borrow_mut().receive(from, &bytes);
            }
            for i in 0..nets.len() {
                nets[i].poll();
                if nets[i].session.current_state() == SessionState::Running {
                    for seat in nets[i].local.clone() {
                        nets[i].session.add_local_input(usize::from(seat), held(seat.into())).unwrap();
                    }
                    for request in nets[i].session.advance_frame().unwrap_or_default() {
                        if let GgrsRequest::AdvanceFrame { inputs } = request {
                            heard[i].push(inputs.iter().map(|(pad, _)| *pad).collect());
                        }
                    }
                }
                let sent = std::mem::take(&mut nets[i].relay.borrow_mut().outgoing);
                for (to, bytes) in sent {
                    assert_eq!(to, nets[1 - i].local[0]);
                    under_way.push_back((tick + trip, 1 - i, bytes));
                }
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        heard
    }

    /// Pads that take half the input delay to arrive are always there in time: lockstep waits for nobody. It did while a
    /// peer dropped every packet sent before its last confirmation had made the trip back.
    #[test]
    fn lockstep_keeps_time_while_the_trip_fits_the_input_delay() {
        const TICKS: usize = 400;
        /// Ticks for the peers to find each other and to queue the first pads.
        const START_TICKS: usize = 80;
        let mut nets = [0, 1].map(|local| Netplay::start(&Roster { input_delay: 6, ..roster(&[local], &[0, 1]) }).unwrap());
        for heard in play(&mut nets, |_| Pad::default(), TICKS, 3) {
            assert!(heard.len() >= TICKS - START_TICKS, "{} frames in {TICKS} ticks", heard.len());
        }
    }

    /// Two machines, three seats: every pad reaches both in the seat it was played on.
    #[test]
    fn pads_of_two_players_on_one_machine_reach_their_own_seats() {
        let machines = [0, 1, 0];
        let mut nets = [&[0, 2][..], &[1]].map(|local| Netplay::start(&roster(local, &machines)).unwrap());
        let held = |seat: usize| Pad { buttons: 1 << seat, ..Pad::default() };
        let heard = play(&mut nets, held, 200, 0);
        for heard in &heard {
            assert_eq!(heard.last(), Some(&vec![held(0), held(1), held(2)]));
        }
    }

    #[test]
    fn only_a_machine_that_cannot_keep_up_lets_packets_wait() {
        let frame = Duration::from_millis(16);
        let held = [4, 12, 13, 26, 200].map(|ms| steps_to_hold(Duration::from_millis(ms), frame));
        assert_eq!(held, [0, 0, 1, 2, HOLD_MAX_STEPS]);
    }

    /// Packets held back reach the session later, none of them lost.
    #[test]
    fn packets_wait_while_held() {
        let net = lockstep(0);
        let mut socket = RelaySocket(net.relay.clone());
        let mut peer = lockstep(1);
        peer.poll();
        let sent = std::mem::take(&mut peer.relay.borrow_mut().outgoing);
        assert!(!sent.is_empty());
        net.relay.borrow_mut().held = 1;
        for (_, bytes) in &sent {
            net.relay.borrow_mut().receive(1, bytes);
        }
        assert!(socket.receive_all_messages().is_empty());
        net.relay.borrow_mut().held = 0;
        assert_eq!(socket.receive_all_messages().len(), sent.len());
    }

    fn ram_check(match_id: u32, frame: i32, hash: u128) -> Vec<u8> {
        let mut bytes = match_id.to_le_bytes().to_vec();
        bytes.push(PACKET_RAM_CHECK);
        bytes.extend_from_slice(&frame.to_le_bytes());
        bytes.extend_from_slice(&hash.to_le_bytes());
        bytes
    }

    fn desyncs(net: &mut Netplay) -> Vec<i32> {
        net.events().into_iter().filter_map(|e| if let NetEvent::Desync { frame } = e { Some(frame) } else { None }).collect()
    }

    #[test]
    fn keeps_only_well_formed_ram_checks_from_remote_seats_of_this_match() {
        let net = lockstep(0);
        let mut relay = net.relay.borrow_mut();
        relay.receive(1, &ram_check(7, 120, 1));
        relay.receive(0, &ram_check(7, 120, 1));
        relay.receive(1, &ram_check(8, 120, 1));
        relay.receive(1, &ram_check(7, 120, 1)[..RAM_CHECK_BYTES]);
        assert_eq!(relay.ram_checks.iter().copied().collect::<Vec<_>>(), [RamCheck { seat: 1, frame: 120, hash: 1 }]);
    }

    #[test]
    fn a_peer_whose_ram_differs_is_a_desync() {
        let mut net = lockstep(0);
        net.frame = 240;
        net.ram_checks.extend([(120, 1), (240, 2)]);
        net.relay.borrow_mut().receive(1, &ram_check(7, 120, 1));
        assert!(desyncs(&mut net).is_empty());
        net.relay.borrow_mut().receive(1, &ram_check(7, 240, 3));
        assert_eq!(desyncs(&mut net), [240]);
        assert!(net.relay.borrow().ram_checks.is_empty());
    }

    #[test]
    fn a_peers_hash_from_ahead_waits_for_this_machine() {
        let mut net = lockstep(0);
        net.frame = 100;
        net.relay.borrow_mut().receive(1, &ram_check(7, 120, 9));
        assert!(desyncs(&mut net).is_empty());
        net.frame = 120;
        net.ram_checks.push_back((120, 4));
        assert_eq!(desyncs(&mut net), [120]);
    }
}
