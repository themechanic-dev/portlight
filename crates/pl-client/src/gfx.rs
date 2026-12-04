//! The graphics channel (EGFX) with our own path for the H.264 pictures (M3, 19/11/2026, his choice:
//! «Δικός μας δρόμος»).
//!
//! IronRDP's `GraphicsPipelineClient` keeps doing everything else: capabilities, surfaces, resets, the
//! other codecs (for servers other than ours, later). In front of it, `Gfx` takes every AVC420 picture
//! off the wire and gives it to the decoder of its own screen (`decode`), H.264 untouched: as YUV on
//! Linux, and the same data is what Android's hardware decoder takes. The ZGFX decompression happens once,
//! here; what goes on to IronRDP is wrapped uncompressed.
//!
//! Frames: a frame that only carries our pictures is acknowledged by us, once all its pictures are
//! decoded. The server keeps only a few frames in flight, so it slows down to what this computer can
//! decode instead of piling pictures up. A frame with anything else in it goes to IronRDP whole (its
//! pictures still decoded here), and IronRDP acknowledges it.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use ironrdp_core::{ReadCursor, decode, decode_cursor};
use ironrdp_dvc::{DvcClientProcessor, DvcMessage, DvcProcessor};
use ironrdp_egfx::client::{GraphicsPipelineClient, GraphicsPipelineHandler, Surface};
use ironrdp_egfx::decode::{DecodedFrame, DecoderError, DecoderResult, H264Decoder};
use ironrdp_egfx::pdu::{Avc420BitmapStream, Codec1Type, FrameAcknowledgePdu, GfxPdu, QueueDepth, WireToSurface1Pdu};
use ironrdp_graphics::zgfx;
use ironrdp_pdu::{PduResult, pdu_other_err};

use crate::decode::{Decoders, Done, Job};
use crate::events::Events;
use crate::record::RecordSlot;
use crate::screens::{Place, Screens};

/// A frame between StartFrame and EndFrame.
struct Pending {
    id: u32,
    /// Its PDUs that are not our pictures, in order, for IronRDP if the frame turns out mixed.
    held: Vec<u8>,
    pictures: u32,
    decoded: u32,
    other: bool,
}

/// What the session and the graphics channel share.
pub struct Core {
    pub channel_id: Option<u32>,
    pub decoders: Decoders,
    pub screens: Arc<Screens>,
    pub events: Arc<Events>,
    /// A recording, when there is one (M14): every picture goes to it as it came, before it is decoded.
    pub record: RecordSlot,
    frame: Option<Pending>,
    /// Ended frames of ours still waiting for pictures: frame id → pictures left.
    waiting: HashMap<u32, u32>,
    frames_decoded: u32,
}

impl Core {
    pub fn new(decoders: Decoders, screens: Arc<Screens>, events: Arc<Events>) -> Self {
        Self { channel_id: None, decoders, screens, events, record: Arc::new(Mutex::new(None)), frame: None, waiting: HashMap::new(),
               frames_decoded: 0 }
    }

    /// A decoder is done with a picture: the acknowledgement to send, when that was its frame's last one.
    pub fn decoded(&mut self, done: Done) -> Option<DvcMessage> {
        if let Some(left) = self.waiting.get_mut(&done.frame_id) {
            *left -= 1;
            if *left == 0 {
                self.waiting.remove(&done.frame_id);
                return Some(self.ack(done.frame_id));
            }
            return None;
        }
        // Decoded before its EndFrame was read (a frame split over several messages).
        if let Some(f) = self.frame.as_mut().filter(|f| f.id == done.frame_id) {
            f.decoded += 1;
        }
        None
    }

    fn ack(&mut self, frame_id: u32) -> DvcMessage {
        self.frames_decoded = self.frames_decoded.wrapping_add(1);
        let pdu = GfxPdu::FrameAcknowledge(FrameAcknowledgePdu {
            queue_depth: QueueDepth::from_u32(u32::try_from(self.waiting.len()).unwrap_or(u32::MAX)),
            frame_id,
            total_frames_decoded: self.frames_decoded,
        });
        Box::new(pdu)
    }

