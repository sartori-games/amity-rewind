//! `rewind-host bench`: the numbers that decide whether rollback fits in a frame.
//!
//! Boots a disc, runs it, then measures a frame, a frame replayed without output, a save and a
//! load, and checks that replaying the same inputs from a saved state lands on the same state.

use std::path::Path;
use std::time::{Duration, Instant};

use crate::ahead;
use crate::cheats;
use crate::consoles::{Console, Kind, Netcode, RewindSpec};
use crate::core::Core;
use crate::guesses;
use crate::history::History;
use crate::machine::{state_checksum, Boot, Machine};
use crate::pad::Pad;
use crate::settings::Selection;

pub const DEFAULT_FRAMES: usize = 1200;
pub const DEFAULT_PLAYERS: usize = 2;
/// Frames run before measuring, so the BIOS intro and the first loads are behind us.
pub const DEFAULT_WARMUP_FRAMES: usize = 600;
/// How far the determinism check replays: longer than any rollback window we would allow.
const REPLAY_FRAMES: usize = 120;
/// The script those frames play, the same in every run compared.
const REPLAY_SEED: usize = 5;
/// How long the third run plays elsewhere before loading: a few seconds of a different game.
const WANDER_FRAMES: usize = 211;
/// Frames played into the history before rewinding through it: ten seconds.
const HISTORY_FRAMES: usize = 600;
/// The history a console without one is measured with, to see what rewinding it would cost: the PS1's.
const MEASURED_REWIND: RewindSpec = RewindSpec { every_frames: 2, bytes_max: 64 << 20 };

fn percentile(sorted: &[Duration], p: f64) -> f64 {
    let i = ((sorted.len() as f64 - 1.0) * p).round() as usize;
    sorted[i].as_secs_f64() * 1000.0
}

pub fn report(name: &str, mut samples: Vec<Duration>) {
    samples.sort();
    let mean = samples.iter().sum::<Duration>().as_secs_f64() * 1000.0 / samples.len() as f64;
    println!(
        "{name:<16} mean {mean:6.3} ms   p50 {:6.3}   p99 {:6.3}   max {:6.3}",
        percentile(&samples, 0.5),
        percentile(&samples, 0.99),
        percentile(&samples, 1.0)
    );
}

/// Pads that press something different every few frames, so the replay exercises input.
/// `seed` tells the players apart; one buffer is reused across frames.
pub fn scripted_pads(into: &mut Vec<Pad>, players: usize, frame: usize, seed: usize) {
    into.clear();
    into.extend((0..players).map(|p| {
        let t = frame * (p * seed + 1) + p * 3;
        Pad { buttons: 1 << (t / 7 % 16), left_x: (t % 256) as u8 as i8, ..Pad::default() }
    }));
}

/// Runs of differing bytes named in a report; the first ones say which part of the machine it is.
const RUNS_SHOWN: usize = 12;
/// Equal bytes that end a run: fewer are a value that happens to share some.
const RUN_GAP_BYTES: usize = 16;

/// Where two states differ, as `start+length` runs.
pub fn differing_runs(a: &[u8], b: &[u8]) -> String {
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for at in a.iter().zip(b).enumerate().filter(|(_, (a, b))| a != b).map(|(at, _)| at) {
        match runs.last_mut() {
            Some((_, end)) if at - *end < RUN_GAP_BYTES => *end = at,
            _ => runs.push((at, at)),
        }
    }
    let shown: Vec<String> = runs.iter().take(RUNS_SHOWN).map(|(start, end)| format!("{start}+{}", end - start + 1)).collect();
    format!("{} ({} runs, {} and {} bytes long)", shown.join(" "), runs.len(), a.len(), b.len())
}

