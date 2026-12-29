//! The browser's `rewind-host`: the desktop's session (`host.rs`), compiled to wasm and driven by a
//! Worker (amity-games: `packages/rewind/src/host/worker.ts`). The Worker passes the window's messages
//! in, calls `rewind_tick` on its own clock, and posts what `rewind_next` hands out to the window: the
//! same JSON and tagged binary messages the WebSocket carries, plus `TAG_SOUND` (a browser's Worker
//! has no sound card, so the window plays it).
//!
//! The player's BIOS and disc reach the core as files the Worker mounts (read in slices, on
//! demand), and the memory card and save slots land under `REWIND_DATA_DIR`, which the Worker backs
//! with the browser's storage. Everything runs on the Worker's one thread, as on the desktop's.

use std::cell::RefCell;
use std::collections::VecDeque;

use crate::consoles;
use crate::host::{Host, Outbox};
use crate::wire;

/// What `rewind_next` hands out: the kind byte the Worker reads first.
const KIND_TEXT: u8 = 0;
const KIND_BINARY: u8 = 1;

/// Messages for the window, oldest first, each `[kind][body]`.
#[derive(Default)]
struct Queue {
    messages: VecDeque<Vec<u8>>,
    /// The message `rewind_next` last handed out, alive until the next call.
    current: Vec<u8>,
}

impl Queue {
    fn push(&mut self, kind: u8, body: &[u8]) {
        let mut message = Vec::with_capacity(1 + body.len());
        message.push(kind);
        message.extend_from_slice(body);
        self.messages.push_back(message);
    }
}

impl Outbox for Queue {
    fn text(&mut self, text: String) {
        self.push(KIND_TEXT, text.as_bytes());
    }

    fn binary(&mut self, bytes: Vec<u8>) {
        self.push(KIND_BINARY, &bytes);
    }

    fn sound(&mut self, samples: &[i16], rate: f64) {
        self.push(KIND_BINARY, &wire::sound_message(rate, samples));
    }

    /// The window plays the sound itself, at its own volume.
    fn set_sound(&mut self, _volume: f32, _queue_s: f64) {}
}

thread_local! {
    static HOST: RefCell<Option<Host<Queue>>> = const { RefCell::new(None) };
    /// Where the Worker writes a message before `rewind_text` or `rewind_binary` reads it.
    static INBOX: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

fn with_host<R>(f: impl FnOnce(&mut Host<Queue>) -> R) -> Option<R> {
    HOST.with(|cell| cell.borrow_mut().as_mut().map(f))
}

/// Starts the session for `console` (`ps1`, its id as UTF-8 in the inbox); false for a console this
/// build doesn't carry. The window then hears `hello`, as over the WebSocket.
#[unsafe(no_mangle)]
pub extern "C" fn rewind_open() -> bool {
    let id = INBOX.with(|inbox| String::from_utf8_lossy(&inbox.borrow()).into_owned());
    let Some(console) = consoles::console(&id) else { return false };
    // A browser's Worker has a file system of its own; under Node (tools/web-peer.mjs) peers share the
    // disk, and each sets TMPDIR apart.
    let mut host = Host::new(Queue::default(), console, std::env::temp_dir().join("rewind-host"));
    host.hello();
    HOST.with(|cell| *cell.borrow_mut() = Some(host));
    true
}

/// A buffer of `len` bytes for the Worker to write the next message into.
#[unsafe(no_mangle)]
pub extern "C" fn rewind_inbox(len: usize) -> *mut u8 {
    INBOX.with(|inbox| {
        let mut inbox = inbox.borrow_mut();
        inbox.clear();
        inbox.resize(len, 0);
        inbox.as_mut_ptr()
    })
}

/// The inbox holds a JSON command.
#[unsafe(no_mangle)]
pub extern "C" fn rewind_text() {
    let text = INBOX.with(|inbox| String::from_utf8_lossy(&inbox.borrow()).into_owned());
    with_host(|host| host.text(&text));
}

/// The inbox holds a tagged binary message.
#[unsafe(no_mangle)]
pub extern "C" fn rewind_binary() {
    let bytes = INBOX.with(|inbox| std::mem::take(&mut *inbox.borrow_mut()));
    with_host(|host| host.binary(&bytes));
}

/// How long a frame is now, in ms; 0 while nothing plays (booting, paused, between matches).
#[unsafe(no_mangle)]
pub extern "C" fn rewind_frame_ms() -> f64 {
    with_host(|host| host.frame_time()).flatten().map_or(0.0, |t| t.as_secs_f64() * 1000.0)
}

/// Runs the frame that is due: true if it ran, false if it waits for a peer (try again soon, the
/// deadline stays). Then the window's stats, if a second has passed.
#[unsafe(no_mangle)]
pub extern "C" fn rewind_tick() -> bool {
    with_host(|host| {
        let ran = host.tick();
        host.count_frame(ran);
        host.report_stats(std::time::Instant::now());
        ran
    })
    .unwrap_or(false)
}

/// Writes the memory card if it changed; the Worker then persists the data directory.
#[unsafe(no_mangle)]
pub extern "C" fn rewind_flush_card() {
    with_host(|host| host.flush_card(false));
}

/// False once `stop` has been handled: the Worker delivers what is queued, then ends.
#[unsafe(no_mangle)]
pub extern "C" fn rewind_is_open() -> bool {
    with_host(|host| host.open).unwrap_or(false)
}

/// The next message for the window, `[kind][body]`, with its length in `*len`; null when none.
/// The bytes stay valid until the next call.
#[unsafe(no_mangle)]
pub extern "C" fn rewind_next(len: *mut usize) -> *const u8 {
    with_host(|host| {
        let queue = &mut host.out;
        let Some(message) = queue.messages.pop_front() else { return std::ptr::null() };
        queue.current = message;
        // SAFETY: the Worker passes a pointer to a `size_t` in the module's memory.
        unsafe { *len = queue.current.len() };
        queue.current.as_ptr()
    })
    .unwrap_or(std::ptr::null())
}
