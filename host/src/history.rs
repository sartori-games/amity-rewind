//! The recent past of an offline console, for rewinding it: a state every few frames, kept as the LZ4 of its XOR
//! with the next one, newest last, in one ring of bytes. Consecutive states differ in a few pages, so a delta packs to
//! a few percent of the state and seconds of play fit in megabytes.
//!
//! `head` is the newest state, whole; each delta in the ring turns a state into the one before it. Stepping back pops
//! the newest delta and applies it to `head`. Every buffer is allocated once, when the history starts: recording and
//! stepping back run inside a frame and allocate nothing.

use std::collections::VecDeque;

use crate::consoles::RewindSpec;

/// Deltas the ring may hold however small they are; its index is allocated once at this capacity.
const ENTRIES_MAX: usize = 4096;

/// Where a delta sits in the ring.
#[derive(Clone, Copy)]
struct Span {
    start: usize,
    len: usize,
}

pub struct History {
    every_frames: u32,
    /// Frames until the next capture.
    countdown: u32,
    /// The newest state, whole; empty until the first capture.
    head: Vec<u8>,
    /// Where the core writes a capture, and where a delta is unpacked.
    scratch: Vec<u8>,
    /// A delta, packed, before it goes into the ring: LZ4's worst case for a state.
    packed: Vec<u8>,
    ring: Vec<u8>,
    /// The deltas in the ring, oldest first.
    entries: VecDeque<Span>,
    /// Where the next delta goes: just past the newest.
    write: usize,
}

impl History {
    /// A history for states of `state_bytes`, as the console's `spec` sizes it.
    pub fn new(spec: &RewindSpec, state_bytes: usize) -> History {
        History {
            every_frames: spec.every_frames,
            countdown: spec.every_frames,
            head: Vec::with_capacity(state_bytes),
            scratch: Vec::with_capacity(state_bytes),
            packed: vec![0; lz4_flex::block::get_maximum_output_size(state_bytes)],
            ring: vec![0; spec.bytes_max],
            entries: VecDeque::with_capacity(ENTRIES_MAX),
            write: 0,
        }
    }

    /// Counts a frame played forward; true when this one is to be captured into `capture_buffer` and `commit`ted.
    pub fn frame_played(&mut self) -> bool {
        self.countdown -= 1;
        if self.countdown > 0 {
            return false;
        }
        self.countdown = self.every_frames;
        true
    }

    /// Where the caller saves the state to capture (the core resizes it to its state size).
    pub fn capture_buffer(&mut self) -> &mut Vec<u8> {
        &mut self.scratch
    }

    /// Keeps the state just written into `capture_buffer` as the newest.
    pub fn commit(&mut self) {
        if self.head.len() != self.scratch.len() {
            // The first capture, or a core whose state changed size: nothing before it can be reached any more.
            self.clear();
            std::mem::swap(&mut self.head, &mut self.scratch);
            return;
        }
        for (old, new) in self.head.iter_mut().zip(&self.scratch) {
            *old ^= *new;
        }
        // `head` holds the delta now; the new state becomes the head once the delta is packed.
        let packed = lz4_flex::block::compress_into(&self.head, &mut self.packed);
        std::mem::swap(&mut self.head, &mut self.scratch);
        // `packed` is sized for LZ4's worst case, so compressing never fails. A delta the ring can't hold is the only
        // way from the new head to the state before it: without it, the past behind the head is out of reach.
        match packed {
            Ok(len) if len <= self.ring.len() => self.push(len),
            _ => self.clear(),
        }
    }

    /// Goes back one capture: the state before the newest, for the caller to load. None when the past is used up.
    pub fn step_back(&mut self) -> Option<&[u8]> {
        let span = self.entries.pop_back()?;
        self.write = span.start;
        self.scratch.resize(self.head.len(), 0);
        let unpacked = lz4_flex::block::decompress_into(&self.ring[span.start..span.start + span.len], &mut self.scratch);
        if !unpacked.is_ok_and(|n| n == self.head.len()) {
            // Only this process ever wrote the ring: a bad delta is a bug, and what lies before it is lost with it.
            self.clear();
            return None;
        }
        for (state, delta) in self.head.iter_mut().zip(&self.scratch) {
            *state ^= *delta;
        }
        self.countdown = self.every_frames;
        Some(&self.head)
    }

    /// Captures the ring can still step back through.
    pub fn depth(&self) -> usize {
        self.entries.len()
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.write = 0;
    }

