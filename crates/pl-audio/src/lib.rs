//! Sound for Portlight (20/11/2026, his words: «Ήχο και μικρόφωνο θέλω για Windows και Linux, για όλα. Και
//! Android»): the remote computer's sound to the app, and the app's microphone to the remote computer.
//!
//! Both go over a connection of their own (`pl_proto::AGENT_AUDIO_PORT`, see `wire`), not inside RDP: there
//! the sound would wait behind the pictures. Everything is 48 kHz, 16 bits, in Opus packets of 20 ms: the
//! computer's sound in stereo, the microphone in mono.
//!
//! - `codec`: Opus (libopus, built in).
//! - `buffer`: the sound waiting to be played, between the network (in bursts) and the sound card (steady).
//! - `pulse` (Linux): the user's sound server, PulseAudio or PipeWire, over PulseAudio's own protocol.
//! - `device` (Windows, Android): the sound card through cpal (WASAPI, AAudio), with `resample` to and from
//!   its own rate and channels.

pub mod buffer;
pub mod codec;
#[cfg(any(windows, target_os = "android"))]
pub mod device;
#[cfg(target_os = "linux")]
pub mod pulse;
pub mod resample;
pub mod wire;

/// Samples a second, everywhere.
pub const RATE: u32 = 48_000;
/// One Opus packet holds this long.
pub const FRAME_MS: u32 = 20;
/// Samples of one channel in a packet.
pub const FRAME: usize = (RATE / 1000 * FRAME_MS) as usize;
/// The computer's sound: stereo.
pub const SOUND_CHANNELS: usize = 2;
/// The microphone: mono.
pub const MIC_CHANNELS: usize = 1;
/// Bits a second of the computer's sound (music and films too).
pub const SOUND_BITRATE: i32 = 96_000;
/// Bits a second of the microphone (speech).
pub const MIC_BITRATE: i32 = 32_000;

/// Bytes of `ms` milliseconds of 16-bit sound with `channels`.
pub const fn bytes_for_ms(ms: u32, channels: usize) -> usize {
    (RATE / 1000 * ms) as usize * channels * 2
}

/// Samples (all channels) of `ms` milliseconds.
pub const fn samples_for_ms(ms: u32, channels: usize) -> usize {
    (RATE / 1000 * ms) as usize * channels
}

/// 16-bit little-endian bytes to samples.
pub fn samples_from_bytes(bytes: &[u8], out: &mut Vec<i16>) {
    out.extend(bytes.as_chunks::<2>().0.iter().map(|b| i16::from_le_bytes(*b)));
}

/// Samples to 16-bit little-endian bytes.
pub fn bytes_from_samples(samples: &[i16], out: &mut [u8]) {
    for (b, s) in out.as_chunks_mut::<2>().0.iter_mut().zip(samples) {
        b.copy_from_slice(&s.to_le_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frame_is_twenty_milliseconds() {
        assert_eq!(FRAME, 960);
        assert_eq!(bytes_for_ms(20, 2), 3840);
        assert_eq!(samples_for_ms(20, 1), 960);
    }

    #[test]
    fn samples_and_bytes_round_trip() {
        let s = [0i16, 1, -1, i16::MAX, i16::MIN];
        let mut b = [0u8; 10];
        bytes_from_samples(&s, &mut b);
        let mut back = Vec::new();
        samples_from_bytes(&b, &mut back);
        assert_eq!(back, s);
    }
}
