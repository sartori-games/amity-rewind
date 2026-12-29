//! What a player may change about a console, as names the window knows, and the core options each stands for.
//!
//! The window sends a `Selection`; nothing else it says reaches a core. A name or a choice this helper doesn't know (a
//! newer window's) changes nothing.

use std::collections::BTreeMap;
use std::num::NonZero;

use crate::ahead;
use crate::consoles::{Console, Kind, Netcode};

/// The player's choices, by setting: `{"resolution": "2x"}`.
pub type Selection = BTreeMap<String, String>;

/// The setting that keeps a console off the GPU, and the choice that does.
const RENDERER: &str = "renderer";
const RENDERER_SOFTWARE: &str = "software";

/// The setting that runs a console ahead, by how many frames; anything else is none.
const RUN_AHEAD: &str = "runAhead";

/// Whose machine a setting changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    /// Only what this player sees: peers may differ.
    Screen,
    /// The emulated machine: every peer of a match runs the host's choice, or they part ways.
    Machine,
    /// The machine, in a way only a solo one may (`Boot::solo`): ignored on any other.
    Solo,
}

pub struct Setting {
    pub id: &'static str,
    pub scope: Scope,
    /// The core takes a change while it runs; otherwise it counts from the next boot.
    pub live: bool,
    /// The first is what a console starts with. One without options leaves the console's own.
    pub choices: &'static [Choice],
}

pub struct Choice {
    pub id: &'static str,
    pub options: &'static [(&'static str, &'static str)],
}

impl Setting {
    fn chosen(&self, selection: &Selection) -> &Choice {
        let wanted = selection.get(self.id);
        self.choices.iter().find(|c| Some(c.id) == wanted.map(String::as_str)).unwrap_or(&self.choices[0])
    }
}

/// How a console's machine is about to run, which decides the options its player's choices sit on.
#[derive(Clone, Copy)]
pub struct Runs {
    pub kind: Kind,
    /// Draws with the GPU: it is solo, this computer has one and the player didn't ask for software.
    pub gpu: bool,
}

/// Whether `selection` leaves the picture to the GPU, where there is one.
pub fn wants_gpu(selection: &Selection) -> bool {
    selection.get(RENDERER).map(String::as_str) != Some(RENDERER_SOFTWARE)
}

/// How many frames `selection` runs `console` ahead when it plays as `kind`: only alone, and only one that saves and
/// loads its state well inside a frame, as rollback needs too.
pub fn run_ahead(console: &Console, kind: Kind, selection: &Selection) -> u32 {
    if kind != Kind::Solo || console.netcode != Netcode::Rollback {
        return 0;
    }
    selection.get(RUN_AHEAD).and_then(|frames| frames.parse().ok()).filter(|frames| *frames <= ahead::FRAMES_MAX).unwrap_or(0)
}

/// The core options `console` boots with: its own, those for how it runs, and the player's over them.
pub fn core_options(console: &Console, runs: Runs, selection: &Selection) -> Vec<(String, String)> {
    let mut options: Vec<(String, String)> = Vec::new();
    let mut set = |list: &[(&str, &str)]| {
        for (key, value) in list {
            match options.iter_mut().find(|(k, _)| k == key) {
                Some((_, old)) => (*value).clone_into(old),
                None => options.push(((*key).to_owned(), (*value).to_owned())),
            }
        }
    };
    set(console.options);
    set((console.thread_options)(std::thread::available_parallelism().map_or(1, NonZero::get)));
    if runs.kind != Kind::Portable {
        set(console.native_options);
    }
    if runs.kind == Kind::Solo {
        set(console.solo_options);
    }
    if runs.gpu {
        set(console.gpu_options);
    }
    for setting in console.settings.iter().filter(|s| runs.kind == Kind::Solo || s.scope != Scope::Solo) {
        set(setting.chosen(selection).options);
    }
    options
}

/// The options a running console takes on at once when the selection becomes `selection`.
pub fn live_options(console: &Console, runs: Runs, selection: &Selection) -> Vec<(String, String)> {
    let live: Vec<&str> = console
        .settings
        .iter()
        .filter(|s| s.live)
        .flat_map(|s| s.choices.iter().flat_map(|c| c.options.iter().map(|(key, _)| *key)))
        .collect();
    core_options(console, runs, selection).into_iter().filter(|(key, _)| live.contains(&key.as_str())).collect()
}

/// The options that make a running console the `kind` two computers share, `Kind::Portable` or `Kind::Native`.
pub fn kind_options(console: &Console, kind: Kind) -> Vec<(String, String)> {
    let shared = |(key, native): &(&str, &str)| {
        let portable = console.options.iter().find(|(k, _)| k == key).map_or(*native, |(_, value)| *value);
        ((*key).to_owned(), if kind == Kind::Portable { portable } else { native }.to_owned())
    };
    console.native_options.iter().map(shared).collect()
}

