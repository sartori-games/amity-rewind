//! A libretro core loaded into this process, and the frontend side of its callbacks.
//!
//! libretro callbacks carry no user pointer, so the frontend's state lives in globals: a process
//! hosts one core for its whole life. What changes as it runs (pictures, sound, pads) lives in a
//! thread-local of the thread that opened the core, which runs it. The fixed settings (directories,
//! options) are shared, because some cores ask for them from threads of their own: LRPS2 reads
//! options on its emulated CPU's thread.

use std::cell::RefCell;
use std::ffi::{c_char, c_int, c_uint, c_void, CStr, CString};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::RwLock;

#[cfg(not(target_os = "emscripten"))]
use libloading::Library;

#[cfg(not(target_os = "emscripten"))]
use crate::gpu;
use crate::libretro as lr;
use crate::pad::{Motors, Pad};

/// Controller ports the frontend exposes: the four slots of two multitaps.
pub const MAX_PORTS: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PixelFormat {
    Rgb1555,
    Xrgb8888,
    Rgb565,
    /// R, G, B, A in memory: a picture read back from the GPU. No core hands one over in memory.
    Rgba8888,
}

impl PixelFormat {
    pub fn bytes_per_pixel(self) -> usize {
        match self {
            PixelFormat::Xrgb8888 | PixelFormat::Rgba8888 => 4,
            PixelFormat::Rgb1555 | PixelFormat::Rgb565 => 2,
        }
    }
}

/// The last picture the core drew, rows packed without the core's pitch.
pub struct Picture {
    pub width: u32,
    pub height: u32,
    pub format: PixelFormat,
    pub pixels: Vec<u8>,
    /// Bumped each time the core draws, so a reader can tell a new picture from a duplicate.
    pub serial: u64,
}

/// What the core may ask from any thread, from `Core::open` until the core is dropped.
struct Settings {
    system_dir: CString,
    save_dir: CString,
    options: Vec<(CString, CString)>,
    /// Values `Core::set_options` replaced: the core may still hold their pointers.
    replaced: Vec<CString>,
    /// The options changed since the core last asked.
    changed: bool,
}

static SETTINGS: RwLock<Option<Settings>> = RwLock::new(None);

struct Frontend {
    pixel_format: PixelFormat,
    av_enable: i32,
    pads: [Pad; MAX_PORTS],
    /// What the game has each port's motors do.
    motors: [Motors; MAX_PORTS],
    picture: Picture,
    /// The GPU context the core asked for while loading its game, and how it wants its device made.
    #[cfg(not(target_os = "emscripten"))]
    context: Option<(lr::HwRenderCallback, *const gpu::Negotiation)>,
    /// What the core draws with once that context is up; none when it draws in memory.
    #[cfg(not(target_os = "emscripten"))]
    gpu: Option<gpu::Gpu>,
    /// The shape the picture is shown at, width over height, which its pixels alone don't say.
    aspect: f32,
    timing: Timing,
    /// Interleaved stereo samples produced since the last `take_audio`.
    audio: Vec<i16>,
    /// Inside `save_for_rollback` or `restore`: the core is told the state is a rollback's.
    rolling_back: bool,
}

/// How fast the console runs. A PS2 says so only once its game has chosen a video mode: a European one starts at the
/// American rate and goes to 50 frames a second.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Timing {
    fps: f64,
    /// Of its sound, in Hz.
    sample_rate: f64,
}

impl Timing {
    /// Before a core names its own, and in place of numbers no console has.
    const DEFAULT: Timing = Timing { fps: 60.0, sample_rate: 44_100.0 };

    fn of(timing: &lr::SystemTiming) -> Timing {
        let usable = |v: f64| v.is_finite() && v >= 1.0;
        if usable(timing.fps) && usable(timing.sample_rate) { Timing { fps: timing.fps, sample_rate: timing.sample_rate } } else { Timing::DEFAULT }
    }
}

thread_local! {
    static FRONTEND: RefCell<Option<Frontend>> = const { RefCell::new(None) };
}

/// libretro cores keep global state: a second core in the same process would share it.
static CORE_OPEN: AtomicBool = AtomicBool::new(false);

fn with_frontend<R>(f: impl FnOnce(&mut Frontend) -> R) -> R {
    FRONTEND.with(|cell| f(cell.borrow_mut().as_mut().expect("core callback outside an open core")))
}

/// For callbacks: `f` on the frontend when called on the core's own thread, None on another
/// (a panic can't unwind out of a C callback, it would abort the process).
fn on_core_thread<R>(f: impl FnOnce(&mut Frontend) -> R) -> Option<R> {
    FRONTEND.with(|cell| cell.try_borrow_mut().ok()?.as_mut().map(f))
}

