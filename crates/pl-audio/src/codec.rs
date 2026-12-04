//! Opus, through libopus (built into the program).

use anyhow::{Result, anyhow};
use opus2::{Application, Bitrate, Channels};

use crate::{FRAME, MIC_BITRATE, MIC_CHANNELS, RATE, SOUND_BITRATE, SOUND_CHANNELS};

/// The longest packet libopus may make (RFC 6716).
const MAX_PACKET: usize = 1275;
/// The longest Opus frame: 120 ms.
const MAX_FRAME: usize = (RATE / 1000 * 120) as usize;

fn channels(n: usize) -> Result<Channels> {
    match n {
        1 => Ok(Channels::Mono),
        2 => Ok(Channels::Stereo),
        _ => Err(anyhow!("{n} channels: only mono and stereo")),
    }
}

pub struct Encoder {
    inner: opus2::Encoder,
    channels: usize,
    out: Vec<u8>,
}

impl Encoder {
    /// The computer's sound: stereo, for music and films too.
    pub fn sound() -> Result<Self> {
        Self::new(SOUND_CHANNELS, Application::Audio, SOUND_BITRATE)
    }

    /// The microphone: mono, for speech.
    pub fn mic() -> Result<Self> {
        Self::new(MIC_CHANNELS, Application::Voip, MIC_BITRATE)
    }

    fn new(n: usize, application: Application, bitrate: i32) -> Result<Self> {
        let mut inner = opus2::Encoder::new(RATE, channels(n)?, application).map_err(|e| anyhow!("Opus encoder: {e}"))?;
        inner.set_bitrate(Bitrate::Bits(bitrate)).map_err(|e| anyhow!("Opus bitrate: {e}"))?;
        Ok(Self { inner, channels: n, out: vec![0; MAX_PACKET] })
    }

    /// Samples (all channels) one packet takes.
    pub fn frame_samples(&self) -> usize {
        FRAME * self.channels
    }

    /// The encoder's delay in samples of one channel: a player skips that many at the start (an MP4's
    /// "pre-skip", M14). 312 when libopus does not say.
    pub fn lookahead(&mut self) -> u16 {
        self.inner.get_lookahead().ok().and_then(|n| u16::try_from(n).ok()).unwrap_or(312)
    }

    /// One frame (20 ms, channels interleaved) to one packet.
    pub fn encode(&mut self, pcm: &[i16]) -> Result<&[u8]> {
        if pcm.len() != self.frame_samples() {
            return Err(anyhow!("{} samples, a frame is {}", pcm.len(), self.frame_samples()));
        }
        let n = self.inner.encode(pcm, &mut self.out).map_err(|e| anyhow!("Opus encode: {e}"))?;
        Ok(&self.out[..n])
    }
}

pub struct Decoder {
    inner: opus2::Decoder,
    channels: usize,
    pcm: Vec<i16>,
}

impl Decoder {
    pub fn new(n: usize) -> Result<Self> {
        let inner = opus2::Decoder::new(RATE, channels(n)?).map_err(|e| anyhow!("Opus decoder: {e}"))?;
        Ok(Self { inner, channels: n, pcm: vec![0; MAX_FRAME * n] })
    }

    /// One packet to its samples (channels interleaved).
    pub fn decode(&mut self, packet: &[u8]) -> Result<&[i16]> {
        if packet.is_empty() {
            return Err(anyhow!("an empty packet"));
        }
        let n = self.inner.decode(packet, &mut self.pcm, false).map_err(|e| anyhow!("Opus decode: {e}"))?;
        Ok(&self.pcm[..n * self.channels])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tone through the encoder and decoder comes out as the same tone (after the codec's own delay).
    #[test]
    fn a_tone_comes_through() {
        let mut enc = Encoder::sound().unwrap();
        let mut dec = Decoder::new(2).unwrap();
        let tone = |i: usize| ((i as f64 * 440.0 * 2.0 * std::f64::consts::PI / f64::from(RATE)).sin() * 8000.0) as i16;
        let mut got = Vec::new();
        for f in 0..25 {
            let pcm: Vec<i16> = (0..FRAME).flat_map(|i| [tone(f * FRAME + i); 2]).collect();
            let packet = enc.encode(&pcm).unwrap().to_vec();
            assert!(packet.len() < 600, "{} bytes for 20 ms at 96 kbit/s", packet.len());
            got.extend_from_slice(dec.decode(&packet).unwrap());
        }
        assert_eq!(got.len(), 25 * FRAME * 2);
        // The loudness of the last half second is that of the tone (8000 / sqrt 2 ≈ 5657).
        let tail = &got[got.len() / 2..];
        let rms = (tail.iter().map(|&s| f64::from(s).powi(2)).sum::<f64>() / tail.len() as f64).sqrt();
        assert!((rms - 5657.0).abs() < 600.0, "rms {rms}");
    }

    #[test]
    fn the_microphone_is_mono() {
        let mut enc = Encoder::mic().unwrap();
        assert_eq!(enc.frame_samples(), FRAME);
        assert!(enc.encode(&vec![0; FRAME * 2]).is_err());
        let packet = enc.encode(&vec![0; FRAME]).unwrap().to_vec();
        let mut dec = Decoder::new(1).unwrap();
        assert_eq!(dec.decode(&packet).unwrap().len(), FRAME);
    }
}