const fn setting(id: &'static str, scope: Scope, live: bool, choices: &'static [Choice]) -> Setting {
    Setting { id, scope, live, choices }
}

/// A console starts as it did in its day, with its BIOS's animation, or goes straight to the disc.
const BOOT_INTRO: &str = "bootIntro";

pub const PS1_SETTINGS: &[Setting] = &[
    setting("resolution", Scope::Screen, true, &[
        Choice { id: "2x", options: &[("pcsx_rearmed_neon_enhancement_enable", "enabled")] },
        Choice { id: "1x", options: &[("pcsx_rearmed_neon_enhancement_enable", "disabled")] },
    ]),
    setting("trueColor", Scope::Screen, true, &[
        Choice { id: "on", options: &[("pcsx_rearmed_rgb32_output", "enabled")] },
        Choice { id: "off", options: &[("pcsx_rearmed_rgb32_output", "disabled")] },
    ]),
    // The console dithers into its own video memory, which peers compare.
    setting("dithering", Scope::Machine, true, &[
        Choice { id: "on", options: &[("pcsx_rearmed_dithering", "enabled")] },
        Choice { id: "off", options: &[("pcsx_rearmed_dithering", "disabled")] },
    ]),
    setting("soundQuality", Scope::Machine, true, &[
        Choice { id: "console", options: &[("pcsx_rearmed_spu_interpolation", "gaussian")] },
        Choice { id: "smooth", options: &[("pcsx_rearmed_spu_interpolation", "cubic")] },
        Choice { id: "simple", options: &[("pcsx_rearmed_spu_interpolation", "simple")] },
    ]),
    setting("fastLoading", Scope::Machine, true, &[
        Choice { id: "off", options: &[("pcsx_rearmed_cd_turbo", "disabled")] },
        Choice { id: "on", options: &[("pcsx_rearmed_cd_turbo", "enabled")] },
    ]),
    // The game reads back where the console projected its points (patches/pcsx_rearmed/0007).
    setting("widescreen", Scope::Machine, false, &[
        Choice { id: "off", options: &[("pcsx_rearmed_widescreen", "disabled")] },
        Choice { id: "16:9", options: &[("pcsx_rearmed_widescreen", "16:9")] },
        Choice { id: "16:10", options: &[("pcsx_rearmed_widescreen", "16:10")] },
        Choice { id: "21:9", options: &[("pcsx_rearmed_widescreen", "21:9")] },
    ]),
    // The core counts 57 for the console's own speed.
    setting("cpuSpeed", Scope::Solo, true, &[
        Choice { id: "100", options: &[("pcsx_rearmed_psxclock", "auto")] },
        Choice { id: "130", options: &[("pcsx_rearmed_psxclock", "75")] },
        Choice { id: "175", options: &[("pcsx_rearmed_psxclock", "100")] },
    ]),
    setting(BOOT_INTRO, Scope::Machine, false, &[
        Choice { id: "off", options: &[("pcsx_rearmed_show_bios_bootlogo", "disabled")] },
        Choice { id: "on", options: &[("pcsx_rearmed_show_bios_bootlogo", "enabled_no_pcsx")] },
    ]),
];