#[derive(Debug)]
pub enum CoreError {
    AlreadyOpen,
    Library(String),
    ApiVersion(u32),
    LoadGame,
    /// The core asked for a GPU and couldn't have it; the message is the driver's.
    Gpu(String),
    Serialize,
    Unserialize,
}

impl std::fmt::Display for CoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CoreError::AlreadyOpen => write!(f, "a core is already open in this process"),
            CoreError::Library(e) => write!(f, "core library: {e}"),
            CoreError::ApiVersion(v) => write!(f, "core speaks libretro API {v}, expected {}", lr::API_VERSION),
            CoreError::LoadGame => write!(f, "the core refused the disc"),
            CoreError::Gpu(e) => write!(f, "graphics: {e}"),
            CoreError::Serialize => write!(f, "the core could not save its state"),
            CoreError::Unserialize => write!(f, "the core refused the state"),
        }
    }
}

impl std::error::Error for CoreError {}

/// The core's entry points, as libretro.h declares them.
struct Api {
    api_version: unsafe extern "C" fn() -> c_uint,
    set_environment: unsafe extern "C" fn(lr::EnvironmentFn),
    set_video_refresh: unsafe extern "C" fn(lr::VideoRefreshFn),
    set_audio_sample: unsafe extern "C" fn(lr::AudioSampleFn),
    set_audio_sample_batch: unsafe extern "C" fn(lr::AudioSampleBatchFn),
    set_input_poll: unsafe extern "C" fn(lr::InputPollFn),
    set_input_state: unsafe extern "C" fn(lr::InputStateFn),
    init: unsafe extern "C" fn(),
    deinit: unsafe extern "C" fn(),
    run: unsafe extern "C" fn(),
    reset: unsafe extern "C" fn(),
    load_game: unsafe extern "C" fn(*const lr::GameInfo) -> bool,
    unload_game: unsafe extern "C" fn(),
    get_system_av_info: unsafe extern "C" fn(*mut lr::SystemAvInfo),
    set_controller_port_device: unsafe extern "C" fn(c_uint, c_uint),
    serialize_size: unsafe extern "C" fn() -> usize,
    serialize: unsafe extern "C" fn(*mut c_void, usize) -> bool,
    unserialize: unsafe extern "C" fn(*const c_void, usize) -> bool,
    get_memory_data: unsafe extern "C" fn(c_uint) -> *mut c_void,
    get_memory_size: unsafe extern "C" fn(c_uint) -> usize,
    cheat_reset: unsafe extern "C" fn(),
    cheat_set: unsafe extern "C" fn(c_uint, bool, *const c_char),
}

/// Where the entry points live: a shared library shipped next to the desktop's helper, which
/// stays loaded while the core is open.
#[cfg(not(target_os = "emscripten"))]
type Linkage = Library;

#[cfg(not(target_os = "emscripten"))]
fn link(library: &Path) -> Result<(Api, Linkage), CoreError> {
    let error = |e: libloading::Error| CoreError::Library(e.to_string());
    // SAFETY: loading a core runs its static constructors; the library is one Rewind ships,
    // verified against the release signature before this process was started.
    let library = unsafe { Library::new(library) }.map_err(error)?;
    // SAFETY: every symbol below is declared by libretro.h with exactly these signatures, and
    // the pointers stay valid while `library`, returned alongside them, is loaded.
    let api = unsafe {
        macro_rules! sym {
            ($name:literal) => {
                *library.get(concat!($name, "\0").as_bytes()).map_err(error)?
            };
        }
        Api {
            api_version: sym!("retro_api_version"),
            set_environment: sym!("retro_set_environment"),
            set_video_refresh: sym!("retro_set_video_refresh"),
            set_audio_sample: sym!("retro_set_audio_sample"),
            set_audio_sample_batch: sym!("retro_set_audio_sample_batch"),
            set_input_poll: sym!("retro_set_input_poll"),
            set_input_state: sym!("retro_set_input_state"),
            init: sym!("retro_init"),
            deinit: sym!("retro_deinit"),
            run: sym!("retro_run"),
            reset: sym!("retro_reset"),
            load_game: sym!("retro_load_game"),
            unload_game: sym!("retro_unload_game"),
            get_system_av_info: sym!("retro_get_system_av_info"),
            set_controller_port_device: sym!("retro_set_controller_port_device"),
            serialize_size: sym!("retro_serialize_size"),
            serialize: sym!("retro_serialize"),
            unserialize: sym!("retro_unserialize"),
            get_memory_data: sym!("retro_get_memory_data"),
            get_memory_size: sym!("retro_get_memory_size"),
            cheat_reset: sym!("retro_cheat_reset"),
            cheat_set: sym!("retro_cheat_set"),
        }
    };
    Ok((api, library))
}