    fn picture(&mut self, wire: &WireToSurface1Pdu) -> PduResult<()> {
        let stream: Avc420BitmapStream<'_> = decode(&wire.bitmap_data).map_err(|e| pdu_other_err!("AVC420", source: e))?;
        let screen = match self.screens.get(wire.surface_id) {
            Some(s) => s,
            None => {
                // A picture for a surface not created yet (should not happen): give it a place from the
                // picture itself until the server maps it.
                let r = &wire.destination_rectangle;
                self.screens.get_or_add(Place {
                    surface: wire.surface_id,
                    x: 0,
                    y: 0,
                    width: u32::from(r.right.saturating_sub(r.left)),
                    height: u32::from(r.bottom.saturating_sub(r.top)),
                    mapped: false,
                })
            }
        };
        let frame_id = match self.frame.as_mut() {
            Some(f) => {
                f.pictures += 1;
                f.id
            }
            None => u32::MAX, // outside a frame: nothing to acknowledge
        };
        if let Some(r) = self.record.lock().unwrap().as_ref() {
            r.video(wire.surface_id, stream.data);
        }
        self.decoders.decode(&screen, Job { frame_id, data: stream.data.to_vec() });
        Ok(())
    }
}

/// IronRDP's graphics pipeline must believe it has an H.264 decoder, or it would not offer H.264 to the
/// server. Our pictures never reach it.
struct NotHere;

impl H264Decoder for NotHere {
    fn decode(&mut self, _data: &[u8]) -> DecoderResult<DecodedFrame> {
        Err(DecoderError::msg("H.264 pictures are decoded by Portlight's own decoders"))
    }

    fn reset(&mut self) {}
}

/// Hears IronRDP's surface news and keeps `Screens` (and the decoders) in step.
struct Watch {
    core: Arc<Mutex<Core>>,
}

impl GraphicsPipelineHandler for Watch {
    fn on_capabilities_confirmed(&mut self, caps: &ironrdp_egfx::pdu::CapabilitySet) {
        log!("[gfx] capabilities confirmed: {caps:?}");
    }

    fn on_reset_graphics(&mut self, width: u32, height: u32) {
        let mut core = self.core.lock().unwrap();
        core.decoders.clear();
        core.screens.clear();
        core.events.push(serde_json::json!({"event": "reset", "width": width, "height": height}));
    }

    fn on_surface_created(&mut self, surface: &Surface) {
        let core = self.core.lock().unwrap();
        let place = Place {
            surface: surface.id,
            x: 0,
            y: 0,
            width: u32::from(surface.width),
            height: u32::from(surface.height),
            mapped: false,
        };
        core.screens.get_or_add(place).set_place(|p| *p = place);
    }

    fn on_surface_deleted(&mut self, surface_id: u16) {
        let mut core = self.core.lock().unwrap();
        core.decoders.remove(surface_id);
        core.screens.remove(surface_id);
        screens_changed(&core);
    }

    fn on_surface_mapped(&mut self, surface_id: u16, origin_x: u32, origin_y: u32) {
        let core = self.core.lock().unwrap();
        if let Some(s) = core.screens.get(surface_id) {
            s.set_place(|p| {
                p.x = origin_x;
                p.y = origin_y;
                p.mapped = true;
            });
        }
        screens_changed(&core);
    }
}

fn screens_changed(core: &Core) {
    let places: Vec<_> = core
        .screens
        .places()
        .iter()
        .map(|p| serde_json::json!({"surface": p.surface, "x": p.x, "y": p.y, "width": p.width, "height": p.height}))
        .collect();
    let (w, h) = core.screens.desktop_size();
    core.events.push(serde_json::json!({"event": "screens", "screens": places, "width": w, "height": h}));
}

pub const CHANNEL_NAME: &str = "Microsoft::Windows::RDS::Graphics";

/// The graphics channel: our pictures to our decoders, everything else to IronRDP.
pub struct Gfx {
    inner: GraphicsPipelineClient,
    decompressor: zgfx::Decompressor,
    plain: Vec<u8>,
    core: Arc<Mutex<Core>>,
}

impl Gfx {
    pub fn new(core: Arc<Mutex<Core>>) -> Self {
        let inner = GraphicsPipelineClient::new(Box::new(Watch { core: Arc::clone(&core) }), Some(Box::new(NotHere)));
        Self { inner, decompressor: zgfx::Decompressor::new(), plain: Vec::new(), core }
    }

    /// Give what was gathered to IronRDP (never with `core` locked: its callbacks lock it).
    fn give_on(&mut self, channel_id: u32, bytes: &mut Vec<u8>, out: &mut Vec<DvcMessage>) -> PduResult<()> {
        if !bytes.is_empty() {
            out.extend(self.inner.process(channel_id, &zgfx::wrap_uncompressed(bytes))?);
            bytes.clear();
        }
        Ok(())
    }
}

impl DvcProcessor for Gfx {
    fn channel_name(&self) -> &str {
        CHANNEL_NAME
    }

    fn start(&mut self, channel_id: u32) -> PduResult<Vec<DvcMessage>> {
        self.core.lock().unwrap().channel_id = Some(channel_id);
        self.inner.start(channel_id)
    }

