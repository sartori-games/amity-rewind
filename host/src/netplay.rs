//! Rollback between players who each run the same console on the same disc.
//!
//! GGRS decides when to save, load and replay; its packets travel through the game window,
//! which carries them over the Amity call's `fast` data channel. A peer is named by its seat
//! (the controller port it plays), the only address the two sides need to agree on.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use ggrs::{
    DesyncDetection, GgrsError, GgrsEvent, GgrsRequest, Message, NonBlockingSocket, P2PSession, PlayerType,
    PredictRepeatLast, SessionBuilder, SessionState,
};

use crate::core::Core;
use crate::machine::state_checksum;
use crate::pad::Pad;

/// A controller port, 0-based; also how peers address each other.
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
/// Peers compare state checksums this often (frames): twice a second at 60 fps.
const DESYNC_CHECK_INTERVAL_FRAMES: u32 = 30;
/// Silence after which a peer is dropped and its port goes idle.
const DISCONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// Silence after which the window is told a peer is lagging.
const DISCONNECT_NOTIFY_DELAY: Duration = Duration::from_millis(1500);
/// Frame stretch per frame of lead over the slowest peer, and its cap: 1 % a frame up to 5 %.
const SLOWDOWN_PER_FRAME_AHEAD: f64 = 0.01;
const MAX_SLOWDOWN: f64 = 0.05;
/// Upper bound for the window's requested input delay; above it rollback is the better trade.
pub const MAX_INPUT_DELAY_FRAMES: usize = 6;

/// GGRS packets waiting to leave, and those that arrived, shared with the socket GGRS owns.
/// Every packet starts with the match it belongs to: after a restart, packets of the old match
/// are still in flight, and GGRS must never see them.
pub struct Relay {
    match_id: u32,
    players: usize,
    local: Vec<Seat>,
    pub outgoing: Vec<(Seat, Vec<u8>)>,
    incoming: Vec<(Seat, Message)>,
}

impl Relay {
    /// A packet the game window received from the peer at `from`. Peers are untrusted: a packet
    /// from a seat that isn't a remote player, of another match, or that doesn't parse is dropped.
    pub fn receive(&mut self, from: Seat, bytes: &[u8]) {
        if usize::from(from) >= self.players || self.local.contains(&from) {
            return;
        }
        let Some((match_id, body)) = bytes.split_first_chunk::<4>() else { return };
        if u32::from_le_bytes(*match_id) != self.match_id {
            return;
        }
        if let Ok(message) = bincode::deserialize::<Message>(body) {
            self.incoming.push((from, message));
        }
    }
}

struct RelaySocket(Rc<RefCell<Relay>>);

impl NonBlockingSocket<Seat> for RelaySocket {
    fn send_to(&mut self, msg: &Message, addr: &Seat) {
        let mut relay = self.0.borrow_mut();
        let mut bytes = relay.match_id.to_le_bytes().to_vec();
        bincode::serialize_into(&mut bytes, msg).expect("GGRS messages serialize");
        relay.outgoing.push((*addr, bytes));
    }

    fn receive_all_messages(&mut self) -> Vec<(Seat, Message)> {
        std::mem::take(&mut self.0.borrow_mut().incoming)
    }
}

/// Saved states kept for rollback, one buffer per frame GGRS may still load, reused forever:
/// a PS1 state is 4.3 MB, and allocating one per frame would churn 260 MB/s.
struct StateRing {
    slots: Vec<Vec<u8>>,
}

impl StateRing {
    fn new() -> Self {
        // GGRS loads at most MAX_PREDICTION_FRAMES back, plus the frame it is on.
        StateRing { slots: vec![Vec::new(); MAX_PREDICTION_FRAMES + 2] }
    }

    fn slot(&mut self, frame: ggrs::Frame) -> &mut Vec<u8> {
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
    pub input_delay: usize,
    pub fps: usize,
}

/// What happened in the session that the game window should know about.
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
}

/// Why a frame did not advance.
pub enum Stall {
    Synchronizing,
    WaitingForPeers,
}

impl Netplay {
    pub fn start(roster: &Roster) -> Result<Netplay, GgrsError> {
        let relay = Rc::new(RefCell::new(Relay {
            match_id: roster.match_id,
            players: roster.players,
            local: roster.local.clone(),
            outgoing: Vec::new(),
            incoming: Vec::new(),
        }));
        let mut builder = SessionBuilder::<RewindConfig>::new()
            .with_num_players(roster.players)?
            .with_max_prediction_window(MAX_PREDICTION_FRAMES)
            .with_input_delay(roster.input_delay.min(MAX_INPUT_DELAY_FRAMES))
            .with_desync_detection_mode(DesyncDetection::On { interval: DESYNC_CHECK_INTERVAL_FRAMES })
            .with_disconnect_timeout(DISCONNECT_TIMEOUT)
            .with_disconnect_notify_delay(DISCONNECT_NOTIFY_DELAY)
            .with_fps(roster.fps)?;
        for seat in 0..roster.players as Seat {
            let player = if roster.local.contains(&seat) { PlayerType::Local } else { PlayerType::Remote(seat) };
            builder = builder.add_player(player, usize::from(seat))?;
        }
        let session = builder.start_p2p_session(RelaySocket(relay.clone()))?;
        Ok(Netplay { session, relay, local: roster.local.clone(), states: StateRing::new(), pads: Vec::with_capacity(roster.players), rollback_frames_last: 0 })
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
            .collect()
    }

    /// Advances one frame of real time: hands GGRS this machine's pads, then saves, loads and
    /// replays as it asks. Only the newest frame is drawn and heard.
    pub fn advance(&mut self, core: &mut Core, local_pads: &[Pad]) -> Result<(), Stall> {
        if self.session.current_state() != SessionState::Running {
            return Err(Stall::Synchronizing);
        }
        for (i, seat) in self.local.iter().enumerate() {
            let pad = local_pads.get(i).copied().unwrap_or_default();
            // Only fails for a handle that isn't local, and `local` is exactly the local handles.
            self.session.add_local_input(usize::from(*seat), pad).expect("local seat");
        }
        let requests = match self.session.advance_frame() {
            Ok(requests) => requests,
            Err(GgrsError::PredictionThreshold) | Err(GgrsError::NotSynchronized) => return Err(Stall::WaitingForPeers),
            Err(e) => panic!("GGRS rejected a well-formed frame: {e}"),
        };
        let advances = requests.iter().filter(|r| matches!(r, GgrsRequest::AdvanceFrame { .. })).count();
        self.rollback_frames_last = advances.saturating_sub(1);
        let mut advanced = 0;
        for request in requests {
            match request {
                GgrsRequest::SaveGameState { cell, frame } => {
                    let state = self.states.slot(frame);
                    core.save_state(state).expect("the core saves its state");
                    cell.save(frame, Some(frame), Some(state_checksum(state)));
                }
                GgrsRequest::LoadGameState { cell, frame } => {
                    let saved = cell.load().expect("GGRS loads only frames it saved");
                    debug_assert_eq!(saved, frame);
                    core.load_state(self.states.slot(saved)).expect("the core loads its own state");
                }
                GgrsRequest::AdvanceFrame { inputs } => {
                    advanced += 1;
                    self.pads.clear();
                    self.pads.extend(inputs.iter().map(|(pad, _)| *pad));
                    core.set_pads(&self.pads);
                    core.run_frame(advanced == advances);
                }
            }
        }
        Ok(())
    }
}