/// The web build links one console's core into the module (`build.rs`): a browser can't load a
/// second library at run time, and a wasm module holds one set of `retro_*` symbols.
#[cfg(target_os = "emscripten")]
type Linkage = ();

#[cfg(target_os = "emscripten")]
mod linked {
    use super::*;
    unsafe extern "C" {
        pub fn retro_api_version() -> c_uint;
        pub fn retro_set_environment(f: lr::EnvironmentFn);
        pub fn retro_set_video_refresh(f: lr::VideoRefreshFn);
        pub fn retro_set_audio_sample(f: lr::AudioSampleFn);
        pub fn retro_set_audio_sample_batch(f: lr::AudioSampleBatchFn);
        pub fn retro_set_input_poll(f: lr::InputPollFn);
        pub fn retro_set_input_state(f: lr::InputStateFn);
        pub fn retro_init();
        pub fn retro_deinit();
        pub fn retro_run();
        pub fn retro_reset();
        pub fn retro_load_game(game: *const lr::GameInfo) -> bool;
        pub fn retro_unload_game();
        pub fn retro_get_system_av_info(info: *mut lr::SystemAvInfo);
        pub fn retro_set_controller_port_device(port: c_uint, device: c_uint);
        pub fn retro_serialize_size() -> usize;
        pub fn retro_serialize(data: *mut c_void, size: usize) -> bool;
        pub fn retro_unserialize(data: *const c_void, size: usize) -> bool;
        pub fn retro_get_memory_data(id: c_uint) -> *mut c_void;
        pub fn retro_get_memory_size(id: c_uint) -> usize;
        pub fn retro_cheat_reset();
        pub fn retro_cheat_set(index: c_uint, enabled: bool, code: *const c_char);
    }
}

#[cfg(target_os = "emscripten")]
fn link(_library: &Path) -> Result<(Api, Linkage), CoreError> {
    use linked::*;
    Ok((
        Api {
            api_version: retro_api_version,
            set_environment: retro_set_environment,
            set_video_refresh: retro_set_video_refresh,
            set_audio_sample: retro_set_audio_sample,
            set_audio_sample_batch: retro_set_audio_sample_batch,
            set_input_poll: retro_set_input_poll,
            set_input_state: retro_set_input_state,
            init: retro_init,
            deinit: retro_deinit,
            run: retro_run,
            reset: retro_reset,
            load_game: retro_load_game,
            unload_game: retro_unload_game,
            get_system_av_info: retro_get_system_av_info,
            set_controller_port_device: retro_set_controller_port_device,
            serialize_size: retro_serialize_size,
            serialize: retro_serialize,
            unserialize: retro_unserialize,
            get_memory_data: retro_get_memory_data,
            get_memory_size: retro_get_memory_size,
            cheat_reset: retro_cheat_reset,
            cheat_set: retro_cheat_set,
        },
        (),
    ))
}

pub struct Core {
    api: Api,
    game_loaded: bool,
    pad_device: c_uint,
    /// It runs cheat codes (`set_cheats`).
    cheating: bool,
    /// Kept last: the function pointers above may point into it.
    _linkage: Linkage,
}

pub struct CoreSetup<'a> {
    /// The shared library to load; the web build ignores it (its core is linked in).
    pub library: &'a Path,
    /// Where the core looks for its BIOS; holds only the player's dump under the core's file name.
    pub system_dir: &'a Path,
    pub save_dir: &'a Path,
    pub options: Vec<(String, String)>,
    /// What every port is plugged with (`retro_set_controller_port_device`): each core names its pad its own way.
    pub pad_device: c_uint,
}

fn c_path(path: &Path) -> CString {
    CString::new(path.to_string_lossy().as_bytes()).expect("paths have no NUL byte")
}

impl Core {
    pub fn open(setup: CoreSetup<'_>) -> Result<Core, CoreError> {
        if CORE_OPEN.swap(true, Ordering::AcqRel) {
            return Err(CoreError::AlreadyOpen);
        }
        let opened = Self::open_library(setup);
        if opened.is_err() {
            CORE_OPEN.store(false, Ordering::Release);
        }
        opened
    }

