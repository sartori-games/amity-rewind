//! `rewind-host pace`: how a console alone keeps up with real time, from a state saved mid-game.
//!
//! `bench` measures one frame at a time between saves and loads; a player feels a run of them. This plays
//! frames back to back the way `server.rs` does and reports their times, how many missed their deadline,
//! and how long the sound card would have run dry. The pads walk and drive and never pause the game.

use std::path::Path;
use std::time::{Duration, Instant};

use crate::bench::report;
use crate::consoles::{Console, Kind};
use crate::history::History;
use crate::host::busy;
use crate::machine::{Boot, Machine, FIXED_CLOCK};
use crate::pad::Pad;
use crate::settings::Selection;

/// Frames run before measuring: the recompilers' first pass over the scene is not what play costs.
const WARMUP_FRAMES: usize = 120;
/// Frames between two changes of direction: two seconds.
const TURN_FRAMES: usize = 120;
/// The Cross button (`Pad::buttons`): run on foot, accelerate in a car.
const CROSS: u16 = 1;
/// The stick held a little over half way to either side.
const STICK_TURN: i8 = 70;

pub struct Run<'a> {
    pub console: &'static Console,
    pub bios: &'a Path,
    pub disc: &'a Path,
    /// A state this build of the core saved (`trace --dump`).
    pub from: &'a Path,
    pub frames: usize,
    pub kind: Kind,
    /// Waits for each frame's deadline as play does; otherwise frames run back to back.
    pub realtime: bool,
    /// Keeps the rewind history play keeps; off prices the frames without it.
    pub history: bool,
    /// The settings a player would have chosen.
    pub settings: Selection,
    /// Core options changed for this run, to price one.
    pub options: Vec<(String, String)>,
    /// What to hold instead of the walk.
    pub pads: Option<Vec<Stretch>>,
    /// Where to save the machine at the end, to start another run from.
    pub dump: Option<&'a Path>,
    /// Where to write the last picture (PPM), to see what was measured.
    pub shot: Option<&'a Path>,
    /// Where to write what the threads were doing (sample.rs, Windows only).
    pub profile: Option<&'a Path>,
    /// Where to write each frame's milliseconds, a line a frame, to see how the slow ones fall.
    pub times: Option<&'a Path>,
}

/// `--pads from-to:buttons:x:y;…`: what to hold over a stretch of frames (buttons as `Pad::buttons`), in place
/// of the walk; frames outside every stretch hold nothing. How a scene to measure is reached.
pub struct Stretch {
    from: usize,
    to: usize,
    pad: Pad,
}

pub fn parse_pads(list: &str) -> Result<Vec<Stretch>, String> {
    let stretch = |text: &str| -> Option<Stretch> {
        let mut parts = text.split(':');
        let (from, to) = parts.next()?.split_once('-')?;
        let buttons = parts.next()?.parse().ok()?;
        let left_x = parts.next()?.parse().ok()?;
        let left_y = parts.next()?.parse().ok()?;
        Some(Stretch { from: from.parse().ok()?, to: to.parse().ok()?, pad: Pad { buttons, left_x, left_y, ..Pad::default() } })
    };
    list.split(';').map(|text| stretch(text).ok_or_else(|| format!("--pads: {text} is not from-to:buttons:x:y"))).collect()
}

fn walking_pad(frame: usize) -> Pad {
    let left_x = match frame / TURN_FRAMES % 3 {
        0 => 0,
        1 => STICK_TURN,
        _ => -STICK_TURN,
    };
    Pad { buttons: CROSS, left_x, left_y: i8::MIN, ..Pad::default() }
}

/// How play would have gone with these frame times: late frames, and the seconds of silence a queue of
/// `queue_s` would have played. Mirrors the pacing in `server.rs`: a frame starts at its deadline or when the
/// one before ends.
fn starved_s(times: &[Duration], frame_s: f64, queue_s: f64) -> f64 {
    let (mut queued, mut silent, mut owed) = (queue_s, 0.0, 0.0f64);
    for time in times.iter().map(Duration::as_secs_f64) {
        // Time ahead of schedule is waited out; time behind is caught up by the next frames.
        let took = (time + owed).max(frame_s) - owed;
        owed = (owed + time - frame_s).max(0.0);
        let left = queued - took;
        silent += (-left).max(0.0);
        queued = left.max(0.0) + frame_s;
    }
    silent
}

