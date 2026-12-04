//! The sound waiting to be played: the network brings it in bursts, the sound card takes it steadily.
//!
//! Playing starts once `target` is there. When it runs dry the card gets silence, and playing waits for
//! `target` again. A short gap was the network: `target` grows a step (up to `MOST_MS`) and comes back down
//! a step after each `CALM` of steady playing. A long gap was a pause of the sound itself and changes
//! nothing. More than `target` + `SLACK_MS` waiting and the oldest goes, so the sound is never further
//! behind than that.

use std::collections::VecDeque;

use crate::samples_for_ms;

/// Waiting at the start: three packets.
pub const BASE_MS: u32 = 60;
/// What a short gap adds.
const STEP_MS: u32 = 20;
/// The most `target` grows to.
const MOST_MS: u32 = 200;
/// Above `target` by more than this and the oldest goes.
const SLACK_MS: u32 = 100;
/// A gap shorter than this was the network; longer, the sound paused.
const SHORT_GAP_MS: u32 = 500;
/// Where the oldest goes, what would have followed fades into what is kept over this long: a jump, not a click
/// (ΓΝΩΣΤΑ-BUG 20/11/2026, measured 28/11/2026: from a relay to direct, 116 ms went at once).
const FADE_MS: u32 = 5;
/// Steady playing this long and `target` comes down a step.
const CALM_MS: u32 = 30_000;

pub struct PlayBuffer {
    channels: usize,
    queue: VecDeque<i16>,
    base: usize,
    step: usize,
    most: usize,
    target: usize,
    playing: bool,
    /// Silence given since it ran dry (all channels), while not playing.
    dry: Option<usize>,
    /// Played since the last change of `target`.
    calm: usize,
    pub underruns: u64,
    /// Samples dropped because too much was waiting.
    pub dropped: u64,
}

