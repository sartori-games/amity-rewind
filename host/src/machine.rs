//! A console ready to play: its core loaded with the player's BIOS and disc, its options pinned
//! for the session's player count, and the memory card in memory.

use std::path::{Path, PathBuf};

use crate::consoles::{Console, Kind};
use crate::core::{Core, CoreSetup};
use crate::media;
use crate::settings::{self, Runs, Selection};

/// The clock the bench and the trace boot with, so runs on two machines or two days compare:
/// 2026-01-01 00:00:00 UTC.
pub const FIXED_CLOCK: u64 = 1_767_225_600;

/// Idle frames run at boot, 1 s of console time; takes about 60 ms of CPU.
const POWER_ON_FRAMES: usize = 60;

pub struct Machine {
    pub core: Core,
    /// Shown to the player: which BIOS dump was recognised.
    pub bios_label: String,
    pub runs: Runs,
    /// The GPU that draws the picture; none when the core draws in memory.
    pub gpu: Option<String>,
}

pub struct Boot<'a> {
    pub console: &'static Console,
    pub bios: &'a Path,
    pub disc: &'a Path,
    pub players: usize,
    /// The console's clock at power on, in Unix seconds: the same on every peer of a match.
    pub clock: u64,
    pub kind: Kind,
    /// What the player chose; the console's defaults where they chose nothing.
    pub settings: &'a Selection,
    /// Private scratch directory for this process (the BIOS link, the core's save directory).
    pub work_dir: &'a Path,
}

/// The core library shipped next to this binary.
#[cfg(not(target_os = "emscripten"))]
fn core_library(console: &Console) -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| format!("locating rewind-host: {e}"))?;
    let dir = exe.parent().ok_or("rewind-host has no parent directory")?;
    Ok(dir.join(format!("{}.{}", console.core_stem, std::env::consts::DLL_EXTENSION)))
}

#[cfg(not(target_os = "emscripten"))]
fn gpu_name() -> Option<String> {
    crate::gpu::ask_adapter_name()
}

/// The browser's helper runs in a Worker without WebGPU: its cores draw in memory.
#[cfg(target_os = "emscripten")]
fn gpu_name() -> Option<String> {
    None
}

/// The web build carries one core, linked in (`build.rs`): any other console is refused here,
/// before its options reach a core that doesn't know them.
#[cfg(target_os = "emscripten")]
fn core_library(console: &Console) -> Result<PathBuf, String> {
    let linked = env!("REWIND_LINKED_CORE");
    if console.core_stem != linked {
        return Err(format!("this build runs {linked}, not {}", console.id));
    }
    Ok(PathBuf::from(linked))
}

impl Machine {
    pub fn boot(boot: Boot<'_>) -> Result<Machine, String> {
        Machine::boot_with(boot, &[])
    }

    /// Makes a console others share the `kind` this match needs, from its next frame. Load the match's state too: two
    /// kinds compute different ones from the frames before it.
    pub fn share_as(&mut self, console: &Console, kind: Kind) {
        self.core.set_options(settings::kind_options(console, kind));
        self.runs.kind = kind;
    }

    /// Boots with `overrides` over the console's options, for tools that price one.
    pub fn boot_with(boot: Boot<'_>, overrides: &[(String, String)]) -> Result<Machine, String> {
        let console = boot.console;
        let Some(multitap) = console.multitap.value(boot.players).filter(|_| boot.players > 0) else {
            return Err(format!("{} takes 1 to {} players", console.id, console.multitap.max_players()));
        };
        let bios = media::identify_bios(console, boot.bios).map_err(|e| e.to_string())?;
        let system_dir = boot.work_dir.join("system");
        let save_dir = boot.work_dir.join("save");
        media::stage_bios(console, &bios, boot.bios, &system_dir).map_err(|e| format!("staging the BIOS: {e}"))?;
        std::fs::create_dir_all(&save_dir).map_err(|e| format!("creating {}: {e}", save_dir.display()))?;

        let gpu = if boot.kind == Kind::Solo && !console.gpu_options.is_empty() && settings::wants_gpu(boot.settings) { gpu_name() } else { None };
        let runs = Runs { kind: boot.kind, gpu: gpu.is_some() };
        let mut options = settings::core_options(console, runs, boot.settings);
        if let Some(key) = console.bios_option {
            options.push((key.to_owned(), bios.file_name.to_owned()));
        }
        if let Some(key) = console.clock_option {
            options.push((key.to_owned(), boot.clock.to_string()));
        }
        options.push((console.multitap.key.to_owned(), multitap.to_owned()));
        for (key, value) in overrides {
            options.retain(|(k, _)| k != key);
            options.push((key.clone(), value.clone()));
        }
        let library = core_library(console)?;
        let mut core = Core::open(CoreSetup { library: &library, system_dir: &system_dir, save_dir: &save_dir, options, pad_device: console.pad_device })
            .map_err(|e| e.to_string())?;
        core.load_game(boot.disc).map_err(|e| e.to_string())?;
        // Said now rather than when the player looks for the save a game told them it made.
        if core.save_ram().len() != console.card_bytes {
            return Err(format!("the core gave a memory card of {} bytes, not {}", core.save_ram().len(), console.card_bytes));
        }
        // Every peer runs the same idle frames before play: the machine powers on inside the first
        // one and the BIOS has polled the pads (configuring the multitap) by the end. A state saved
        // before either can't be replayed identically, so rollback must never reach back there.
        for _ in 0..POWER_ON_FRAMES {
            core.run_frame(false);
        }
        // Loading recomputes some fields instead of restoring them (the CD drive's last sector,
        // for one), so a machine that has loaded a state differs from one that never has. Every
        // peer loads its own state once here, and rollback's loads then change nothing.
        let mut state = Vec::new();
        core.save_state(&mut state).map_err(|e| e.to_string())?;
        core.load_state(&state).map_err(|e| e.to_string())?;
        Ok(Machine { core, bios_label: bios.label, runs, gpu })
    }
}

/// A 128-bit fingerprint of a saved state, for peers to compare without sending the state.
pub fn state_checksum(state: &[u8]) -> u128 {
    xxhash_rust::xxh3::xxh3_128(state)
}
