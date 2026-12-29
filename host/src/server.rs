//! `rewind-host serve`: one game window, one console, until the window goes away.
//!
//! The host listens on loopback only, prints `{"port":N}` on stdout for the desktop app, and
//! accepts a single WebSocket whose URL carries the token the app generated. Everything runs on
//! this thread: the core is single-threaded and owns its callbacks' state (see `core.rs`). The
//! session itself is `host.rs`'s; this file carries its messages and keeps its time.

use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tungstenite::http::StatusCode;
use tungstenite::{Message, WebSocket};

use crate::audio::{AudioOut, DEFAULT_QUEUE_S};
use crate::consoles::Console;
use crate::host::{Host, Outbox};
use crate::wire;

/// How often a changed memory card is written back to the player's file.
const CARD_FLUSH_INTERVAL: Duration = Duration::from_secs(5);
/// Idle wait while nothing is playing, so a paused console costs no CPU.
const IDLE_WAIT: Duration = Duration::from_millis(5);
/// The last stretch before a frame's deadline is spun rather than slept: OS sleeps overshoot by ~1 ms.
const SPIN_MARGIN: Duration = Duration::from_micros(1500);
/// Falling further behind than this resets the clock instead of racing to catch up.
const MAX_LAG_FRAMES: u32 = 3;
/// A frame held for a peer's pad is tried again this soon, not a whole frame later: in lockstep
/// every pad that lands just after a tick would otherwise cost a frame, halving the frame rate.
const STALL_RETRY: Duration = Duration::from_millis(1);
/// The longest this process stays on after its last frame to be heard.
const LAST_WORDS_WAIT: Duration = Duration::from_secs(1);
/// How often a device to play the sound on is looked for while there is none: looking may take longer than a frame.
const AUDIO_RETRY: Duration = Duration::from_secs(2);
/// How often a picture still being drawn on the GPU is asked for.
const PICTURE_POLL: Duration = Duration::from_micros(300);

/// What the system answers when it has no memory left for a socket's bytes: they go out once it has.
#[cfg(windows)]
const NO_BUFFERS: i32 = 10055;
#[cfg(target_os = "macos")]
const NO_BUFFERS: i32 = 55;
#[cfg(not(any(windows, target_os = "macos")))]
const NO_BUFFERS: i32 = 105;

/// Whether a non-blocking socket failed only for now.
fn for_now(e: &tungstenite::Error) -> bool {
    matches!(e, tungstenite::Error::Io(e) if e.kind() == std::io::ErrorKind::WouldBlock || e.raw_os_error() == Some(NO_BUFFERS))
}

fn check_token(token: &str) -> impl FnOnce(&Request, Response) -> Result<Response, ErrorResponse> + '_ {
    move |request, response| {
        let expected = format!("token={token}");
        if request.uri().query() == Some(expected.as_str()) {
            Ok(response)
        } else {
            let mut refusal = ErrorResponse::new(None);
            *refusal.status_mut() = StatusCode::FORBIDDEN;
            Err(refusal)
        }
    }
}

/// The window's socket, and the sound card the helper plays to itself so sound never queues behind the window.
struct SocketOut {
    socket: WebSocket<TcpStream>,
    /// None while the computer has nothing to play on.
    audio: Option<AudioOut>,
    /// How the player wants it, for the next device: 0 to 1, and the seconds kept queued.
    volume: f32,
    queue_s: f64,
    /// The window asked for the sound too (`share-sound`).
    shares_sound: bool,
    /// When a device to play on was last looked for.
    sought_audio_at: Instant,
    /// Cleared when the socket fails: the window is gone.
    alive: bool,
    /// Some of what was sent is still here: the window reads slower than the console draws.
    behind: bool,
}

impl SocketOut {
    fn new(socket: WebSocket<TcpStream>, audio: Option<AudioOut>) -> Self {
        SocketOut { socket, audio, volume: 1.0, queue_s: DEFAULT_QUEUE_S, shares_sound: false, sought_audio_at: Instant::now(), alive: true, behind: false }
    }

    fn open_audio(&mut self) {
        // The old device closes first: some let only one stream in.
        self.audio = None;
        self.sought_audio_at = Instant::now();
        self.audio = AudioOut::open(self.queue_s);
        if let Some(audio) = &mut self.audio {
            audio.set_volume(self.volume);
        }
    }

