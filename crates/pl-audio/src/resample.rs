//! To and from the sound card's own rate and channels (Windows and Android say theirs; it is not always
//! 48 kHz stereo). Linear: enough for speech and for a remote computer's sound.

/// Sound of `from` channels as `to` channels: mono goes to both sides, stereo to mono is their mean, more
/// channels keep the first two (the rest are silent).
pub fn channels(input: &[f32], from: usize, to: usize, out: &mut Vec<f32>) {
    if from == to {
        out.extend_from_slice(input);
        return;
    }
    for frame in input.chunks_exact(from) {
        match (from, to) {
            (1, _) => out.extend(std::iter::repeat_n(frame[0], to.min(2)).chain(std::iter::repeat_n(0.0, to.saturating_sub(2)))),
            (_, 1) => out.push((frame[0] + frame[1]) / 2.0),
            _ => {
                out.extend_from_slice(&frame[..2]);
                out.extend(std::iter::repeat_n(0.0, to - 2));
            }
        }
    }
}

pub struct Resampler {
    from: u32,
    to: u32,
    channels: usize,
    /// Where the next output falls, in input frames after `prev` (0 = at `prev`).
    pos: f64,
    prev: Vec<f32>,
}

impl Resampler {
    pub fn new(from: u32, to: u32, channels: usize) -> Self {
        Self { from, to, channels, pos: 0.0, prev: vec![0.0; channels] }
    }

    /// Input frames (channels interleaved) to output frames, added to `out`.
    pub fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        if self.from == self.to {
            out.extend_from_slice(input);
            return;
        }
        let ch = self.channels;
        let frames = input.len() / ch;
        if frames == 0 {
            return;
        }
        let step = f64::from(self.from) / f64::from(self.to);
        let at = |i: usize, c: usize| if i == 0 { self.prev[c] } else { input[(i - 1) * ch + c] };
        while (self.pos as usize) < frames {
            let i = self.pos as usize;
            let t = (self.pos - i as f64) as f32;
            for c in 0..ch {
                let (a, b) = (at(i, c), at(i + 1, c));
                out.push(a + (b - a) * t);
            }
            self.pos += step;
        }
        self.pos -= frames as f64;
        self.prev.copy_from_slice(&input[(frames - 1) * ch..frames * ch]);
    }
}

pub fn to_f32(s: i16) -> f32 {
    f32::from(s) / 32768.0
}

pub fn to_i16(s: f32) -> i16 {
    (s * 32768.0).round().clamp(-32768.0, 32767.0) as i16
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channels_are_mapped() {
        let mut out = Vec::new();
        channels(&[0.5, -0.5], 1, 2, &mut out);
        assert_eq!(out, [0.5, 0.5, -0.5, -0.5]);
        out.clear();
        channels(&[0.2, 0.4], 2, 1, &mut out);
        assert!((out[0] - 0.3).abs() < 1e-6);
        out.clear();
        channels(&[0.1, 0.2], 2, 4, &mut out);
        assert_eq!(out, [0.1, 0.2, 0.0, 0.0]);
        out.clear();
        channels(&[0.1, 0.2, 0.3, 0.4, 0.5, 0.6], 6, 2, &mut out);
        assert_eq!(out, [0.1, 0.2]);
    }

    #[test]
    fn rates_change_by_the_right_amount_in_any_pieces() {
        for (from, to) in [(44_100, 48_000), (48_000, 44_100), (48_000, 16_000), (16_000, 48_000)] {
            let mut r = Resampler::new(from, to, 2);
            let mut out = Vec::new();
            let second: Vec<f32> = (0..from as usize * 2).map(|i| (i / 2) as f32).collect();
            for piece in second.chunks(2 * 441) {
                r.process(piece, &mut out);
            }
            let frames = out.len() / 2;
            assert!((frames as i64 - i64::from(to)).abs() <= 2, "{from}->{to}: {frames}");
            // A ramp stays a ramp.
            let mid = out[frames];
            let expect = (frames / 2) as f32 * from as f32 / to as f32;
            assert!((mid - expect).abs() < 2.0, "{from}->{to}: {mid} vs {expect}");
        }
    }

    #[test]
    fn samples_convert_both_ways() {
        assert_eq!(to_i16(to_f32(1234)), 1234);
        assert_eq!(to_i16(2.0), 32767);
        assert_eq!(to_i16(-2.0), -32768);
    }
}
