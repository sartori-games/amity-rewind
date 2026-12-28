//! Run-ahead: a console alone shows the picture it will draw a frame or two from now if the buttons stay as they are,
//! then goes back. A game that takes that many frames to show what a button did shows it that much sooner; one that
//! answers faster skips the start of the answer. The player hears the frame that counts, never the ones ahead.

use std::time::Instant;

use crate::bench;
use crate::core::{Core, CoreError};
use crate::machine::state_checksum;
use crate::pad::Pad;
use crate::place::Place;

/// The most frames a console runs ahead: each is emulated again on every frame, and few games answer later.
pub const FRAMES_MAX: u32 = 2;

/// A console that shows its picture early, and its place meanwhile.
#[derive(Default)]
pub struct RunAhead {
    /// How many frames ahead the picture is, 0 for none.
    pub frames: u32,
    place: Place,
}

impl RunAhead {
    /// The picture of `frames` from now, 0 to `FRAMES_MAX`.
    pub fn by(frames: u32) -> RunAhead {
        RunAhead { frames, ..RunAhead::default() }
    }

    /// Emulates one frame with the pads `core` holds and leaves the picture of the one `frames` later. A core that can't
    /// save its state shows the frame itself.
    pub fn run_frame(&mut self, core: &mut Core) -> Result<(), CoreError> {
        core.run_frame(true);
        if self.frames == 0 || self.place.keep(core).is_err() {
            return Ok(());
        }
        for _ in 0..self.frames {
            core.run_frame(false);
        }
        self.place.go_back(core)
    }
}

/// Frames `check` compares, and how long it holds each button.
const CHECK_FRAMES: usize = 600;
const CHECK_HELD_FRAMES: usize = 7;
/// The pictures that may differ: where a game changes its screen mode, the core's sharper picture comes a frame apart.
const CHECK_PICTURES_MAX: usize = CHECK_FRAMES / 100;

/// Plays `CHECK_FRAMES` frames from here straight and then running ahead: the states must be the same, since what a
/// player sees early must not change the game, and the pictures the ones that many frames later. Prints what a frame costs with each. The core is left at the last frame.
pub fn check(core: &mut Core) -> Result<(), String> {
    // A plain state, not a `Place`: the core would have its sharper picture for the first run alone.
    let mut start = Vec::new();
    core.save_state(&mut start).map_err(|e| e.to_string())?;
    let card = core.save_ram().to_vec();
    let mut state = Vec::new();
    let mut straight = Vec::with_capacity(CHECK_FRAMES);
    let mut pictures = Vec::with_capacity(CHECK_FRAMES);
    for frames in 0..=FRAMES_MAX {
        core.restore(&start, &card).map_err(|e| e.to_string())?;
        let mut ahead = RunAhead::by(frames);
        let mut costs = Vec::with_capacity(CHECK_FRAMES);
        let mut others = 0;
        for frame in 0..CHECK_FRAMES {
            core.set_pads(&[Pad { buttons: 1 << (frame / CHECK_HELD_FRAMES % 16), ..Pad::default() }]);
            let started = Instant::now();
            ahead.run_frame(core).map_err(|e| e.to_string())?;
            costs.push(started.elapsed());
            core.save_state(&mut state).map_err(|e| e.to_string())?;
            let checksum = state_checksum(&state);
            let picture = core.with_picture(|p| xxhash_rust::xxh3::xxh3_64(&p.pixels));
            let shown = frame + frames as usize;
            // The frames ahead hold this one's pads: past a change of button they are a guess.
            let guessed = frame / CHECK_HELD_FRAMES != shown / CHECK_HELD_FRAMES;
            if frames == 0 {
                straight.push(checksum);
                pictures.push(picture);
            } else if checksum != straight[frame] {
                return Err(format!("running {frames} frames ahead leaves another machine at frame {frame}"));
            } else if !guessed && pictures.get(shown).is_some_and(|later| *later != picture) {
                others += 1;
            }
        }
        if others > CHECK_PICTURES_MAX {
            return Err(format!("running {frames} frames ahead shows {others} pictures that aren't the ones of later"));
        }
        bench::report(&format!("frame, {frames} ahead"), costs);
    }
    println!("running ahead, {CHECK_FRAMES} frames: same states, and the pictures of later");
    Ok(())
}