    fn open_library(setup: CoreSetup<'_>) -> Result<Core, CoreError> {
        let pad_device = setup.pad_device;
        let options = setup
            .options
            .into_iter()
            .map(|(k, v)| (CString::new(k).expect("option key"), CString::new(v).expect("option value")))
            .collect();
        *SETTINGS.write().expect("settings lock") =
            Some(Settings { system_dir: c_path(setup.system_dir), save_dir: c_path(setup.save_dir), options, replaced: Vec::new(), changed: false });
        FRONTEND.with(|cell| {
            *cell.borrow_mut() = Some(Frontend {
                pixel_format: PixelFormat::Rgb1555,
                av_enable: lr::AV_ENABLE_VIDEO | lr::AV_ENABLE_AUDIO,
                pads: [Pad::default(); MAX_PORTS],
                motors: [Motors::default(); MAX_PORTS],
                picture: Picture { width: 0, height: 0, format: PixelFormat::Rgb1555, pixels: Vec::new(), serial: 0 },
                #[cfg(not(target_os = "emscripten"))]
                context: None,
                #[cfg(not(target_os = "emscripten"))]
                gpu: None,
                aspect: DEFAULT_ASPECT,
                timing: Timing::DEFAULT,
                audio: Vec::new(),
                rolling_back: false,
            })
        });

        let (api, linkage) = link(setup.library)?;
        // SAFETY: plain calls into the core, in libretro's order: callbacks before init.
        unsafe {
            let version = (api.api_version)();
            if version != lr::API_VERSION {
                return Err(CoreError::ApiVersion(version));
            }
            (api.set_environment)(environment);
            (api.set_video_refresh)(video_refresh);
            (api.set_audio_sample)(audio_sample);
            (api.set_audio_sample_batch)(audio_sample_batch);
            (api.set_input_poll)(input_poll);
            (api.set_input_state)(input_state);
            (api.init)();
        }
        Ok(Core { api, game_loaded: false, pad_device, cheating: false, _linkage: linkage })
    }

    /// Loads a disc by path (the core streams it from disk; it is never read whole into memory).
    pub fn load_game(&mut self, disc: &Path) -> Result<(), CoreError> {
        let path = c_path(disc);
        let info = lr::GameInfo { path: path.as_ptr(), data: std::ptr::null(), size: 0, meta: std::ptr::null() };
        // SAFETY: `info` and the path it points at outlive the call; the core copies the path.
        if !unsafe { (self.api.load_game)(&info) } {
            return Err(CoreError::LoadGame);
        }
        self.game_loaded = true;
        #[cfg(not(target_os = "emscripten"))]
        open_gpu()?;
        let mut av = lr::SystemAvInfo::default();
        // SAFETY: a loaded core fills the struct it is handed.
        unsafe { (self.api.get_system_av_info)(&mut av) };
        with_frontend(|f| f.take_av_info(&av));
        for port in 0..MAX_PORTS as c_uint {
            // SAFETY: plain call into the loaded core.
            unsafe { (self.api.set_controller_port_device)(port, self.pad_device) };
        }
        Ok(())
    }

    pub fn set_pads(&mut self, pads: &[Pad]) {
        with_frontend(|f| {
            f.pads = [Pad::default(); MAX_PORTS];
            f.pads[..pads.len()].copy_from_slice(pads);
        });
    }

    /// How each port's motors run after the last frame.
    pub fn motors(&self) -> [Motors; MAX_PORTS] {
        with_frontend(|f| f.motors)
    }

    /// Emulates one frame, heard only when `heard`: not one replayed in a rollback, whose sound has played already. The
    /// picture is always the newest frame's, since a game that draws every second frame may draw on the unheard one.
    pub fn run_frame(&mut self, heard: bool) {
        let flags = if heard { lr::AV_ENABLE_VIDEO | lr::AV_ENABLE_AUDIO } else { 0 };
        with_frontend(|f| f.av_enable = flags);
        // SAFETY: plain call into the loaded core, on the thread that owns the frontend state.
        unsafe { (self.api.run)() };
    }

    /// Changes options the core reads while it runs; it takes them on at its next frame.
    pub fn set_options(&mut self, options: Vec<(String, String)>) {
        let mut settings = SETTINGS.write().expect("settings lock");
        let Some(s) = settings.as_mut() else { return };
        for (key, value) in options {
            let (key, value) = (CString::new(key).expect("option key"), CString::new(value).expect("option value"));
            match s.options.iter_mut().find(|(k, _)| *k == key) {
                Some((_, old)) if *old == value => continue,
                Some((_, old)) => s.replaced.push(std::mem::replace(old, value)),
                None => s.options.push((key, value)),
            }
            s.changed = true;
        }
    }

