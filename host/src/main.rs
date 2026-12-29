//! `rewind-host`: runs one emulated console for Amity's game window.
//!
//! ```text
//! rewind-host serve --token <hex> [console]           talk to the game window over a loopback WebSocket
//! rewind-host bench --console ps1 --bios <file> --disc <file> [--frames N] [--warmup N] [--players N] [--dump <file>] [--machine portable|native|solo]
//! rewind-host trace --console ps1 --bios <file> --disc <file> [--frames N] [--hash ram|state] [--from <state> --start N [--warm N [--warm-as <machine>]]] [--dump <file> --dump-at N] [--machine portable|native|solo]
//! rewind-host pace --console ps2 --bios <file> --disc <file> --from <state> [--frames N] [--machine portable|native|solo] [--realtime on] [--history off] [--profile <file>] [--times <file>] [--options k=v,...] [--pads from-to:buttons:x:y;...] [--dump <state>] [--shot <ppm>]
//! rewind-host identify --console ps1 --bios <file> | --disc <file>
//! ```

mod ahead;
#[cfg(not(target_os = "emscripten"))]
mod audio;
mod bench;
mod cheats;
mod consoles;
mod core;
mod ee;
#[cfg(not(target_os = "emscripten"))]
mod gpu;
mod guesses;
mod history;
mod host;
mod libretro;
mod machine;
mod media;
mod netplay;
mod pace;
mod pad;
mod place;
mod priority;
#[cfg(windows)]
mod sample;
mod savefile;
#[cfg(not(target_os = "emscripten"))]
mod server;
mod settings;
mod store;
#[cfg(not(target_os = "emscripten"))]
mod stretch;
mod trace;
mod jit;
mod vu;
#[cfg(target_os = "emscripten")]
mod web;
mod wire;

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::ExitCode;

use consoles::{Console, Kind};

/// `--key value` pairs after the command, and the plain words among them (the desktop passes the console as one).
struct Args(HashMap<String, String>, Vec<String>);

impl Args {
    fn parse(rest: impl Iterator<Item = String>) -> Result<Args, String> {
        let mut map = HashMap::new();
        let mut words = Vec::new();
        let mut rest = rest.peekable();
        while let Some(arg) = rest.next() {
            let Some(key) = arg.strip_prefix("--") else {
                words.push(arg);
                continue;
            };
            let value = rest.next().ok_or_else(|| format!("--{key} needs a value"))?;
            map.insert(key.to_owned(), value);
        }
        Ok(Args(map, words))
    }

    fn get(&self, key: &str) -> Option<&str> {
        self.0.get(key).map(String::as_str)
    }

    fn required(&self, key: &str) -> Result<&str, String> {
        self.get(key).ok_or_else(|| format!("missing --{key}"))
    }

    fn count(&self, key: &str, default: usize) -> Result<usize, String> {
        self.get(key).map_or(Ok(default), |v| v.parse().map_err(|e| format!("--{key}: {e}")))
    }

    fn path(&self, key: &str) -> Result<PathBuf, String> {
        self.required(key).map(PathBuf::from)
    }

    /// `--<flag> portable|native|solo`: a kind of machine (consoles.rs `Kind`).
    fn kind(&self, flag: &str) -> Result<Option<Kind>, String> {
        match self.get(flag) {
            None => Ok(None),
            Some("portable") => Ok(Some(Kind::Portable)),
            Some("native") => Ok(Some(Kind::Native)),
            Some("solo") => Ok(Some(Kind::Solo)),
            Some(other) => Err(format!("--{flag} takes portable, native or solo, not {other}")),
        }
    }

    /// `--machine`, what the run boots; portable by default.
    fn machine(&self) -> Result<Kind, String> {
        Ok(self.kind("machine")?.unwrap_or(Kind::Portable))
    }

    /// `--<flag> key=value,key=value`: `options`, the core's, and `settings`, the player's, changed for one run.
    fn pairs(&self, flag: &str) -> Result<Vec<(String, String)>, String> {
        self.get(flag).map_or(Ok(Vec::new()), |list| {
            list.split(',')
                .map(|pair| pair.split_once('=').map(|(k, v)| (k.to_owned(), v.to_owned())).ok_or_else(|| format!("--{flag}: {pair} is not key=value")))
                .collect()
        })
    }

    fn settings(&self) -> Result<settings::Selection, String> {
        Ok(self.pairs("settings")?.into_iter().collect())
    }