    fn send(&mut self, message: Message) {
        let sent = self.socket.send(message);
        self.settle(sent);
    }

    /// Takes how a write went. What a non-blocking socket had no room for, tungstenite keeps for the next flush.
    fn settle(&mut self, written: tungstenite::Result<()>) {
        self.behind = written.is_err();
        match written {
            Err(e) if !for_now(&e) => self.lost(&e),
            _ => {}
        }
    }

    /// Closes the connection as WebSocket has it, once the window took what is still queued (`stopped` among it) and
    /// answered, or LAST_WORDS_WAIT passed. Leaving with the window's packets unread would reset the connection
    /// instead, and lose what is on its way.
    fn say_the_last(&mut self) {
        let stream = self.socket.get_ref();
        let blocking = stream.set_nonblocking(false).and(stream.set_write_timeout(Some(LAST_WORDS_WAIT))).and(stream.set_read_timeout(Some(LAST_WORDS_WAIT)));
        if !self.alive || blocking.is_err() || self.socket.close(None).is_err() {
            return;
        }
        let deadline = Instant::now() + LAST_WORDS_WAIT;
        while Instant::now() < deadline && self.socket.read().is_ok() {}
    }

    /// The socket failed: this process ends, saying why, since nobody is left to be told.
    fn lost(&mut self, e: &tungstenite::Error) {
        eprintln!("the window's socket failed: {e}");
        self.alive = false;
    }

    fn flush(&mut self) {
        let flushed = self.socket.flush();
        self.settle(flushed);
    }
}

impl Outbox for SocketOut {
    fn text(&mut self, text: String) {
        self.send(Message::text(text));
    }

    fn binary(&mut self, bytes: Vec<u8>) {
        self.send(Message::binary(bytes));
    }

    fn caught_up(&self) -> bool {
        !self.behind
    }

    fn share_sound(&mut self, on: bool) {
        self.shares_sound = on;
    }

    fn sound(&mut self, samples: &[i16], rate: f64) {
        if self.shares_sound {
            self.binary(wire::sound_message(rate, samples));
        }
        // Headphones pulled out: the sound goes to whatever the system plays on now.
        if self.audio.as_ref().is_none_or(AudioOut::lost) && self.sought_audio_at.elapsed() >= AUDIO_RETRY {
            self.open_audio();
        }
        if let Some(audio) = &mut self.audio {
            audio.push(samples, rate);
        }
    }

    fn set_sound(&mut self, volume: f32, queue_s: f64) {
        self.volume = volume;
        // The queue is the stream's from its start; another length takes another stream.
        if self.queue_s != queue_s {
            self.queue_s = queue_s;
            self.open_audio();
        } else if let Some(audio) = &mut self.audio {
            audio.set_volume(volume);
        }
    }
}

fn drain_socket(host: &mut Host<SocketOut>) {
    loop {
        match host.out.socket.read() {
            Ok(Message::Text(text)) => host.text(&text),
            Ok(Message::Binary(bytes)) => host.binary(&bytes),
            Ok(Message::Close(_)) => host.out.alive = false,
            Ok(_) => {}
            Err(e) if for_now(&e) => break,
            Err(e) => host.out.lost(&e),
        }
        if !host.open || !host.out.alive {
            break;
        }
    }
}

fn serve(mut host: Host<SocketOut>) {
    let mut deadline = Instant::now();
    let mut last_card_flush = Instant::now();
    host.hello();
    while host.open && host.out.alive && !WINDOW_GONE.load(Ordering::Relaxed) {
        drain_socket(&mut host);
        let Some(frame_time) = host.frame_time() else {
            host.out.flush();
            std::thread::sleep(IDLE_WAIT);
            deadline = Instant::now();
            continue;
        };
        let ran = host.tick();
        host.count_frame(ran);
        host.out.flush();
        let now = Instant::now();
        host.report_stats(now);
        if !ran {
            // The frame is still owed: its deadline stays, and the next try comes soon.
            std::thread::sleep(STALL_RETRY);
            continue;
        }
        if now - last_card_flush >= CARD_FLUSH_INTERVAL {
            host.flush_card(false);
            last_card_flush = now;
        }
        deadline += frame_time;
        if now > deadline + frame_time * MAX_LAG_FRAMES {
            deadline = now;
        }
        wait_for_frame(&mut host, deadline);
    }
    // A window that closes sends its last commands, the automatic save among them, and then ends stdin.
    if host.open && host.out.alive {
        drain_socket(&mut host);
    }
    host.flush_card(true);
    host.out.say_the_last();
}

