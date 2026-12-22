//! Keeps the sound whole when the console runs late: time-stretching without a change of pitch (WSOLA), and
//! concealment of a gap by repeating the last moment, faded out.
//!
//! While the queue is healthy, samples pass through untouched. When it runs low they play slower than they come, so
//! a console at 50 fps sounds slow rather than broken; when a stall's backlog lands they play a little faster until
//! the delay is gone. With nothing left to play, the newest sound goes on repeating while it fades.
//!
//! Runs in the sound card's callback: every buffer is allocated once, in `new`.

const CHANNELS: usize = 2;

/// Sound written per splice: long enough to hold a few periods of a voice, so splices don't warble.
const SEQUENCE_S: f64 = 0.024;
/// The crossfade at each splice.
const OVERLAP_S: f64 = 0.008;
/// How far around its ideal place a splice looks for a matching waveform: half the period of a 60 Hz bass.
const SEEK_S: f64 = 0.008;
/// Past kept to splice back into: a whole sequence plus the search either side of it.
const HISTORY_S: f64 = SEQUENCE_S + 2.0 * SEEK_S;
/// The slowest and fastest play. Slower than half speed is a stall, and the fade takes over.
const TEMPO_MIN: f64 = 0.5;
const TEMPO_MAX: f64 = 1.25;
/// How long invented sound (nothing left to play) takes to fade to silence.
const FADE_OUT_S: f64 = 0.1;
/// How long real sound takes to come back to full volume.
const FADE_IN_S: f64 = 0.01;
/// The queue may swing this far under and over its target before the tempo moves: a frame's sound arrives at once,
/// and the resampler holds the target at the moment before it does. Slowing starts early enough to leave the
/// splices something to choose from.
const SLACK_UNDER: f64 = 0.25;
const SLACK_OVER: f64 = 0.5;

/// Where the stretcher takes its input: interleaved stereo.
pub trait Source {
    /// Frames ready to take.
    fn ready(&self) -> usize;
    /// Fills `into` (whole frames, at most `ready`).
    fn take(&mut self, into: &mut [f32]);
}

pub struct Stretcher {
    rate: f64,
    target_s: f64,
    sequence: usize,
    overlap: usize,
    seek: usize,
    history: usize,
    /// Input always left unplayed, for the next splice to cross over from.
    reserve: usize,
    /// Interleaved input: `history` frames already played, then what comes next.
    input: Vec<f32>,
    /// Frames in `input`.
    filled: usize,
    /// Output of the last splice, and how many of its frames are played.
    ready: Vec<f32>,
    ready_at: usize,
    ready_len: usize,
    /// What the last splice missed its ideal place by, in input frames: the next one makes up for it.
    owed: f64,
    gain: f32,
    /// Off until the first sound arrives, so the console's start isn't stretched.
    playing: bool,
}

impl Stretcher {
    /// `target_s`: the queue the producer holds; the tempo leaves 1 when the queue is far from it.
    pub fn new(rate: f64, target_s: f64) -> Stretcher {
        let frames = |seconds: f64| (seconds * rate) as usize;
        let (sequence, overlap, seek, history) = (frames(SEQUENCE_S), frames(OVERLAP_S), frames(SEEK_S), frames(HISTORY_S));
        Stretcher {
            rate,
            target_s,
            sequence,
            overlap,
            seek,
            history,
            reserve: overlap + seek,
            // The furthest a splice reads: the fastest skip, the search and a sequence past the present.
            input: vec![0.0; (history + 3 * sequence + 2 * seek) * CHANNELS],
            filled: history,
            ready: vec![0.0; sequence * CHANNELS],
            ready_at: 0,
            ready_len: 0,
            owed: 0.0,
            gain: 0.0,
            playing: false,
        }
    }

    /// Frames taken from the source and not played yet.
    pub fn held(&self) -> usize {
        self.filled - self.history
    }

    /// Fills `out` (interleaved stereo) with as much sound as time asks for, whatever `source` holds.
    pub fn fill(&mut self, source: &mut impl Source, out: &mut [f32]) {
        for frame in out.chunks_exact_mut(CHANNELS) {
            if self.ready_at == self.ready_len {
                self.produce(source);
            }
            frame.copy_from_slice(&self.ready[self.ready_at * CHANNELS..(self.ready_at + 1) * CHANNELS]);
            self.ready_at += 1;
        }
    }