    fn close(&mut self, channel_id: u32) {
        self.inner.close(channel_id);
        let mut core = self.core.lock().unwrap();
        core.decoders.clear();
        core.channel_id = None;
    }

    fn process(&mut self, channel_id: u32, payload: &[u8]) -> PduResult<Vec<DvcMessage>> {
        let mut plain = std::mem::take(&mut self.plain);
        plain.clear();
        self.decompressor.decompress(payload, &mut plain).map_err(|e| pdu_other_err!("ZGFX", source: e))?;
        let mut out = Vec::new();
        let mut on = Vec::new(); // for IronRDP, in order
        let result = (|| {
            let total = plain.len();
            let mut cursor = ReadCursor::new(&plain);
            while !cursor.is_empty() {
                let start = total - cursor.len();
                let pdu: GfxPdu = decode_cursor(&mut cursor).map_err(|e| pdu_other_err!("EGFX", source: e))?;
                let bytes = &plain[start..total - cursor.len()];
                match pdu {
                    GfxPdu::WireToSurface1(wire) if wire.codec_id == Codec1Type::Avc420 => {
                        // Its surface must be known first: what came before goes on now.
                        self.give_on(channel_id, &mut on, &mut out)?;
                        self.core.lock().unwrap().picture(&wire)?;
                    }
                    GfxPdu::StartFrame(start) => {
                        let mut core = self.core.lock().unwrap();
                        if let Some(unended) = core.frame.take() {
                            on.extend_from_slice(&unended.held);
                        }
                        core.frame = Some(Pending { id: start.frame_id, held: bytes.to_vec(), pictures: 0, decoded: 0, other: false });
                    }
                    GfxPdu::EndFrame(end) => {
                        let mut core = self.core.lock().unwrap();
                        match core.frame.take() {
                            Some(f) if f.id == end.frame_id && !f.other => {
                                let left = f.pictures - f.decoded.min(f.pictures);
                                if left == 0 {
                                    out.push(core.ack(f.id));
                                } else {
                                    core.waiting.insert(f.id, left);
                                }
                            }
                            Some(f) => {
                                on.extend_from_slice(&f.held);
                                on.extend_from_slice(bytes);
                            }
                            None => on.extend_from_slice(bytes),
                        }
                    }
                    _ => {
                        let mut core = self.core.lock().unwrap();
                        match core.frame.as_mut() {
                            Some(f) => {
                                f.other = true;
                                f.held.extend_from_slice(bytes);
                            }
                            None => on.extend_from_slice(bytes),
                        }
                    }
                }
            }
            self.give_on(channel_id, &mut on, &mut out)
        })();
        self.plain = plain;
        result.map(|()| out)
    }
}

impl DvcClientProcessor for Gfx {}

ironrdp_core::impl_as_any!(Gfx);

#[cfg(test)]
mod tests {
    use super::*;
    use ironrdp_core::encode_vec;
    use ironrdp_egfx::pdu::{
        CreateSurfacePdu, EndFramePdu, MapSurfaceToOutputPdu, PixelFormat, SolidFillPdu, StartFramePdu, Timestamp,
    };
    use ironrdp_pdu::geometry::{ExclusiveRectangle, InclusiveRectangle};

    fn core() -> (Arc<Mutex<Core>>, tokio::sync::mpsc::UnboundedReceiver<Done>) {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let decoders = Decoders::new(tx, Arc::new(|_| {}), Arc::new(|| {}));
        let core = Core::new(decoders, Arc::new(Screens::default()), Arc::new(Events::default()));
        (Arc::new(Mutex::new(core)), rx)
    }

    fn wire(pdus: &[GfxPdu]) -> Vec<u8> {
        let mut plain = Vec::new();
        for p in pdus {
            plain.extend(encode_vec(p).unwrap());
        }
        zgfx::wrap_uncompressed(&plain)
    }

    fn start(id: u32) -> GfxPdu {
        GfxPdu::StartFrame(StartFramePdu { timestamp: Timestamp { milliseconds: 0, seconds: 0, minutes: 0, hours: 0 }, frame_id: id })
    }

    fn end(id: u32) -> GfxPdu {
        GfxPdu::EndFrame(EndFramePdu { frame_id: id })
    }

    fn acks(out: &[DvcMessage]) -> Vec<u32> {
        out.iter()
            .filter_map(|m| match decode::<GfxPdu>(&encode_vec(m.as_ref()).unwrap()).unwrap() {
                GfxPdu::FrameAcknowledge(a) => Some(a.frame_id),
                _ => None,
            })
            .collect()
    }