    pub fn reset(&mut self) {
        // SAFETY: plain call into the loaded core.
        unsafe { (self.api.reset)() };
    }

    /// Runs `codes`, and no other, once a frame from the next on. Each is one that `cheats::read` checked. A core that
    /// has none and gets none isn't touched: changing them stops the PS2's processors for a moment.
    pub fn set_cheats(&mut self, codes: &[String]) {
        if codes.is_empty() && !self.cheating {
            return;
        }
        self.cheating = !codes.is_empty();
        // SAFETY: plain calls into the loaded core, which copies each code.
        unsafe {
            (self.api.cheat_reset)();
            for (i, code) in codes.iter().enumerate() {
                let code = CString::new(code.as_str()).expect("a checked code is hex");
                (self.api.cheat_set)(i as c_uint, true, code.as_ptr());
            }
        }
    }

    pub fn state_size(&self) -> usize {
        // SAFETY: plain call into the loaded core.
        unsafe { (self.api.serialize_size)() }
    }

    /// Saves the machine into `out`, resized to the core's state size.
    pub fn save_state(&mut self, out: &mut Vec<u8>) -> Result<(), CoreError> {
        out.resize(self.state_size(), 0);
        // SAFETY: `out` holds exactly the bytes the core asked for.
        if unsafe { (self.api.serialize)(out.as_mut_ptr().cast(), out.len()) } {
            Ok(())
        } else {
            Err(CoreError::Serialize)
        }
    }

    /// `save_state` for a state `restore` may put back soon: the core also keeps what it shows and leaves out of its
    /// states, such as a picture drawn sharper than the console's (patches/pcsx_rearmed/0004).
    pub fn save_for_rollback(&mut self, out: &mut Vec<u8>) -> Result<(), CoreError> {
        with_frontend(|f| f.rolling_back = true);
        let saved = self.save_state(out);
        with_frontend(|f| f.rolling_back = false);
        saved
    }

    pub fn load_state(&mut self, state: &[u8]) -> Result<(), CoreError> {
        // A core that remembers how they ran says so while it loads.
        with_frontend(|f| f.motors = [Motors::default(); MAX_PORTS]);
        // SAFETY: the core only reads `state.len()` bytes.
        if unsafe { (self.api.unserialize)(state.as_ptr().cast(), state.len()) } {
            Ok(())
        } else {
            Err(CoreError::Unserialize)
        }
    }

    /// Puts the machine back exactly where it was when it saved `state` and its memory card held `card`. Unlike
    /// `load_state`, the game sees no sign of it: the core doesn't mark the card as one that may have changed.
    pub fn restore(&mut self, state: &[u8], card: &[u8]) -> Result<(), CoreError> {
        with_frontend(|f| f.rolling_back = true);
        let loaded = self.load_state(state);
        with_frontend(|f| f.rolling_back = false);
        loaded?;
        let ram = self.save_ram();
        // A core without a card in memory has nothing to put back; a card of another size is another console's.
        if ram.len() == card.len() {
            ram.copy_from_slice(card);
        }
        Ok(())
    }

    /// The memory card the core keeps in memory (`RETRO_MEMORY_SAVE_RAM`), empty if it has none.
    pub fn save_ram(&mut self) -> &mut [u8] {
        // SAFETY: the core owns this buffer for as long as the game is loaded, and `self` is
        // borrowed mutably for the slice's life, so nothing runs the core meanwhile.
        unsafe {
            let size = (self.api.get_memory_size)(lr::MEMORY_SAVE_RAM);
            let data = (self.api.get_memory_data)(lr::MEMORY_SAVE_RAM);
            if data.is_null() || size == 0 {
                return &mut [];
            }
            std::slice::from_raw_parts_mut(data.cast(), size)
        }
    }

    /// The console's main RAM (`RETRO_MEMORY_SYSTEM_RAM`), empty if the core exposes none.
    pub fn system_ram(&self) -> &[u8] {
        // SAFETY: as for `save_ram`; shared, since nothing here writes it.
        unsafe {
            let size = (self.api.get_memory_size)(lr::MEMORY_SYSTEM_RAM);
            let data = (self.api.get_memory_data)(lr::MEMORY_SYSTEM_RAM);
            if data.is_null() || size == 0 {
                return &[];
            }
            std::slice::from_raw_parts(data.cast(), size)
        }
    }