    /// The speed that brings a queue of `queued_s` back towards its target.
    fn tempo(&self, queued_s: f64) -> f64 {
        let level = queued_s / self.target_s;
        if level < 1.0 - SLACK_UNDER {
            (level / (1.0 - SLACK_UNDER)).max(TEMPO_MIN)
        } else if level > 1.0 + SLACK_OVER {
            (level / (1.0 + SLACK_OVER)).min(TEMPO_MAX)
        } else {
            1.0
        }
    }

    /// Makes the next stretch of output.
    fn produce(&mut self, source: &mut impl Source) {
        self.ready_at = 0;
        let ahead = self.held();
        let queued = ahead + source.ready();
        if !self.playing {
            // Half the target in hand before the first note, or it would start on a stretch.
            if (queued as f64) < self.target_s * self.rate / 2.0 {
                self.ready_len = self.overlap;
                self.ready.fill(0.0);
                return;
            }
            self.playing = true;
        }
        let tempo = self.tempo(queued as f64 / self.rate);
        let room = self.input.len() / CHANNELS - self.filled;
        let take = source.ready().min(room);
        source.take(&mut self.input[self.filled * CHANNELS..(self.filled + take) * CHANNELS]);
        self.filled += take;
        let ahead = self.held();

        if tempo == 1.0 && ahead > self.reserve {
            let len = (ahead - self.reserve).min(self.overlap);
            self.owed = 0.0;
            let from = self.history * CHANNELS;
            self.ready[..len * CHANNELS].copy_from_slice(&self.input[from..from + len * CHANNELS]);
            self.finish(len, len, false);
        } else {
            self.splice(tempo);
        }
    }

    /// Goes on from another place in the input: later to play faster, earlier to play slower.
    fn splice(&mut self, tempo: f64) {
        let ideal = self.history as f64 + (tempo - 1.0) * self.sequence as f64 + self.owed;
        // What is there limits the place: with nothing new, the newest sequence again. The present never goes back,
        // and an overlap stays unplayed past the end of the sequence.
        let first = self.history - self.sequence;
        let last = self.filled - self.overlap - self.sequence;
        let centre = (ideal.max(0.0) as usize).clamp(first, last);
        // Short of input the splice falls behind its ideal place for good: there is nothing to make up later.
        let short = ideal > last as f64;
        let start = self.best_match(centre.saturating_sub(self.seek).max(first), (centre + self.seek).min(last));
        self.owed = if short { 0.0 } else { (ideal - start as f64).clamp(-(self.seek as f64), self.seek as f64) };
        for i in 0..self.sequence {
            let mix = ((i as f32 + 0.5) / self.overlap as f32).min(1.0);
            for channel in 0..CHANNELS {
                let new = self.input[(start + i) * CHANNELS + channel];
                let old = self.input[(self.history + i) * CHANNELS + channel];
                self.ready[i * CHANNELS + channel] = old + (new - old) * mix;
            }
        }
        let advance = start + self.sequence - self.history;
        let invented = (advance as f64) < TEMPO_MIN * self.sequence as f64;
        self.finish(self.sequence, advance, invented);
    }

    /// The start in `[from, to]` whose waveform best continues the present one.
    fn best_match(&self, from: usize, to: usize) -> usize {
        let len = self.overlap;
        let present = &self.input[self.history * CHANNELS..(self.history + len) * CHANNELS];
        let mut best = (f32::MIN, (from + to) / 2);
        for start in from..=to {
            let candidate = &self.input[start * CHANNELS..(start + len) * CHANNELS];
            let (mut dot, mut energy) = (0.0f32, 1e-9f32);
            for (a, b) in present.iter().zip(candidate) {
                dot += a * b;
                energy += b * b;
            }
            let score = dot / energy.sqrt();
            if score > best.0 {
                best = (score, start);
            }
        }
        best.1
    }