    /// Copies the first `len` bytes of `packed` (no more than the ring holds) in after the newest delta, dropping the
    /// oldest ones in its way.
    fn push(&mut self, len: usize) {
        if self.entries.len() == ENTRIES_MAX {
            self.entries.pop_front();
        }
        if self.write + len > self.ring.len() {
            // The tail past `write` holds the oldest deltas: they go before the ones at the start are overwritten.
            let tail = self.write;
            while self.entries.front().is_some_and(|e| e.start >= tail) {
                self.entries.pop_front();
            }
            self.write = 0;
        }
        let end = self.write + len;
        while self.entries.front().is_some_and(|e| e.start < end && self.write < e.start + e.len) {
            self.entries.pop_front();
        }
        self.ring[self.write..end].copy_from_slice(&self.packed[..len]);
        self.entries.push_back(Span { start: self.write, len });
        self.write = end;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STATE_BYTES: usize = 64 * 1024;

    /// A machine whose state changes a little each frame, like a console's.
    fn state_at(frame: u32) -> Vec<u8> {
        let mut state = vec![0u8; STATE_BYTES];
        for (i, b) in state.iter_mut().enumerate().step_by(97) {
            *b = (i as u32 ^ frame.wrapping_mul(2_654_435_761)) as u8;
        }
        state[..4].copy_from_slice(&frame.to_le_bytes());
        state
    }

    fn record(history: &mut History, frames: std::ops::Range<u32>) {
        for frame in frames {
            if history.frame_played() {
                *history.capture_buffer() = state_at(frame);
                history.commit();
            }
        }
    }

    #[test]
    fn steps_back_to_exactly_each_captured_state() {
        let mut history = History::new(&RewindSpec { every_frames: 2, bytes_max: 4 << 20 }, STATE_BYTES);
        record(&mut history, 0..40);
        // Captures land on frames 1, 3, ..., 39; the head is 39's.
        for frame in (1..38).rev().step_by(2) {
            assert_eq!(history.step_back(), Some(state_at(frame).as_slice()), "frame {frame}");
        }
        assert_eq!(history.step_back(), None);
    }

    #[test]
    fn a_full_ring_forgets_the_oldest_and_keeps_the_chain() {
        let mut history = History::new(&RewindSpec { every_frames: 1, bytes_max: 64 * 1024 }, STATE_BYTES);
        record(&mut history, 0..2000);
        let depth = history.depth();
        assert!(depth > 2 && depth < 1999, "depth {depth}");
        for back in 1..=depth as u32 {
            assert_eq!(history.step_back(), Some(state_at(1999 - back).as_slice()));
        }
        assert_eq!(history.step_back(), None);
    }

    #[test]
    fn recording_after_a_rewind_continues_from_where_it_went_back_to() {
        let mut history = History::new(&RewindSpec { every_frames: 1, bytes_max: 4 << 20 }, STATE_BYTES);
        record(&mut history, 0..10);
        history.step_back();
        history.step_back();
        // Back at frame 7: play goes on from there, to other states.
        record(&mut history, 100..103);
        assert_eq!(history.step_back(), Some(state_at(101).as_slice()));
        assert_eq!(history.step_back(), Some(state_at(100).as_slice()));
        assert_eq!(history.step_back(), Some(state_at(7).as_slice()));
    }

    #[test]
    fn a_delta_too_big_for_the_ring_forgets_the_past_behind_it() {
        let mut history = History::new(&RewindSpec { every_frames: 1, bytes_max: STATE_BYTES / 2 }, STATE_BYTES);
        record(&mut history, 0..5);
        assert!(history.depth() > 0);
        // Noise shares nothing with the state before it: its delta packs to about the whole state.
        let mut noise = 0x9e37_79b9_u32;
        *history.capture_buffer() = (0..STATE_BYTES)
            .map(|_| {
                noise ^= noise << 13;
                noise ^= noise >> 17;
                noise ^= noise << 5;
                noise as u8
            })
            .collect();
        history.commit();
        assert_eq!(history.step_back(), None);
    }

    #[test]
    fn a_state_of_another_size_starts_over() {
        let mut history = History::new(&RewindSpec { every_frames: 1, bytes_max: 4 << 20 }, STATE_BYTES);
        record(&mut history, 0..5);
        *history.capture_buffer() = vec![1; 10];
        history.commit();
        assert_eq!(history.step_back(), None);
    }
}
