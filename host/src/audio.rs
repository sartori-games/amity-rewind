//! Sound straight to the system's output device, so it never queues behind the game window.
//!
//! The core's clock and the sound card's drift apart; a resampler nudges its ratio by at most
//! `MAX_RATE_SKEW` to hold the queue near `TARGET_QUEUE_S`, which is inaudible and never underruns.

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use ringbuf::traits::{Consumer, Observer, Producer, Split};
use ringbuf::{HeapCons, HeapProd, HeapRb};

/// Queue the resampler aims for: enough to ride out one late frame (16.7 ms) twice over.
const TARGET_QUEUE_S: f64 = 0.04;
/// Room in the queue before samples are dropped: a stall longer than this is lost, not delayed.
const QUEUE_CAPACITY_S: f64 = 0.25;
/// Largest pitch change the rate control makes (0.5 %, below what ears notice).
const MAX_RATE_SKEW: f64 = 0.005;
const CHANNELS: usize = 2;

pub struct AudioOut {
    producer: HeapProd<f32>,
    device_rate: f64,
    /// Position between the last two input frames, in input frames.
    phase: f64,
    last: [f32; CHANNELS],
    _stream: cpal::Stream,
}

fn fill(consumer: &mut HeapCons<f32>, out: &mut [f32], device_channels: usize) {
    for frame in out.chunks_exact_mut(device_channels) {
        let mut stereo = [0.0f32; CHANNELS];
        if consumer.occupied_len() >= CHANNELS {
            consumer.pop_slice(&mut stereo);
        }
        for (i, sample) in frame.iter_mut().enumerate() {
            *sample = stereo[i % CHANNELS];
        }
    }
}

impl AudioOut {
    /// Opens the default output device; `None` when the machine has none it can drive in f32.
    pub fn open() -> Option<AudioOut> {
        let device = cpal::default_host().default_output_device()?;
        let config: cpal::StreamConfig = device.default_output_config().ok()?.into();
        let device_rate = f64::from(config.sample_rate);
        let device_channels = usize::from(config.channels);
        let capacity = (device_rate * QUEUE_CAPACITY_S) as usize * CHANNELS;
        let (producer, mut consumer) = HeapRb::<f32>::new(capacity).split();
        let stream = device
            .build_output_stream(
                config,
                move |out: &mut [f32], _: &cpal::OutputCallbackInfo| fill(&mut consumer, out, device_channels),
                |err| eprintln!("rewind-host: audio: {err}"),
                None,
            )
            .map_err(|e| eprintln!("rewind-host: no audio output: {e}"))
            .ok()?;
        stream.play().ok()?;
        Some(AudioOut { producer, device_rate, phase: 0.0, last: [0.0; CHANNELS], _stream: stream })
    }

    /// Queues interleaved stereo samples produced at `source_rate`.
    pub fn push(&mut self, samples: &[i16], source_rate: f64) {
        let queued_s = self.producer.occupied_len() as f64 / CHANNELS as f64 / self.device_rate;
        let error = ((queued_s - TARGET_QUEUE_S) / TARGET_QUEUE_S).clamp(-1.0, 1.0);
        // A full queue plays a little faster (consumes more input per output frame), an empty one slower.
        let step = source_rate / self.device_rate * (1.0 + error * MAX_RATE_SKEW);
        for frame in samples.chunks_exact(CHANNELS) {
            let next = [f32::from(frame[0]) / 32768.0, f32::from(frame[1]) / 32768.0];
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
