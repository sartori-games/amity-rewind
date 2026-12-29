//! Sound straight to the system's output device, so it never queues behind the game window.
//!
//! The core's clock and the sound card's drift apart; a resampler nudges its ratio by at most
//! `MAX_RATE_SKEW` to hold the queue near its target, which is inaudible. A console that runs late
//! is `stretch.rs`'s to cover, on the card's side of the queue.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use ringbuf::traits::{Consumer, Observer, Producer, Split};
use ringbuf::{HeapCons, HeapProd, HeapRb};

use crate::stretch::{Source, Stretcher};

/// The queue the resampler aims for unless the player asks for another: a frame's sound (16.7 ms), the 16 ms the stretcher keeps back to splice
/// with, and room for a frame to come late before it has to.
pub const DEFAULT_QUEUE_S: f64 = 0.06;
/// Room in the queue past its target before samples are dropped: a stall longer than this is lost, not delayed.
const QUEUE_SPARE_S: f64 = 0.19;
/// Largest pitch change the rate control makes (0.5 %, below what ears notice).
const MAX_RATE_SKEW: f64 = 0.005;
const CHANNELS: usize = 2;

pub struct AudioOut {
    producer: HeapProd<f32>,
    /// Frames the stretcher has taken from the queue and not played: part of the queue still.
    held: Arc<AtomicUsize>,
    /// The device went away, or the stream on it broke for good.
    lost: Arc<AtomicBool>,
    device_rate: f64,
    queue_s: f64,
    volume: f32,
    /// Position between the last two input frames, in input frames.
    phase: f64,
    last: [f32; CHANNELS],
    _stream: cpal::Stream,
}

/// The queue as the stretcher reads it.
struct Queue(HeapCons<f32>);

impl Source for Queue {
    fn ready(&self) -> usize {
        self.0.occupied_len() / CHANNELS
    }

    fn take(&mut self, into: &mut [f32]) {
        self.0.pop_slice(into);
    }
}

/// Plays a stereo block on however many channels the device has.
fn play(stretcher: &mut Stretcher, queue: &mut Queue, out: &mut [f32], device_channels: usize) {
    if device_channels == CHANNELS {
        stretcher.fill(queue, out);
        return;
    }
    let mut stereo = [0.0f32; CHANNELS];
    for frame in out.chunks_exact_mut(device_channels) {
        stretcher.fill(queue, &mut stereo);
        for (i, sample) in frame.iter_mut().enumerate() {
            *sample = stereo[i % CHANNELS];
        }
    }
}

/// Whether a stream that reported this plays nothing more: a late block, or a thread the system gave no priority, passes.
fn ends_stream(err: &cpal::Error) -> bool {
    use cpal::ErrorKind::{DeviceChanged, RealtimeDenied, Xrun};
    !matches!(err.kind(), Xrun | DeviceChanged | RealtimeDenied)
}

impl AudioOut {
    /// Opens the default output device; `None` when the machine has none it can drive in f32.
    /// Keeps `queue_s` of sound ahead of the card.
    pub fn open(queue_s: f64) -> Option<AudioOut> {
        let device = cpal::default_host().default_output_device()?;
        let config: cpal::StreamConfig = device.default_output_config().ok()?.into();
        let device_rate = f64::from(config.sample_rate);
        let device_channels = usize::from(config.channels);
        let capacity = (device_rate * (queue_s + QUEUE_SPARE_S)) as usize * CHANNELS;
        let (producer, consumer) = HeapRb::<f32>::new(capacity).split();
        let mut queue = Queue(consumer);
        let mut stretcher = Stretcher::new(device_rate, queue_s);
        let held = Arc::new(AtomicUsize::new(0));
        let still_held = Arc::clone(&held);
        let lost = Arc::new(AtomicBool::new(false));
        let now_lost = Arc::clone(&lost);
        let stream = device
            .build_output_stream(
                config,
                move |out: &mut [f32], _: &cpal::OutputCallbackInfo| {
                    play(&mut stretcher, &mut queue, out, device_channels);
                    // Only a level for the resampler to steer by: no other memory hangs on it.
                    still_held.store(stretcher.held(), Ordering::Relaxed);
                },
                move |err| {
                    eprintln!("rewind-host: audio: {err}");
                    if ends_stream(&err) {
                        now_lost.store(true, Ordering::Relaxed);
                    }
                },
                None,
            )
            .map_err(|e| eprintln!("rewind-host: no audio output: {e}"))
            .ok()?;
        stream.play().ok()?;
        Some(AudioOut { producer, held, lost, device_rate, queue_s, volume: 1.0, phase: 0.0, last: [0.0; CHANNELS], _stream: stream })
    }

    /// Nothing is heard on it any more: open another.
    pub fn lost(&self) -> bool {
        self.lost.load(Ordering::Relaxed)
    }

    /// `volume` is what a slider says, 0 to 1; loudness goes by its square.
    pub fn set_volume(&mut self, volume: f32) {
        self.volume = volume * volume;
    }

    /// Queues interleaved stereo samples produced at `source_rate`.
    pub fn push(&mut self, samples: &[i16], source_rate: f64) {
        let queued = self.producer.occupied_len() / CHANNELS + self.held.load(Ordering::Relaxed);
        let queued_s = queued as f64 / self.device_rate;
        let error = ((queued_s - self.queue_s) / self.queue_s).clamp(-1.0, 1.0);
        // A full queue plays a little faster (consumes more input per output frame), an empty one slower.
        let step = source_rate / self.device_rate * (1.0 + error * MAX_RATE_SKEW);
        for frame in samples.chunks_exact(CHANNELS) {
            let next = [f32::from(frame[0]) / 32768.0 * self.volume, f32::from(frame[1]) / 32768.0 * self.volume];
            while self.phase < 1.0 {
                let t = self.phase as f32;
                let out = [
                    self.last[0] + (next[0] - self.last[0]) * t,
                    self.last[1] + (next[1] - self.last[1]) * t,
                ];
                // A full queue means the device stalled; dropping keeps latency bounded.
                let _ = self.producer.push_slice(&out);
                self.phase += step;
            }
            self.phase -= 1.0;
            self.last = next;
        }
    }
}