/// What rewinding costs, a capture into the history and a step back through it, and whether every step back lands
/// exactly on the state it captured: where the core missed, if it did, which the caller weighs with its other checks.
/// A console without a history is measured with MEASURED_REWIND.
fn measure_history(console: &Console, core: &mut Core, pads: &mut Vec<Pad>, players: usize) -> Result<Option<String>, String> {
    let spec = console.rewind.as_ref().unwrap_or(&MEASURED_REWIND);
    let mut history = History::new(spec, core.state_size());
    let mut captures = Vec::new();
    let mut captured = Vec::new();
    for frame in 0..HISTORY_FRAMES {
        scripted_pads(pads, players, frame, 3);
        core.set_pads(pads);
        core.run_frame(true);
        let Some(buffer) = history.frame_played(false) else { continue };
        let t = Instant::now();
        core.save_state(buffer).map_err(|e| e.to_string())?;
        let saved = t.elapsed();
        captured.push(state_checksum(buffer));
        let t = Instant::now();
        history.commit();
        // Waited for, so that the time is the whole work of a capture and the next one is made on its frame.
        history.depth();
        captures.push(saved + t.elapsed());
    }
    let depth = history.depth();
    println!("history: {depth} of {} captures kept, one every {} frames, in {} MiB", captured.len(), spec.every_frames, spec.bytes_max >> 20);
    let mut steps = Vec::with_capacity(depth);
    let card = core.save_ram().to_vec();
    let mut state = Vec::new();
    // Two ways to miss: the history giving back other bytes than it was given, or the core not landing on the
    // bytes it loads (a state loaded and saved again differs).
    let mut kept = true;
    let mut missed = None;
    for back in 1..=depth {
        let wanted = captured[captured.len() - 1 - back];
        let t = Instant::now();
        let past = history.step_back().ok_or("the history ended early")?;
        kept &= state_checksum(past) == wanted;
        core.restore(past, &card).map_err(|e| e.to_string())?;
        steps.push(t.elapsed());
        core.save_state(&mut state).map_err(|e| e.to_string())?;
        if missed.is_none() && state != past {
            missed = Some(differing_runs(past, &state));
        }
    }
    report("history capture", captures);
    if !steps.is_empty() {
        report("history step", steps);
    }
    if !kept {
        return Err("the history gave back other states than it captured".into());
    }
    match &missed {
        None => println!("rewind: every step back landed on the state it captured"),
        Some(runs) => println!("rewind: a state loaded and saved again DIFFERS at bytes {runs}"),
    }
    Ok(missed)
}