    /// `--console <id>`, or the first plain word.
    fn console(&self) -> Result<&'static Console, String> {
        let id = self.get("console").or(self.1.first().map(String::as_str)).ok_or("missing the console")?;
        consoles::console(id).ok_or_else(|| format!("unknown console {id}"))
    }
}

fn run() -> Result<(), String> {
    let mut argv = std::env::args().skip(1);
    let command = argv.next().ok_or("usage: rewind-host <serve|bench|trace|pace|identify|gpu> [--flags]")?;
    let args = Args::parse(argv)?;
    match command.as_str() {
        "bench" => bench::run(
            args.console()?,
            &args.path("bios")?,
            &args.path("disc")?,
            args.count("frames", bench::DEFAULT_FRAMES)?,
            args.count("warmup", bench::DEFAULT_WARMUP_FRAMES)?,
            args.count("players", bench::DEFAULT_PLAYERS)?,
            args.get("dump").map(std::path::Path::new),
            args.machine()?,
            &args.settings()?,
        ),
        "trace" => trace::run(
            args.console()?,
            &args.path("bios")?,
            &args.path("disc")?,
            args.count("frames", bench::DEFAULT_FRAMES)?,
            args.count("players", bench::DEFAULT_PLAYERS)?,
            match args.get("from") {
                Some(path) => Some(trace::Resume { frame: args.count("start", 0)?, warm: args.count("warm", 0)?, warm_as: args.kind("warm-as")?, path: path.as_ref() }),
                None => None,
            },
            match (args.get("dump"), args.get("dump-ram")) {
                (Some(path), None) => Some(trace::Dump { frame: args.count("dump-at", 0)?, path: path.as_ref(), ram_only: false }),
                (None, Some(path)) => Some(trace::Dump { frame: args.count("dump-at", 0)?, path: path.as_ref(), ram_only: true }),
                (None, None) => None,
                (Some(_), Some(_)) => return Err("trace takes one of --dump or --dump-ram".into()),
            },
            match args.get("shots") {
                Some(dir) => Some(trace::Shots { dir: dir.as_ref(), every: args.count("shot-every", 600)? }),
                None => None,
            },
            match args.get("hash") {
                None | Some("ram") => trace::Hash::Ram,
                Some("state") => trace::Hash::State,
                Some(other) => return Err(format!("--hash takes ram or state, not {other}")),
            },
            args.machine()?,
            &args.settings()?,
        ),
        "pace" => pace::run(pace::Run {
            console: args.console()?,
            bios: &args.path("bios")?,
            disc: &args.path("disc")?,
            from: &args.path("from")?,
            frames: args.count("frames", bench::DEFAULT_FRAMES)?,
            kind: args.machine()?,
            realtime: args.get("realtime") == Some("on"),
            history: args.get("history") != Some("off"),
            settings: args.settings()?,
            options: args.pairs("options")?,
            pads: args.get("pads").map(pace::parse_pads).transpose()?,
            dump: args.get("dump").map(std::path::Path::new),
            shot: args.get("shot").map(std::path::Path::new),
            profile: args.get("profile").map(std::path::Path::new),
            times: args.get("times").map(std::path::Path::new),
        }),
        #[cfg(not(target_os = "emscripten"))]
        "serve" => server::run(args.console()?, args.required("token")?),
        // The GPU a solo PS2 would draw on: what to run first where its picture is slow.
        #[cfg(not(target_os = "emscripten"))]
        "gpu" => {
            println!("{}", gpu::adapter_name().ok_or("no GPU with a Vulkan driver: the processor draws")?);
            Ok(())
        }
        "identify" => {
            let console = args.console()?;
            let line = match (args.get("bios"), args.get("disc")) {
                (Some(bios), None) => {
                    let known = media::identify_bios(console, bios.as_ref()).map_err(|e| e.to_string())?;
                    serde_json::json!({ "bios": known.label })
                }
                (None, Some(disc)) => {
                    serde_json::json!({ "disc": media::disc_identity(console, disc.as_ref()).map_err(|e| e.to_string())? })
                }
                _ => return Err("identify takes exactly one of --bios or --disc".into()),
            };
            println!("{line}");
            Ok(())
        }
        other => Err(format!("unknown command {other}")),
    }
}

fn main() -> ExitCode {
    priority::raise();
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("rewind-host: {message}");
            ExitCode::FAILURE
        }
    }
}