    /// Brings the GPU's oldest finished picture into `with_picture`'s; with `wait`, waits for the newest. True when
    /// one more may still be on its way. A core that draws in memory has nothing to collect.
    pub fn collect_picture(&mut self, wait: bool) -> bool {
        #[cfg(not(target_os = "emscripten"))]
        return with_frontend(|f| {
            let Frontend { gpu: Some(gpu), picture, .. } = f else { return false };
            let mut keep = |width, height, format, pixels: &[u8]| {
                (picture.width, picture.height, picture.format) = (width, height, format);
                picture.pixels.clear();
                picture.pixels.extend_from_slice(pixels);
                picture.serial += 1;
            };
            // One a call unless waiting, so the window gets every picture that made it in time.
            while gpu.collect(wait, &mut keep) {
                if !wait {
                    break;
                }
            }
            gpu.pending()
        });
        #[cfg(target_os = "emscripten")]
        {
            let _ = wait;
            false
        }
    }

    /// Frames the console makes in a second, now: a game may change it.
    pub fn fps(&self) -> f64 {
        with_frontend(|f| f.timing.fps)
    }

    /// Of the console's sound, in Hz.
    pub fn sample_rate(&self) -> f64 {
        with_frontend(|f| f.timing.sample_rate)
    }

    /// The GPU it draws with stopped answering: no picture comes any more.
    pub fn lost_gpu(&self) -> bool {
        #[cfg(not(target_os = "emscripten"))]
        return with_frontend(|f| f.gpu.as_ref().is_some_and(gpu::Gpu::lost));
        #[cfg(target_os = "emscripten")]
        false
    }

    /// The shape the picture is shown at, width over height.
    pub fn aspect(&self) -> f32 {
        with_frontend(|f| f.aspect)
    }

    pub fn with_picture<R>(&self, f: impl FnOnce(&Picture) -> R) -> R {
        with_frontend(|front| f(&front.picture))
    }

    /// Moves out the samples produced since the last call, leaving `into` with them.
    pub fn take_audio(&mut self, into: &mut Vec<i16>) {
        with_frontend(|f| {
            into.clear();
            std::mem::swap(into, &mut f.audio);
        });
    }
}

/// Makes the GPU context the core asked for while loading, if it did, and tells it to start drawing.
#[cfg(not(target_os = "emscripten"))]
fn open_gpu() -> Result<(), CoreError> {
    let Some((callback, negotiation)) = with_frontend(|f| f.context) else { return Ok(()) };
    // SAFETY: the core keeps the interface it handed over alive until its device is destroyed.
    let negotiation = unsafe { negotiation.as_ref() }.ok_or_else(|| CoreError::Gpu("the core didn't say how to make its device".into()))?;
    let gpu = gpu::Gpu::open(negotiation).map_err(CoreError::Gpu)?;
    with_frontend(|f| f.gpu = Some(gpu));
    if let Some(reset) = callback.context_reset {
        // SAFETY: the context is up; the core calls back for its interface, so nothing here holds the frontend.
        unsafe { reset() };
    }
    Ok(())
}

/// Lets the core free what it holds on the GPU, before the game and the device go.
#[cfg(not(target_os = "emscripten"))]
fn close_gpu() {
    let Some((callback, _)) = with_frontend(|f| f.gpu.as_ref().and(f.context)) else { return };
    if let Some(destroy) = callback.context_destroy {
        // SAFETY: as for `context_reset` in `open_gpu`.
        unsafe { destroy() };
    }
}

/// A core that names no aspect ratio means its pixels are square on a television of this shape.
const DEFAULT_ASPECT: f32 = 4.0 / 3.0;

fn shown_aspect(ratio: f32) -> f32 {
    if ratio.is_finite() && ratio > 0.0 { ratio } else { DEFAULT_ASPECT }
}

impl Drop for Core {
    fn drop(&mut self) {
        #[cfg(not(target_os = "emscripten"))]
        close_gpu();
        // SAFETY: the core is torn down in libretro's order before the library unloads.
        unsafe {
            if self.game_loaded {
                (self.api.unload_game)();
            }
            (self.api.deinit)();
        }
        // The device goes with the frontend, once the core no longer knows it; taken out first, as its last calls
        // into the core may come back here.
        let frontend = FRONTEND.with(|cell| cell.borrow_mut().take());
        drop(frontend);
        *SETTINGS.write().expect("settings lock") = None;
        CORE_OPEN.store(false, Ordering::Release);
    }
}