/// `dump`: where to write the state after the scripted run, to compare two machines byte by byte when they disagree.
pub fn run(console: &'static Console, bios: &Path, disc: &Path, frames: usize, warmup: usize, players: usize, dump: Option<&Path>, kind: Kind, settings: &Selection) -> Result<(), String> {
    let work_dir = std::env::temp_dir().join(format!("rewind-bench-{}", std::process::id()));
    let mut machine = Machine::boot(Boot { console, bios, disc, players, clock: crate::machine::FIXED_CLOCK, kind, settings, work_dir: &work_dir })?;
    let core = &mut machine.core;
    let mut pads = Vec::with_capacity(players);
    println!("{}: BIOS {}, {:.3} fps, {} Hz audio", console.id, machine.bios_label, core.fps(), core.sample_rate());

    for frame in 0..warmup {
        scripted_pads(&mut pads, players, frame, 0);
        core.set_pads(&pads);
        core.run_frame(true);
    }

    let mut shown = Vec::with_capacity(frames);
    let mut replayed = Vec::with_capacity(frames);
    let mut saves = Vec::with_capacity(frames);
    let mut loads = Vec::with_capacity(frames);
    let mut state = Vec::new();
    for frame in 0..frames {
        scripted_pads(&mut pads, players, frame, 1);
        core.set_pads(&pads);
        let t = Instant::now();
        core.save_state(&mut state).map_err(|e| e.to_string())?;
        saves.push(t.elapsed());
        let t = Instant::now();
        core.run_frame(true);
        shown.push(t.elapsed());
        let t = Instant::now();
        core.load_state(&state).map_err(|e| e.to_string())?;
        loads.push(t.elapsed());
        let t = Instant::now();
        core.run_frame(false);
        replayed.push(t.elapsed());
    }
    println!("state {} KiB", state.len() / 1024);
    core.with_picture(|p| println!("picture {}x{} {:?}, {} drawn", p.width, p.height, p.format, p.serial));
    report("frame", shown);
    report("frame (replay)", replayed);
    report("save state", saves);
    report("load state", loads);
    let missed = measure_history(console, core, &mut pads, players)?;

    core.save_state(&mut state).map_err(|e| e.to_string())?;
    let start = state.clone();
    let card = core.save_ram().to_vec();
    // The way rollback uses a core: one machine runs straight through, another loads an older
    // state and replays the same inputs. Both save every frame, as GGRS asks; every checksum must match.
    // Run 0 goes straight on. Run 1 loads the state right where it was saved, like a rollback.
    // Run 2 first wanders off for a while, then loads it, like a peer joining from elsewhere:
    // anything the state leaves out would differ between the three.
    let mut runs: [Vec<u128>; 3] = Default::default();
    for (run, checksums) in runs.iter_mut().enumerate() {
        if run == 2 {
            for frame in 0..WANDER_FRAMES {
                scripted_pads(&mut pads, players, frame, 7);
                core.set_pads(&pads);
                core.run_frame(false);
            }
        }
        if run > 0 {
            core.restore(&start, &card).map_err(|e| e.to_string())?;
        }
        for frame in 0..REPLAY_FRAMES {
            scripted_pads(&mut pads, players, frame, REPLAY_SEED);
            core.set_pads(&pads);
            core.run_frame(true);
            core.save_state(&mut state).map_err(|e| e.to_string())?;
            checksums.push(state_checksum(&state));
        }
    }
    // Same inputs, same frames: two machines (another OS, another CPU) must print the same, or they can't play together.
    if let Some(last) = runs[0].last() {
        println!("state after the scripted run: {last:032x}");
    }
    if let Some(path) = dump {
        std::fs::write(path, &state).map_err(|e| format!("writing {}: {e}", path.display()))?;
    }
    // A rollback replays frames the players have heard already.
    {
        let mut sound = Vec::new();
        core.take_audio(&mut sound);
        core.run_frame(true);
        core.take_audio(&mut sound);
        let heard = sound.len();
        core.run_frame(false);
        core.take_audio(&mut sound);
        println!("sound of a frame: {heard} samples, of one replayed: {}", sound.len());
        if heard == 0 || !sound.is_empty() {
            return Err("a replayed frame is heard again".into());
        }
    }
    // The pattern that broke 4-player matches: idle pads, then the first press arrives late, so
    // one machine runs the frame on a guess, loads, and runs it again; another runs it once.
    {
        let idle = vec![Pad::default(); players];
        let mut guessed = idle.clone();
        guessed[0].buttons = 1 << 4;
        let mut actual = guessed.clone();
        actual[players - 1].buttons = 1 << 11;
        core.set_pads(&idle);
        core.run_frame(false);
        core.save_state(&mut state).map_err(|e| e.to_string())?;
        let before = state.clone();
        let mut endings = [0u128; 2];
        for (path, ending) in endings.iter_mut().enumerate() {
            core.restore(&before, &card).map_err(|e| e.to_string())?;
            if path == 1 {
                core.set_pads(&guessed);
                core.run_frame(true);
                core.restore(&before, &card).map_err(|e| e.to_string())?;
            }
            core.set_pads(&actual);
            core.run_frame(true);
            core.save_state(&mut state).map_err(|e| e.to_string())?;
            *ending = state_checksum(&state);
        }
        if endings[0] == endings[1] {
            println!("first press, guessed then corrected: same state");
        } else {
            println!("first press, guessed then corrected: DIVERGED");
            return Err("the core is not deterministic under replay".into());
        }
    }

    if console.netcode == Netcode::Rollback {
        guesses::check(core, players)?;
        ahead::check(core)?;
    }

    let mut deterministic = true;
    for (run, name) in [(1, "replay from the saving point"), (2, "load from elsewhere")] {
        match runs[0].iter().zip(&runs[run]).position(|(a, b)| a != b) {
            None => println!("straight run vs {name}, {REPLAY_FRAMES} frames: same states"),
            Some(frame) => {
                deterministic = false;
                println!("straight run vs {name}: DIVERGED at frame {frame}");
            }
        }
    }
    cheats::check(core, console.cheats)?;
    let _ = std::fs::remove_dir_all(&work_dir);
    if !deterministic {
        return Err("the core is not deterministic under replay".into());
    }
    drop(machine);
    join_midway(Boot { console, bios, disc, players, clock: crate::machine::FIXED_CLOCK, kind, settings, work_dir: &work_dir }, &start, &card, &runs[0])?;
    match missed {
        None => Ok(()),
        Some(runs) => Err(format!("the core did not land on the states it loaded: a state loaded and saved again differs at bytes {runs}")),
    }
}

/// A console that just started takes the state `start` and must go on as the one that saved it did (`straight`, its
/// state after each frame): somebody joins a match under way. What the state leaves out is at its power-on value here,
/// where the runs above only ever load into a machine that has played.
fn join_midway(boot: Boot<'_>, start: &[u8], card: &[u8], straight: &[u128]) -> Result<(), String> {
    let (players, work_dir) = (boot.players, boot.work_dir);
    let mut machine = Machine::boot(boot)?;
    let core = &mut machine.core;
    core.restore(start, card).map_err(|e| e.to_string())?;
    let mut pads = Vec::with_capacity(players);
    let mut state = Vec::new();
    let mut parted = None;
    for (frame, wanted) in straight.iter().enumerate() {
        scripted_pads(&mut pads, players, frame, REPLAY_SEED);
        core.set_pads(&pads);
        core.run_frame(true);
        core.save_state(&mut state).map_err(|e| e.to_string())?;
        if state_checksum(&state) != *wanted {
            parted = Some(frame);
            break;
        }
    }
    drop(machine);
    let _ = std::fs::remove_dir_all(work_dir);
    match parted {
        None => println!("a console that just started, from the state, {} frames: same states", straight.len()),
        Some(frame) => return Err(format!("a console that just started goes on from the state as another machine, at frame {frame}")),
    }
    Ok(())
}