/// Waits for the next frame's `deadline`, sending the picture still on the GPU as soon as it is back.
fn wait_for_frame(host: &mut Host<SocketOut>, deadline: Instant) {
    while Instant::now() + SPIN_MARGIN < deadline && host.deliver_picture() {
        std::thread::sleep(PICTURE_POLL);
    }
    host.out.flush();
    wait_until(deadline);
}

pub fn wait_until(deadline: Instant) {
    let now = Instant::now();
    if deadline > now + SPIN_MARGIN {
        std::thread::sleep(deadline - now - SPIN_MARGIN);
    }
    while Instant::now() < deadline {
        std::hint::spin_loop();
    }
}

/// Set when stdin ends: the desktop closes it to stop us (its window closed), and we save the card before exiting.
static WINDOW_GONE: AtomicBool = AtomicBool::new(false);
/// A window has connected: there may be a card to save.
static WINDOW_HERE: AtomicBool = AtomicBool::new(false);

/// Watches stdin until it ends. Its bytes mean nothing; only the end does. Before a window connects it ends this
/// process itself, which is waiting for one that won't come.
fn watch_stdin() {
    std::thread::spawn(|| {
        let _ = std::io::copy(&mut std::io::stdin().lock(), &mut std::io::sink());
        if !WINDOW_HERE.load(Ordering::Relaxed) {
            std::process::exit(0);
        }
        WINDOW_GONE.store(true, Ordering::Relaxed);
    });
}

pub fn run(console: &'static Console, token: &str) -> Result<(), String> {
    watch_stdin();
    let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| format!("binding loopback: {e}"))?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    println!("{}", serde_json::json!({ "port": port }));
    // The desktop app reads the port from our stdout before connecting the window.
    std::io::Write::flush(&mut std::io::stdout()).map_err(|e| e.to_string())?;

    let (stream, _) = listener.accept().map_err(|e| format!("accepting the window: {e}"))?;
    drop(listener);
    stream.set_nodelay(true).map_err(|e| e.to_string())?;
    let socket = tungstenite::accept_hdr(stream, check_token(token)).map_err(|e| format!("handshake: {e}"))?;
    socket.get_ref().set_nonblocking(true).map_err(|e| e.to_string())?;
    WINDOW_HERE.store(true, Ordering::Relaxed);

    let work_dir = std::env::temp_dir().join(format!("rewind-host-{}", std::process::id()));
    let out = SocketOut::new(socket, AudioOut::open(DEFAULT_QUEUE_S));
    serve(Host::new(out, console, work_dir.clone()));
    // Best effort: the directory holds only a link to the BIOS and an empty save folder.
    let _ = std::fs::remove_dir_all(work_dir);
    Ok(())
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_that_reads_slowly_holds_pictures_back_and_loses_nothing_sent() {
        const PICTURE_BYTES: usize = 4 << 20;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("ws://{}/", listener.local_addr().unwrap());
        let window = std::thread::spawn(move || tungstenite::connect(url).unwrap().0);
        let socket = tungstenite::accept(listener.accept().unwrap().0).unwrap();
        socket.get_ref().set_nonblocking(true).unwrap();
        let mut window = window.join().unwrap();
        let mut out = SocketOut::new(socket, None);

        let mut sent = 0;
        while out.caught_up() {
            out.binary(vec![sent; PICTURE_BYTES]);
            sent += 1;
            assert!(sent < 50, "pictures pile up for a window that reads none");
        }
        let reader = std::thread::spawn(move || (0..sent).all(|n| window.read().is_ok_and(|m| m.len() == PICTURE_BYTES && m.into_data()[0] == n)));
        let deadline = Instant::now() + Duration::from_secs(10);
        while !out.caught_up() && Instant::now() < deadline {
            std::thread::sleep(PICTURE_POLL);
            out.flush();
        }
        assert!(out.alive && out.caught_up());
        assert!(reader.join().unwrap());
    }
}