unsafe extern "C" fn environment(cmd: c_uint, data: *mut c_void) -> bool {
    // SAFETY: `data` is what libretro.h defines for each command.
    if let Some(answered) = unsafe { shared_setting(cmd, data) } {
        return answered;
    }
    on_core_thread(|f| match cmd {
        lr::ENV_GET_SAVESTATE_CONTEXT if f.rolling_back => {
            unsafe { *data.cast::<c_int>() = lr::SAVESTATE_CONTEXT_ROLLBACK };
            true
        }
        lr::ENV_SET_PIXEL_FORMAT => {
            let format = match unsafe { *data.cast::<c_uint>() } {
                lr::PIXEL_FORMAT_0RGB1555 => PixelFormat::Rgb1555,
                lr::PIXEL_FORMAT_XRGB8888 => PixelFormat::Xrgb8888,
                lr::PIXEL_FORMAT_RGB565 => PixelFormat::Rgb565,
                _ => return false,
            };
            f.pixel_format = format;
            true
        }
        lr::ENV_SET_GEOMETRY => {
            f.aspect = shown_aspect(unsafe { &*data.cast::<lr::GameGeometry>() }.aspect_ratio);
            true
        }
        lr::ENV_SET_SYSTEM_AV_INFO => {
            f.take_av_info(unsafe { &*data.cast::<lr::SystemAvInfo>() });
            true
        }
        #[cfg(not(target_os = "emscripten"))]
        lr::ENV_SET_HW_RENDER => {
            let callback = unsafe { *data.cast::<lr::HwRenderCallback>() };
            if callback.context_type != lr::HW_CONTEXT_VULKAN {
                return false;
            }
            f.context = Some((callback, std::ptr::null()));
            true
        }
        #[cfg(not(target_os = "emscripten"))]
        lr::ENV_SET_HW_RENDER_NEGOTIATION => {
            let Some((_, negotiation)) = &mut f.context else { return false };
            *negotiation = data.cast_const().cast();
            true
        }
        #[cfg(not(target_os = "emscripten"))]
        lr::ENV_GET_HW_RENDER_NEGOTIATION_SUPPORT => {
            // The struct starts with the interface's kind; the answer goes in the version after it.
            unsafe { *data.cast::<c_uint>().add(1) = gpu::NEGOTIATION_VERSION };
            true
        }
        #[cfg(not(target_os = "emscripten"))]
        lr::ENV_GET_HW_RENDER_INTERFACE => {
            let Some(gpu) = &f.gpu else { return false };
            unsafe { *data.cast::<*const c_void>() = gpu.interface() };
            true
        }
        lr::ENV_GET_RUMBLE_INTERFACE => {
            unsafe { *data.cast::<lr::RumbleInterface>() = lr::RumbleInterface { set_rumble_state: Some(set_rumble_state) } };
            true
        }
        lr::ENV_GET_AUDIO_VIDEO_ENABLE => {
            if !data.is_null() {
                unsafe { *data.cast::<i32>() = f.av_enable };
            }
            true
        }
        _ => false,
    })
    // Another thread asking for per-frame state: there is none for it.
    .unwrap_or(false)
}

/// The commands answered from the fixed settings, on any thread; None for every other command.
unsafe fn shared_setting(cmd: c_uint, data: *mut c_void) -> Option<bool> {
    if cmd == lr::ENV_VU_COMPILER {
        // SAFETY: the core passes its `VuCompiler`.
        return Some(unsafe { crate::vu::offer(data) });
    }
    if cmd == lr::ENV_EE_COMPILER {
        // SAFETY: the core passes its `EeCompiler`.
        return Some(unsafe { crate::ee::offer(data) });
    }
    if cmd == lr::ENV_GET_VARIABLE_UPDATE {
        // Taken only when there is a change: the core asks every frame, and its threads read the options meanwhile.
        let changed = SETTINGS.read().ok()?.as_ref()?.changed && std::mem::take(&mut SETTINGS.write().ok()?.as_mut()?.changed);
        // SAFETY: the core passes a `bool *`.
        unsafe { *data.cast::<bool>() = changed };
        return Some(true);
    }
    let settings = SETTINGS.read().ok()?;
    let s = settings.as_ref()?;
    Some(match cmd {
        lr::ENV_GET_SYSTEM_DIRECTORY => {
            // SAFETY: the core passes a `const char **`; the string lives until the core is dropped.
            unsafe { *data.cast::<*const c_char>() = s.system_dir.as_ptr() };
            true
        }
        lr::ENV_GET_SAVE_DIRECTORY => {
            unsafe { *data.cast::<*const c_char>() = s.save_dir.as_ptr() };
            true
        }
        lr::ENV_GET_VARIABLE => {
            let var = unsafe { &mut *data.cast::<lr::Variable>() };
            let key = unsafe { CStr::from_ptr(var.key) };
            match s.options.iter().find(|(k, _)| k.as_c_str() == key) {
                Some((_, value)) => {
                    var.value = value.as_ptr();
                    true
                }
                None => {
                    var.value = std::ptr::null();
                    false
                }
            }
        }
        lr::ENV_GET_CAN_DUPE | lr::ENV_GET_INPUT_BITMASKS => {
            if !data.is_null() {
                unsafe { *data.cast::<bool>() = true };
            }
            true
        }
        // Version 0: the core registers its options with SET_VARIABLES, which we ignore (ours are settings.rs's).
        lr::ENV_GET_CORE_OPTIONS_VERSION => {
            unsafe { *data.cast::<c_uint>() = 0 };
            true
        }
        _ => return None,
    })
}

