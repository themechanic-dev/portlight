//! H.264 encoding on the CPU with OpenH264. "Camera real-time" mode: phase 0
//! measured it 6x faster than "screen content" (9 vs 65 ms per 1080p frame
//! in a 4-core VM). One encoder per screen.

use anyhow::{Result, anyhow};
use openh264::OpenH264API;
use openh264::encoder::{BitRate, Complexity, Encoder, EncoderConfig, FrameRate, RateControlMode, UsageType};
use openh264::formats::YUVSlices;

use crate::frame::Frame;

pub struct H264 {
    enc: Encoder,
    planar: yuv::YuvPlanarImageMut<'static, u8>,
    width: u32,
    height: u32,
}

impl H264 {
    pub fn new(width: u32, height: u32, fps: f32, bitrate_bps: u32) -> Result<Self> {
        let config = EncoderConfig::new()
            .usage_type(UsageType::CameraVideoRealTime)
            .complexity(Complexity::Low)
            .max_frame_rate(FrameRate::from_hz(fps))
            .bitrate(BitRate::from_bps(bitrate_bps))
            .rate_control_mode(RateControlMode::Bitrate)
            .skip_frames(false)
            .num_threads(4)
            .max_slice_len(60_000);
        let enc = Encoder::with_api_config(OpenH264API::from_source(), config)?;
        let planar = yuv::YuvPlanarImageMut::<u8>::alloc(width, height, yuv::YuvChromaSubsampling::Yuv420);
        Ok(Self { enc, planar, width, height })
    }

    /// The next frame must be a key frame (new viewer, lost frames).
    pub fn force_key_frame(&mut self) {
        self.enc.force_intra_frame();
    }

    /// BGRX frame -> Annex B H.264 access unit (BT.709 full range, like the client expects).
    pub fn encode(&mut self, frame: &Frame) -> Result<Vec<u8>> {
        yuv::bgra_to_yuv420(
            &mut self.planar,
            &frame.data,
            frame.stride as u32,
            yuv::YuvRange::Full,
            yuv::YuvStandardMatrix::Bt709,
            yuv::YuvConversionMode::Balanced,
        )
        .map_err(|e| anyhow!("rgb->yuv: {e:?}"))?;
        let p = &self.planar;
        let slices = YUVSlices::new(
            (p.y_plane.borrow(), p.u_plane.borrow(), p.v_plane.borrow()),
            (self.width as usize, self.height as usize),
            (p.y_stride as usize, p.u_stride as usize, p.v_stride as usize),
        );
        Ok(self.enc.encode(&slices)?.to_vec())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openh264::decoder::Decoder;
    use openh264::formats::YUVSource as _;

    /// A screen of `w`×`h` (BGRX, a gradient) through the encoder and back through OpenH264's decoder.
    fn round_trip(w: u32, h: u32) -> Result<(usize, usize)> {
        let stride = w as usize * 4;
        let mut data = vec![0u8; stride * h as usize];
        for (i, px) in data.chunks_exact_mut(4).enumerate() {
            let (x, y) = (i % w as usize, i / w as usize);
            px.copy_from_slice(&[(x % 256) as u8, (y % 256) as u8, ((x + y) % 256) as u8, 255]);
        }
        let frame = Frame { width: w, height: h, stride, data };
        let mut enc = H264::new(w, h, 30.0, 20_000_000)?;
        enc.force_key_frame();
        let au = enc.encode(&frame)?;
        let mut dec = Decoder::new()?;
        let pic = dec.decode(&au)?.ok_or_else(|| anyhow!("no picture back"))?;
        Ok(pic.dimensions())
    }

    #[test]
    fn screens_larger_than_the_encoder_takes_encode_smaller() {
        use crate::server::{Fit, Place};
        // OpenH264 itself refuses them (measured 28/11/2026), the reason for `Fit`...
        assert!(round_trip(5120, 1440).is_err());
        // ...and takes them as the viewer gets them, 3840×2160 lying and 2160×3840 standing the largest.
        for (w, h) in [(1920, 1080), (3840, 2160), (5120, 1440), (5120, 2880), (7680, 4320), (1440, 5120), (5121, 1441)] {
            let place = [Place { x: 0, y: 0, width: w, height: h, primary: true }];
            let s = Fit::of(&place, (3840, 2160)).shown(&place)[0];
            let back = round_trip(s.width, s.height).unwrap_or_else(|e| panic!("{w}x{h} as {}x{}: {e:#}", s.width, s.height));
            assert_eq!(back, (s.width as usize, s.height as usize), "{w}x{h}");
        }
    }
}