pub fn run(run: Run<'_>) -> Result<(), String> {
    let work_dir = std::env::temp_dir().join(format!("rewind-pace-{}", std::process::id()));
    let mut machine = Machine::boot_with(
        Boot { console: run.console, bios: run.bios, disc: run.disc, players: 1, clock: FIXED_CLOCK, kind: run.kind, settings: &run.settings, work_dir: &work_dir },
        &run.options,
    )?;
    let core = &mut machine.core;
    let saved = std::fs::read(run.from).map_err(|e| format!("reading {}: {e}", run.from.display()))?;
    core.load_state(&saved).map_err(|e| e.to_string())?;
    let frame_time = Duration::from_secs_f64(1.0 / core.fps());
    if run.realtime && cfg!(target_os = "emscripten") {
        return Err("--realtime: a browser's console is paced by its window".into());
    }
    let mut times = Vec::with_capacity(run.frames);
    let mut captures = Vec::new();
    let mut audio = Vec::new();
    let mut samples = 0usize;
    #[cfg(not(target_os = "emscripten"))]
    let mut deadline = Instant::now();
    // Play keeps its rewind history as it goes, so its captures are part of what a frame costs.
    let mut history = run.console.rewind.as_ref().filter(|_| run.history).map(|spec| History::new(spec, core.state_size()));
    #[cfg(windows)]
    let mut sampler = None;
    #[cfg(not(windows))]
    if run.profile.is_some() {
        return Err("--profile samples on Windows only".into());
    }
    for frame in 0..WARMUP_FRAMES + run.frames {
        #[cfg(windows)]
        if frame == WARMUP_FRAMES && run.profile.is_some() {
            sampler = Some(crate::sample::Sampler::start(&format!("{}.dll", run.console.core_stem)));
        }
        let pad = match &run.pads {
            None => walking_pad(frame),
            Some(list) => list.iter().find(|s| (s.from..s.to).contains(&frame)).map_or(Pad::default(), |s| s.pad),
        };
        core.set_pads(&[pad]);
        let started = Instant::now();
        core.run_frame(true);
        if let Some(history) = &mut history
            && let Some(buffer) = history.frame_played(busy(started.elapsed(), frame_time))
        {
            let capture = Instant::now();
            core.save_state(buffer).map_err(|e| e.to_string())?;
            let saved = capture.elapsed();
            history.commit();
            captures.push((saved, capture.elapsed() - saved));
        }
        let took = started.elapsed();
        core.take_audio(&mut audio);
        if frame >= WARMUP_FRAMES {
            times.push(took);
            samples += audio.len() / 2;
        }
        #[cfg(not(target_os = "emscripten"))]
        if run.realtime {
            deadline = (deadline + frame_time).max(Instant::now());
            crate::server::wait_until(deadline);
        }
    }
    #[cfg(windows)]
    if let (Some(sampler), Some(path)) = (sampler, run.profile) {
        sampler.finish(path).map_err(|e| format!("writing {}: {e}", path.display()))?;
    }
    let late = times.iter().filter(|t| **t > frame_time).count();
    let total: f64 = times.iter().map(Duration::as_secs_f64).sum();
    println!("{:.1} fps back to back, {:.1} % of frames over {:.2} ms", times.len() as f64 / total, 100.0 * late as f64 / times.len() as f64, frame_time.as_secs_f64() * 1000.0);
    println!("sound: {:.0} samples a frame; silent {:.2} s of {:.1} with a 40 ms queue, {:.2} s with 120 ms", samples as f64 / times.len() as f64,
        starved_s(&times, frame_time.as_secs_f64(), 0.04), times.len() as f64 * frame_time.as_secs_f64(), starved_s(&times, frame_time.as_secs_f64(), 0.12));
    if let Some(path) = run.times {
        let lines: String = times.iter().map(|t| format!("{:.3}\n", t.as_secs_f64() * 1000.0)).collect();
        std::fs::write(path, lines).map_err(|e| format!("writing {}: {e}", path.display()))?;
    }
    report("frame", times);
    if !captures.is_empty() {
        let (saves, packs) = captures.into_iter().unzip();
        report("history save", saves);
        report("history commit", packs);
    }
    if let Some(path) = run.shot {
        core.collect_picture(true);
        core.with_picture(|p| std::fs::write(path, crate::trace::ppm(p))).map_err(|e| e.to_string())?;
    }
    if let Some(path) = run.dump {
        let mut state = Vec::new();
        core.save_state(&mut state).map_err(|e| e.to_string())?;
        std::fs::write(path, &state).map_err(|e| format!("writing {}: {e}", path.display()))?;
    }
    let _ = std::fs::remove_dir_all(&work_dir);
    Ok(())
}