    /// Fades `len` frames of `ready` and moves the present `advance` input frames on.
    fn finish(&mut self, len: usize, advance: usize, invented: bool) {
        let step = if invented { -1.0 / (FADE_OUT_S * self.rate) } else { 1.0 / (FADE_IN_S * self.rate) } as f32;
        for frame in self.ready[..len * CHANNELS].chunks_exact_mut(CHANNELS) {
            self.gain = (self.gain + step).clamp(0.0, 1.0);
            for sample in frame {
                *sample *= self.gain;
            }
        }
        self.ready_len = len;
        self.input.copy_within(advance * CHANNELS..self.filled * CHANNELS, 0);
        self.filled -= advance;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: f64 = 48_000.0;
    const TARGET_S: f64 = 0.06;
    const FRAME_S: f64 = 1.0 / 60.0;
    /// What a CoreAudio callback asks for.
    const BLOCK: usize = 512;
    const TONE_HZ: f64 = 330.0;

    /// The console's sound: a tone, delivered a video frame at a time.
    #[derive(Default)]
    struct Tone {
        made: usize,
        played: usize,
    }

    impl Source for Tone {
        fn ready(&self) -> usize {
            self.made - self.played
        }

        fn take(&mut self, into: &mut [f32]) {
            for frame in into.chunks_exact_mut(CHANNELS) {
                let t = self.played as f64 / RATE;
                frame.fill((t * TONE_HZ * std::f64::consts::TAU).sin() as f32 * 0.5);
                self.played += 1;
            }
        }
    }

    /// Plays `seconds` with each video frame's sound arriving `arrival(n)` seconds in; returns the left channel.
    fn play(seconds: f64, arrival: impl Fn(usize) -> f64) -> Vec<f32> {
        let mut tone = Tone { made: (TARGET_S * RATE) as usize, played: 0 };
        let mut stretcher = Stretcher::new(RATE, TARGET_S);
        let mut left = Vec::new();
        let mut arrived = 0;
        let mut block = [0.0f32; BLOCK * CHANNELS];
        while (left.len() as f64) < seconds * RATE {
            while arrival(arrived) <= left.len() as f64 / RATE {
                tone.made += (FRAME_S * RATE) as usize;
                arrived += 1;
            }
            stretcher.fill(&mut tone, &mut block);
            left.extend(block.iter().step_by(CHANNELS));
        }
        left
    }

    fn tone_hz(samples: &[f32]) -> f64 {
        let rises = samples.windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0).count();
        rises as f64 * RATE / samples.len() as f64
    }

    fn loudest(samples: &[f32]) -> f32 {
        samples.iter().fold(0.0, |most, s| most.max(s.abs()))
    }

    /// The largest step between two samples: a click is one far above the tone's own slope.
    fn steepest(samples: &[f32]) -> f32 {
        samples.windows(2).fold(0.0, |most, w| most.max((w[1] - w[0]).abs()))
    }

    fn tone_slope() -> f32 {
        (0.5 * TONE_HZ * std::f64::consts::TAU / RATE) as f32
    }

    #[test]
    fn a_console_on_time_is_passed_through_untouched() {
        let left = play(2.0, |n| n as f64 * FRAME_S);
        let start = (FADE_IN_S * RATE) as usize + 1;
        for (i, sample) in left.iter().enumerate().skip(start) {
            let t = i as f64 / RATE;
            assert_eq!(*sample, (t * TONE_HZ * std::f64::consts::TAU).sin() as f32 * 0.5, "sample {i}");
        }
    }

    #[test]
    fn a_slow_console_plays_slower_at_the_same_pitch_without_gaps_or_clicks() {
        // 45 fps for three seconds.
        let left = play(3.0, |n| n as f64 / 45.0);
        let settled = &left[RATE as usize / 2..];
        assert!((tone_hz(settled) - TONE_HZ).abs() < 5.0, "{} Hz", tone_hz(settled));
        assert!(steepest(settled) < tone_slope() * 1.5, "a step of {}", steepest(settled));
        let quietest = settled.chunks(480).map(loudest).fold(1.0f32, f32::min);
        assert!(quietest > 0.4, "fell to {quietest}");
    }

    #[test]
    fn a_stall_fades_out_and_comes_back_without_a_click() {
        // Half a second with no frame at all.
        let left = play(2.0, |n| n as f64 * FRAME_S + if n > 60 { 0.5 } else { 0.0 });
        assert!(steepest(&left[480..]) < tone_slope() * 1.5, "a step of {}", steepest(&left[480..]));
        assert_eq!(loudest(&left[(1.35 * RATE) as usize..(1.45 * RATE) as usize]), 0.0, "still sounding at the end of the stall");
        assert!(loudest(&left[(1.8 * RATE) as usize..]) > 0.45, "never came back");
    }

    #[test]
    fn a_short_stall_is_covered() {
        // One frame 80 ms late, the ones after it in a burst: GTA's worst frames.
        let left = play(2.0, |n| (n as f64 * FRAME_S).max(if n >= 60 { 60.0 * FRAME_S + 0.08 } else { 0.0 }));
        let quietest = left[4800..].chunks(480).map(loudest).fold(1.0f32, f32::min);
        assert!(quietest > 0.25, "fell to {quietest}");
        assert!(steepest(&left[4800..]) < tone_slope() * 1.5);
    }
}