unsafe extern "C" fn video_refresh(data: *const c_void, width: c_uint, height: c_uint, pitch: usize) {
    // NULL means "same picture as last frame" (we answered GET_CAN_DUPE).
    if data.is_null() {
        return;
    }
    #[cfg(not(target_os = "emscripten"))]
    if data == lr::HW_FRAME_BUFFER_VALID {
        on_core_thread(|f| {
            if let Some(gpu) = &f.gpu {
                gpu.capture(width, height);
            }
        });
        return;
    }
    on_core_thread(|f| {
        let bpp = f.pixel_format.bytes_per_pixel();
        let row = width as usize * bpp;
        let pic = &mut f.picture;
        pic.width = width;
        pic.height = height;
        pic.format = f.pixel_format;
        pic.pixels.resize(row * height as usize, 0);
        // SAFETY: the core hands `height` rows of `pitch` bytes, each holding at least `row` bytes.
        let source = unsafe { std::slice::from_raw_parts(data.cast::<u8>(), pitch * (height as usize - 1) + row) };
        for (y, dest) in pic.pixels.chunks_exact_mut(row).enumerate() {
            dest.copy_from_slice(&source[y * pitch..y * pitch + row]);
        }
        pic.serial += 1;
    });
}

impl Frontend {
    fn take_av_info(&mut self, av: &lr::SystemAvInfo) {
        self.timing = Timing::of(&av.timing);
        self.aspect = shown_aspect(av.geometry.aspect_ratio);
    }

    /// Queues what the frame running now sounds like. Not every core asks whether it is heard (PCSX-ReARMed doesn't).
    fn hear(&mut self, samples: &[i16]) {
        if self.av_enable & lr::AV_ENABLE_AUDIO != 0 {
            self.audio.extend_from_slice(samples);
        }
    }
}

unsafe extern "C" fn audio_sample(left: i16, right: i16) {
    on_core_thread(|f| f.hear(&[left, right]));
}

unsafe extern "C" fn audio_sample_batch(data: *const i16, frames: usize) -> usize {
    on_core_thread(|f| {
        // SAFETY: the core hands `frames` interleaved stereo frames.
        f.hear(unsafe { std::slice::from_raw_parts(data, frames * 2) });
    });
    frames
}

unsafe extern "C" fn input_poll() {}

unsafe extern "C" fn set_rumble_state(port: c_uint, effect: c_uint, strength: u16) -> bool {
    on_core_thread(|f| {
        let Some(motors) = f.motors.get_mut(port as usize) else { return false };
        let [strength, _] = strength.to_be_bytes();
        match effect {
            lr::RUMBLE_STRONG => motors.strong = strength,
            lr::RUMBLE_WEAK => motors.weak = strength,
            _ => return false,
        }
        true
    })
    .unwrap_or(false)
}

unsafe extern "C" fn input_state(port: c_uint, device: c_uint, index: c_uint, id: c_uint) -> i16 {
    on_core_thread(|f| {
        let Some(pad) = f.pads.get(port as usize) else { return 0 };
        match device & 0xff {
            lr::DEVICE_JOYPAD if id == lr::DEVICE_ID_JOYPAD_MASK => pad.buttons as i16,
            lr::DEVICE_JOYPAD => i16::from(pad.buttons >> id & 1 == 1),
            lr::DEVICE_ANALOG if index == lr::DEVICE_INDEX_ANALOG_LEFT || index == lr::DEVICE_INDEX_ANALOG_RIGHT => {
                pad.axis(index, id)
            }
            _ => 0,
        }
    })
    // Pads are polled from retro_run, on the core's thread; anywhere else they read as idle.
    .unwrap_or(0)
}