pub const PS2_SETTINGS: &[Setting] = &[
    setting(RENDERER, Scope::Solo, false, &[
        Choice { id: "auto", options: &[] },
        Choice { id: RENDERER_SOFTWARE, options: &[] },
    ]),
    setting("resolution", Scope::Solo, false, &[
        Choice { id: "auto", options: &[] },
        Choice { id: "1x", options: &[("pcsx2_upscale_multiplier", "1x (Native)")] },
        Choice { id: "2x", options: &[("pcsx2_upscale_multiplier", "2x")] },
        Choice { id: "3x", options: &[("pcsx2_upscale_multiplier", "3x")] },
        Choice { id: "4x", options: &[("pcsx2_upscale_multiplier", "4x")] },
        Choice { id: "6x", options: &[("pcsx2_upscale_multiplier", "6x")] },
        Choice { id: "8x", options: &[("pcsx2_upscale_multiplier", "8x")] },
    ]),
    setting("textureFilter", Scope::Solo, true, &[
        Choice { id: "console", options: &[("pcsx2_texture_filtering", "Bilinear (PS2)")] },
        Choice { id: "smooth", options: &[("pcsx2_texture_filtering", "Bilinear (Forced excluding sprite)")] },
        Choice { id: "sharp", options: &[("pcsx2_texture_filtering", "Nearest")] },
    ]),
    setting("anisotropic", Scope::Solo, true, &[
        Choice { id: "off", options: &[("pcsx2_anisotropic_filtering", "disabled")] },
        Choice { id: "4x", options: &[("pcsx2_anisotropic_filtering", "4x")] },
        Choice { id: "16x", options: &[("pcsx2_anisotropic_filtering", "16x")] },
    ]),
    setting("blending", Scope::Solo, true, &[
        Choice { id: "basic", options: &[("pcsx2_blending_accuracy", "Basic")] },
        Choice { id: "fast", options: &[("pcsx2_blending_accuracy", "Minimum")] },
        Choice { id: "medium", options: &[("pcsx2_blending_accuracy", "Medium")] },
        Choice { id: "high", options: &[("pcsx2_blending_accuracy", "High")] },
        Choice { id: "full", options: &[("pcsx2_blending_accuracy", "Full")] },
    ]),
    setting("dithering", Scope::Solo, true, &[
        Choice { id: "console", options: &[("pcsx2_dithering", "Unscaled")] },
        Choice { id: "fine", options: &[("pcsx2_dithering", "Scaled")] },
        Choice { id: "off", options: &[("pcsx2_dithering", "disabled")] },
    ]),
    setting("deinterlace", Scope::Screen, true, &[
        Choice { id: "auto", options: &[("pcsx2_deinterlace_mode", "Automatic")] },
        Choice { id: "adaptive", options: &[("pcsx2_deinterlace_mode", "Adaptive TFF")] },
        Choice { id: "blend", options: &[("pcsx2_deinterlace_mode", "Blend TFF")] },
        Choice { id: "bob", options: &[("pcsx2_deinterlace_mode", "Bob TFF")] },
        Choice { id: "weave", options: &[("pcsx2_deinterlace_mode", "Weave TFF")] },
        Choice { id: "off", options: &[("pcsx2_deinterlace_mode", "Off")] },
    ]),
    setting("deblur", Scope::Screen, true, &[
        Choice { id: "on", options: &[("pcsx2_pcrtc_antiblur", "enabled")] },
        Choice { id: "off", options: &[("pcsx2_pcrtc_antiblur", "disabled")] },
    ]),
    // The patches of the core's own database, written into the game's code: every peer runs the same.
    setting("widescreen", Scope::Machine, false, &[
        Choice { id: "off", options: &[("pcsx2_widescreen_hint", "disabled")] },
        Choice { id: "16:9", options: &[("pcsx2_widescreen_hint", "enabled (16:9)")] },
        Choice { id: "16:10", options: &[("pcsx2_widescreen_hint", "enabled (16:10)")] },
        Choice { id: "21:9", options: &[("pcsx2_widescreen_hint", "enabled (21:9)")] },
    ]),
    setting("sixtyFps", Scope::Machine, false, &[
        Choice { id: "off", options: &[("pcsx2_uncapped_framerate_hint", "disabled")] },
        Choice { id: "on", options: &[("pcsx2_uncapped_framerate_hint", "enabled")] },
    ]),
    setting("fastLoading", Scope::Machine, false, &[
        Choice { id: "off", options: &[("pcsx2_fastcdvd", "disabled")] },
        Choice { id: "on", options: &[("pcsx2_fastcdvd", "enabled")] },
    ]),
    setting(BOOT_INTRO, Scope::Machine, false, &[
        Choice { id: "off", options: &[("pcsx2_fastboot", "enabled")] },
        Choice { id: "on", options: &[("pcsx2_fastboot", "disabled")] },
    ]),
    setting("cpuSpeed", Scope::Solo, true, &[
        Choice { id: "100", options: &[("pcsx2_ee_cycle_rate", "100% (Normal Speed)")] },
        Choice { id: "50", options: &[("pcsx2_ee_cycle_rate", "50% (Underclock)")] },
        Choice { id: "75", options: &[("pcsx2_ee_cycle_rate", "75% (Underclock)")] },
        Choice { id: "130", options: &[("pcsx2_ee_cycle_rate", "130% (Overclock)")] },
        Choice { id: "180", options: &[("pcsx2_ee_cycle_rate", "180% (Overclock)")] },
    ]),
    setting("vuThread", Scope::Solo, false, &[
        Choice { id: "auto", options: &[] },
        Choice { id: "on", options: &[("pcsx2_mtvu", "enabled")] },
        Choice { id: "off", options: &[("pcsx2_mtvu", "disabled")] },
    ]),
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::consoles::{CONSOLES, console};

    const PORTABLE: Runs = Runs { kind: Kind::Portable, gpu: false };
    const SOLO: Runs = Runs { kind: Kind::Solo, gpu: false };
    const SOLO_GPU: Runs = Runs { kind: Kind::Solo, gpu: true };

    fn select(pairs: &[(&str, &str)]) -> Selection {
        pairs.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect()
    }

    fn option(options: &[(String, String)], key: &str) -> Option<String> {
        options.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone())
    }

    fn ps2() -> &'static Console {
        console("ps2").expect("the PS2 is a console")
    }

    #[test]
    fn a_choice_reaches_the_core_and_going_back_undoes_it() {
        let chosen = core_options(ps2(), SOLO_GPU, &select(&[("anisotropic", "16x")]));
        assert_eq!(option(&chosen, "pcsx2_anisotropic_filtering").as_deref(), Some("16x"));
        let back = live_options(ps2(), SOLO_GPU, &Selection::new());
        assert_eq!(option(&back, "pcsx2_anisotropic_filtering").as_deref(), Some("disabled"));
    }

    #[test]
    fn auto_resolution_follows_the_renderer_and_a_named_one_wins() {
        let key = "pcsx2_upscale_multiplier";
        assert_eq!(option(&core_options(ps2(), SOLO, &Selection::new()), key), None);
        assert_eq!(option(&core_options(ps2(), SOLO_GPU, &Selection::new()), key).as_deref(), Some("2x"));
        assert_eq!(option(&core_options(ps2(), SOLO_GPU, &select(&[("resolution", "4x")])), key).as_deref(), Some("4x"));
    }

    #[test]
    fn a_shared_machine_ignores_what_only_a_solo_one_may_change() {
        let selection = select(&[("cpuSpeed", "180"), ("vuThread", "on"), ("widescreen", "16:9")]);
        let options = core_options(ps2(), PORTABLE, &selection);
        assert_eq!(option(&options, "pcsx2_ee_cycle_rate").as_deref(), Some("100% (Normal Speed)"));
        assert_eq!(option(&options, "pcsx2_mtvu").as_deref(), Some("always"));
        assert_eq!(option(&options, "pcsx2_widescreen_hint").as_deref(), Some("enabled (16:9)"));
    }

    #[test]
    fn a_running_console_changes_kind_as_if_it_had_booted_that_way() {
        for console in CONSOLES {
            let booted = |kind| core_options(console, Runs { kind, gpu: false }, &Selection::new());
            for (from, to) in [(Kind::Portable, Kind::Native), (Kind::Native, Kind::Portable)] {
                let mut running = booted(from);
                for (key, value) in kind_options(console, to) {
                    running.iter_mut().find(|(k, _)| *k == key).expect("an option it booted with").1 = value;
                }
                assert_eq!(running, booted(to), "{} {from:?} to {to:?}", console.id);
            }
        }
    }

    #[test]
    fn only_a_solo_console_that_can_roll_back_runs_ahead() {
        let ps1 = console("ps1").expect("the PS1 is a console");
        let two = select(&[("runAhead", "2")]);
        assert_eq!(run_ahead(ps1, Kind::Solo, &two), 2);
        assert_eq!(run_ahead(ps1, Kind::Native, &two), 0);
        assert_eq!(run_ahead(ps2(), Kind::Solo, &two), 0);
        for other in ["off", "-1", "3", "1000000"] {
            assert_eq!(run_ahead(ps1, Kind::Solo, &select(&[("runAhead", other)])), 0, "{other}");
        }
    }

    #[test]
    fn what_the_helper_does_not_know_changes_nothing() {
        let plain = core_options(ps2(), SOLO, &Selection::new());
        assert_eq!(core_options(ps2(), SOLO, &select(&[("resolution", "99x"), ("bios", "/etc/passwd")])), plain);
    }

    #[test]
    fn a_live_change_never_touches_an_option_that_waits_for_a_boot() {
        for console in CONSOLES {
            let live = live_options(console, SOLO, &Selection::new());
            for setting in console.settings.iter().filter(|s| !s.live) {
                for (key, _) in setting.choices.iter().flat_map(|c| c.options) {
                    assert_eq!(option(&live, key), None, "{} {key}", setting.id);
                }
            }
        }
    }

    #[test]
    fn every_choice_of_a_live_setting_names_the_same_options() {
        for setting in CONSOLES.iter().flat_map(|c| c.settings).filter(|s| s.live) {
            let keys = |c: &Choice| c.options.iter().map(|(key, _)| *key).collect::<Vec<_>>();
            for choice in setting.choices {
                assert_eq!(keys(choice), keys(&setting.choices[0]), "{} {}", setting.id, choice.id);
            }
        }
    }
}
