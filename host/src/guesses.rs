//! The check a rollback match rests on: a machine that keeps guessing pads wrong, loading the frame it guessed from and
//! playing it again, stays the machine that heard every pad in time.

use crate::bench::differing_runs;
use crate::core::Core;
use crate::machine::state_checksum;
use crate::pad::Pad;

/// Frames compared: twenty seconds, enough to reach a game's loads and its videos.
pub const FRAMES: usize = 1200;
/// The deepest rollback tried: netplay.rs `MAX_PREDICTION_FRAMES`.
const DEPTH_MAX: usize = 8;
/// How long a pad is held: 50 ms, a person mashing.
const HELD_FRAMES: usize = 3;
/// The scripts' seeds: the pads that count, and the ones guessed.
const PLAYED: usize = 5;
const GUESSED: usize = 11;

/// A frame's start: the state and the memory card beside it, as netplay.rs keeps them. Every frame played is saved, as
/// GGRS does: a save may bring the core up to date (the PS1's sound), so a machine that saves less is another one.
#[derive(Default)]
struct Start {
    state: Vec<u8>,
    card: Vec<u8>,
}

impl Start {
    fn save(&mut self, core: &mut Core) -> Result<(), String> {
        core.save_state(&mut self.state).map_err(|e| e.to_string())?;
        self.card.clear();
        self.card.extend_from_slice(core.save_ram());
        Ok(())
    }

    fn restore(&self, core: &mut Core) -> Result<(), String> {
        core.restore(&self.state, &self.card).map_err(|e| e.to_string())
    }
}

/// The pad seat `seat` holds at `frame`: any button and any stick, drawn from `seed` alone.
fn drawn_pad(seat: usize, frame: usize, seed: usize) -> Pad {
    let key = [seat, frame / HELD_FRAMES, seed].map(|n| (n as u32).to_le_bytes()).concat();
    let draw = xxhash_rust::xxh3::xxh3_64(&key);
    Pad { buttons: 1 << (draw % 16), left_x: (draw >> 8) as u8 as i8, ..Pad::default() }
}

struct Script {
    pads: Vec<Pad>,
    players: usize,
    /// The state at the end of the last frame played.
    state: Vec<u8>,
}

impl Script {
    fn play(&mut self, core: &mut Core, frame: usize, seed: usize, present: bool) -> Result<(), String> {
        self.pads.clear();
        self.pads.extend((0..self.players).map(|seat| drawn_pad(seat, frame, seed)));
        core.set_pads(&self.pads);
        core.run_frame(present);
        core.save_state(&mut self.state).map_err(|e| e.to_string())
    }
}

/// How far the rollback that corrects the guesses from `frame` on reaches: every depth, in no short pattern.
fn depth_at(frame: usize) -> usize {
    1 + frame * 5 % DEPTH_MAX
}

/// Plays FRAMES frames from here twice, hearing every pad in time and guessing them all wrong first, and compares the
/// states at the end of every correction. The core is left at the last frame.
pub fn check(core: &mut Core, players: usize) -> Result<(), String> {
    let mut script = Script { pads: Vec::with_capacity(players), players, state: Vec::new() };
    let mut start = Start::default();
    start.save(core)?;

    let mut heard = Vec::with_capacity(FRAMES);
    for frame in 0..FRAMES {
        script.play(core, frame, PLAYED, true)?;
        heard.push(state_checksum(&script.state));
    }

    start.restore(core)?;
    let mut from = Start::default();
    let mut frame = 0;
    while frame < FRAMES {
        let depth = depth_at(frame).min(FRAMES - frame);
        from.save(core)?;
        for ahead in 0..depth {
            script.play(core, frame + ahead, GUESSED, true)?;
        }
        from.restore(core)?;
        for ahead in 0..depth {
            script.play(core, frame + ahead, PLAYED, ahead + 1 == depth)?;
        }
        frame += depth;
        if state_checksum(&script.state) != heard[frame - 1] {
            // The straight run again up to here, for its bytes.
            let guessed = std::mem::take(&mut script.state);
            start.restore(core)?;
            for frame in 0..frame {
                script.play(core, frame, PLAYED, true)?;
            }
            return Err(format!("wrong guesses corrected {depth} frames later leave another machine at frame {frame}: bytes {}", differing_runs(&script.state, &guessed)));
        }
    }
    println!("wrong guesses corrected 1 to {DEPTH_MAX} frames later, {FRAMES} frames: same states");
    Ok(())
}
