//! `rewind-host trace`: what two machines compare to find where they part ways.
//!
//! Boots a disc and runs it on scripted pads, printing one line per frame with a hash of the
//! console's system RAM: the same hash lockstep peers trade. Two machines (another CPU, another
//! build of the core) run it with the same flags and `diff` the output; the first differing line
//! is the first frame they disagree on, and `--dump-at` writes the whole state there to diff bytes.
//! `--from` starts from a state another machine dumped (`--start` names its frame): a peer joining a
//! match from the host's state must go on exactly as the host does.

use std::path::Path;

use crate::bench::scripted_pads;
use crate::consoles::Console;
use crate::machine::{Boot, Machine};

/// A state to start from, saved after frame `frame - 1` by a `--dump-at` run.
pub struct Resume<'a> {
    pub frame: usize,
    pub path: &'a Path,
}

/// The frame and file of `--dump-at` / `--dump`; `ram_only` writes the system RAM instead of the
/// whole state, which two CPUs can compare byte by byte (state layouts differ between builds).
pub struct Dump<'a> {
    pub frame: usize,
    pub path: &'a Path,
    pub ram_only: bool,
}

pub fn run(
    console: &'static Console,
    bios: &Path,
    disc: &Path,
    frames: usize,
    players: usize,
    resume: Option<Resume<'_>>,
    dump: Option<Dump<'_>>,
) -> Result<(), String> {
    let work_dir = std::env::temp_dir().join(format!("rewind-trace-{}", std::process::id()));
    let mut machine = Machine::boot(Boot { console, bios, disc, players, clock: crate::machine::FIXED_CLOCK, work_dir: &work_dir })?;
    let core = &mut machine.core;
    let mut pads = Vec::with_capacity(players);
    let mut state = Vec::new();
    let first = match resume {
        Some(r) => {
            let saved = std::fs::read(r.path).map_err(|e| format!("reading {}: {e}", r.path.display()))?;
            core.load_state(&saved).map_err(|e| e.to_string())?;
            r.frame
        }
        None => 0,
    };
    for frame in first..frames {
        scripted_pads(&mut pads, players, frame, 1);
        core.set_pads(&pads);
        core.run_frame(true);
        println!("{frame} {:032x}", xxhash_rust::xxh3::xxh3_128(core.system_ram()));
        if let Some(d) = dump.as_ref().filter(|d| d.frame == frame) {
            let bytes = if d.ram_only {
                core.system_ram()
            } else {
                core.save_state(&mut state).map_err(|e| e.to_string())?;
                &state
            };
            std::fs::write(d.path, bytes).map_err(|e| format!("writing {}: {e}", d.path.display()))?;
        }
    }
    let _ = std::fs::remove_dir_all(&work_dir);
    Ok(())
}