    /// A picture: real H.264 of a small grey frame, in an AVC420 bitmap stream.
    fn picture(surface: u16) -> GfxPdu {
        use openh264::encoder::{Encoder, EncoderConfig};
        use openh264::formats::{RgbSliceU8, YUVBuffer};
        let mut enc = Encoder::with_api_config(openh264::OpenH264API::from_source(), EncoderConfig::new()).unwrap();
        let rgb = vec![128u8; 64 * 48 * 3];
        let au = enc.encode(&YUVBuffer::from_rgb8_source(RgbSliceU8::new(&rgb, (64, 48)))).unwrap().to_vec();
        let stream = Avc420BitmapStream {
            rectangles: vec![InclusiveRectangle { left: 0, top: 0, right: 63, bottom: 47 }],
            quant_qual_vals: vec![ironrdp_egfx::pdu::QuantQuality { quantization_parameter: 22, progressive: false, quality: 100 }],
            data: &au,
        };
        GfxPdu::WireToSurface1(WireToSurface1Pdu {
            surface_id: surface,
            codec_id: Codec1Type::Avc420,
            pixel_format: PixelFormat::XRgb,
            destination_rectangle: ExclusiveRectangle { left: 0, top: 0, right: 64, bottom: 48 },
            bitmap_data: encode_vec(&stream).unwrap(),
        })
    }

    fn surface(id: u16, x: u32) -> [GfxPdu; 2] {
        [
            GfxPdu::CreateSurface(CreateSurfacePdu { surface_id: id, width: 64, height: 48, pixel_format: PixelFormat::XRgb }),
            GfxPdu::MapSurfaceToOutput(MapSurfaceToOutputPdu { surface_id: id, output_origin_x: x, output_origin_y: 0 }),
        ]
    }

    /// Our frames are acknowledged only once their picture is decoded; the screens come from IronRDP's
    /// surface news; each surface gets its own decoder.
    #[test]
    fn pictures_go_to_their_screens_and_frames_wait_for_them() {
        let (core, mut done) = core();
        let mut gfx = Gfx::new(Arc::clone(&core));
        gfx.start(7).unwrap();
        // The server confirms capabilities before anything else (else IronRDP ignores the rest).
        let confirm = GfxPdu::CapabilitiesConfirm(ironrdp_egfx::pdu::CapabilitiesConfirmPdu::from_typed(
            &ironrdp_egfx::pdu::CapabilitySet::V8_1 { flags: ironrdp_egfx::pdu::CapabilitiesV81Flags::AVC420_ENABLED },
        ));
        let mut first = vec![confirm];
        first.extend(surface(1, 0));
        first.extend(surface(2, 64));
        first.extend([start(10), picture(1), end(10), start(11), picture(2), end(11)]);
        let out = gfx.process(7, &wire(&first)).unwrap();
        assert!(acks(&out).is_empty(), "nothing acknowledged before it is decoded");
        let places = core.lock().unwrap().screens.places();
        assert_eq!(places.iter().map(|p| (p.surface, p.x)).collect::<Vec<_>>(), [(1, 0), (2, 64)]);
        let mut acked = Vec::new();
        for _ in 0..2 {
            let d = done.blocking_recv().unwrap();
            assert!(d.ok);
            if let Some(m) = core.lock().unwrap().decoded(d) {
                acked.extend(acks(&[m]));
            }
        }
        acked.sort();
        assert_eq!(acked, [10, 11]);
        for s in [1, 2] {
            let screen = core.lock().unwrap().screens.get(s).unwrap();
            assert_eq!(screen.with_shown(|p, _, _| (p.width, p.height)), Some((64, 48)));
        }
    }

    /// A frame with something else in it goes to IronRDP whole, and IronRDP acknowledges it at once.
    #[test]
    fn a_mixed_frame_goes_to_ironrdp() {
        let (core, _done) = core();
        let mut gfx = Gfx::new(Arc::clone(&core));
        gfx.start(7).unwrap();
        let confirm = GfxPdu::CapabilitiesConfirm(ironrdp_egfx::pdu::CapabilitiesConfirmPdu::from_typed(
            &ironrdp_egfx::pdu::CapabilitySet::V8_1 { flags: ironrdp_egfx::pdu::CapabilitiesV81Flags::AVC420_ENABLED },
        ));
        let mut pdus = vec![confirm];
        pdus.extend(surface(1, 0));
        let fill = GfxPdu::SolidFill(SolidFillPdu {
            surface_id: 1,
            fill_pixel: ironrdp_egfx::pdu::Color { b: 0, g: 0, r: 0, xa: 0 },
            rectangles: vec![ExclusiveRectangle { left: 0, top: 0, right: 10, bottom: 10 }],
        });
        pdus.extend([start(20), fill, end(20)]);
        let out = gfx.process(7, &wire(&pdus)).unwrap();
        assert_eq!(acks(&out), [20]);
    }
}