impl PlayBuffer {
    pub fn new(channels: usize) -> Self {
        let base = samples_for_ms(BASE_MS, channels);
        Self {
            channels,
            queue: VecDeque::with_capacity(samples_for_ms(MOST_MS + SLACK_MS, channels) * 2),
            base,
            step: samples_for_ms(STEP_MS, channels),
            most: samples_for_ms(MOST_MS, channels),
            target: base,
            playing: false,
            dry: None,
            calm: 0,
            underruns: 0,
            dropped: 0,
        }
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    /// New sound (channels interleaved).
    pub fn push(&mut self, pcm: &[i16]) {
        if let Some(gap) = self.dry.take()
            && gap < samples_for_ms(SHORT_GAP_MS, self.channels)
        {
            self.target = (self.target + self.step).min(self.most);
            self.calm = 0;
        }
        self.queue.extend(pcm);
        let slack = samples_for_ms(SLACK_MS, self.channels);
        if self.queue.len() > self.target + slack {
            let extra = self.queue.len() - self.target;
            let extra = extra - extra % self.channels;
            let fade = samples_for_ms(FADE_MS, self.channels).min(extra).min(self.queue.len() - extra);
            let fade = fade - fade % self.channels;
            let before: Vec<i16> = self.queue.iter().take(fade).copied().collect();
            self.queue.drain(..extra);
            let frames = fade / self.channels;
            for f in 0..frames {
                let a = (f + 1) as f32 / (frames + 1) as f32;
                for c in 0..self.channels {
                    let i = f * self.channels + c;
                    let mixed = f32::from(before[i]) * (1.0 - a) + f32::from(self.queue[i]) * a;
                    self.queue[i] = mixed.round() as i16;
                }
            }
            self.dropped += extra as u64;
        }
    }

    /// Fill `out` (channels interleaved) for the sound card: what is there, silence for the rest.
    pub fn fill(&mut self, out: &mut [i16]) {
        if !self.playing {
            if self.queue.len() >= self.target {
                self.playing = true;
            } else {
                out.fill(0);
                if let Some(d) = self.dry.as_mut() {
                    *d += out.len();
                }
                return;
            }
        }
        let n = out.len().min(self.queue.len());
        for (o, s) in out[..n].iter_mut().zip(self.queue.drain(..n)) {
            *o = s;
        }
        out[n..].fill(0);
        if n < out.len() {
            self.playing = false;
            self.underruns += 1;
            self.dry = Some(out.len() - n);
        } else {
            self.calm += n;
            if self.calm >= samples_for_ms(CALM_MS, self.channels) && self.target > self.base {
                self.target = (self.target - self.step).max(self.base);
                self.calm = 0;
            }
        }
    }

    /// How far behind the sound is, in milliseconds (what waits here).
    pub fn waiting_ms(&self) -> u32 {
        (self.queue.len() / self.channels * 1000 / crate::RATE as usize) as u32
    }

    /// What it waits for before playing, in milliseconds.
    pub fn target_ms(&self) -> u32 {
        (self.target / self.channels * 1000 / crate::RATE as usize) as u32
    }

    /// Forget what waits (the sound was turned off).
    pub fn clear(&mut self) {
        self.queue.clear();
        self.playing = false;
        self.dry = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: usize = 96; // stereo samples in a millisecond

    #[test]
    fn it_waits_for_the_target_then_plays_in_order() {
        let mut b = PlayBuffer::new(2);
        let mut out = vec![1; 20 * MS];
        b.push(&vec![5; 40 * MS]);
        b.fill(&mut out);
        assert!(out.iter().all(|&s| s == 0), "40 ms is less than the 60 it waits for");
        b.push(&(0..40 * MS as i16).collect::<Vec<_>>());
        b.fill(&mut out);
        assert!(out.iter().all(|&s| s == 5));
        b.fill(&mut out);
        assert!(out.iter().all(|&s| s == 5));
        b.fill(&mut out);
        assert_eq!(out[..4], [0, 1, 2, 3]);
    }

    #[test]
    fn a_short_gap_raises_the_target_a_long_one_does_not() {
        let mut b = PlayBuffer::new(2);
        let mut out = vec![0; 20 * MS];
        b.push(&vec![1; 60 * MS]);
        for _ in 0..4 {
            b.fill(&mut out);
        }
        assert_eq!(b.underruns, 1);
        b.push(&vec![1; 20 * MS]);
        assert_eq!(b.target_ms(), 80, "a gap of 20 ms was the network");
        // Played out again, then a second of nothing: the sound paused.
        b.push(&vec![1; 60 * MS]);
        for _ in 0..(4 + 50) {
            b.fill(&mut out);
        }
        b.push(&vec![1; 20 * MS]);
        assert_eq!(b.target_ms(), 80, "a pause changes nothing");
    }

    #[test]
    fn too_much_waiting_drops_the_oldest() {
        let mut b = PlayBuffer::new(2);
        b.push(&vec![1; 100 * MS]);
        b.push(&vec![2; 100 * MS]);
        assert_eq!(b.waiting_ms(), 60);
        assert_eq!(b.dropped, 140 * MS as u64);
        let mut out = vec![0; 20 * MS];
        b.fill(&mut out);
        // The first 5 ms go from what would have followed (1) to the newest (2); then the newest as it is.
        assert!(out[..5 * MS].iter().all(|&s| s == 1 || s == 2));
        assert!(out[5 * MS..].iter().all(|&s| s == 2), "the newest is kept");
    }

    #[test]
    fn a_drop_jumps_without_a_click() {
        // A 440 Hz tone, mono: where 116 ms go at once, no step is bigger than the tone's own steepest one.
        let tone = |from: usize, n: usize| -> Vec<i16> {
            (from..from + n).map(|i| (9000.0 * (2.0 * std::f32::consts::PI * 440.0 * i as f32 / 48_000.0).sin()) as i16).collect()
        };
        let steepest = (9000.0 * 2.0 * std::f32::consts::PI * 440.0 / 48_000.0) as i32 + 2;
        let mut b = PlayBuffer::new(1);
        let mut played = Vec::new();
        let mut out = vec![0; 960];
        let mut at = 0;
        for _ in 0..10 {
            b.push(&tone(at, 960));
            at += 960;
            b.fill(&mut out);
            played.extend_from_slice(&out);
        }
        b.push(&tone(at, 48 * 116 + 960)); // a burst: 116 ms too many
        at += 48 * 116 + 960;
        assert!(b.dropped > 0);
        for _ in 0..5 {
            b.fill(&mut out);
            played.extend_from_slice(&out);
            b.push(&tone(at, 960));
            at += 960;
        }
        let start = played.iter().position(|&s| s != 0).unwrap();
        let worst = played[start..].windows(2).map(|w| (i32::from(w[1]) - i32::from(w[0])).abs()).max().unwrap();
        assert!(worst <= steepest * 3, "a step of {worst} (the tone's own: {steepest})");
    }

    #[test]
    fn calm_brings_the_target_back_down() {
        let mut b = PlayBuffer::new(1);
        let mut out = vec![0; 960];
        b.push(&vec![1; 2880]);
        for _ in 0..4 {
            b.fill(&mut out);
        }
        b.push(&vec![1; 960]);
        assert_eq!(b.target_ms(), 80);
        for _ in 0..1600 {
            b.push(&vec![1; 960]);
            b.fill(&mut out);
        }
        assert_eq!(b.target_ms(), 60);
    }
}
