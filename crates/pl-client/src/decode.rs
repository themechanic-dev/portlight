//! One H.264 decoder per screen, each on its own thread (M3, 19/11/2026).
//!
//! IronRDP's graphics pipeline has a single decoder for every surface and is not even told which surface a
//! picture belongs to; with one stream per screen (the agent's way, M2) each stream needs its own decoder,
//! or the pictures of one screen would be decoded against the previous picture of another. The decoders
//! here take the H.264 data straight from the wire (`gfx`), give the picture as YUV (no conversion on the
//! processor: the graphics card turns it into colour), and say when a frame is done, so that the server
//! hears back only once the picture is ready (its flow control).
//!
//! OpenH264, in software, works on every computer, virtual machines included. On Android (M10) the phone's
//! own hardware decodes, straight into the app's textures (`mediacodec`), behind the same `Job`/`Done`.
//! Decoding on the graphics card of a computer (VA-API, NVDEC) comes later.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::Instant;

use openh264::OpenH264API;
use openh264::decoder::{Decoder, DecoderConfig};
use openh264::formats::YUVSource as _;

use crate::screens::Screen;

/// A picture to decode: the H.264 access unit of one frame of one screen.
pub struct Job {
    pub frame_id: u32,
    pub data: Vec<u8>,
}

/// A frame is decoded (or could not be): the session may tell the server.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Done {
    pub surface: u16,
    pub frame_id: u32,
    pub ms: f64,
    pub ok: bool,
}

/// Where decoders report back, and what they call when a new picture is ready (the app's texture).
pub type DoneSender = tokio::sync::mpsc::UnboundedSender<Done>;
pub type OnPicture = Arc<dyn Fn(u16) + Send + Sync>;
/// What a decoder calls when it needs a whole picture (a key frame) from the computer to go on (Android: a
/// new texture after the app was in the background).
pub type OnNeedKey = Arc<dyn Fn() + Send + Sync>;

struct Worker {
    jobs: mpsc::Sender<Job>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for Worker {
    fn drop(&mut self) {
        // Closing the queue ends the thread after the jobs already given.
        let (dead, _) = mpsc::channel();
        drop(std::mem::replace(&mut self.jobs, dead));
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// The decoders of one session, one per surface, made on the first picture of each.
pub struct Decoders {
    workers: HashMap<u16, Worker>,
    done: DoneSender,
    #[cfg_attr(target_os = "android", allow(dead_code))]
    on_picture: OnPicture,
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    need_key: OnNeedKey,
    /// Set: the pictures are not decoded (M14: a tab behind that is being recorded, the recording takes them as
    /// they come). Each is reported done at once, so the computer keeps sending.
    skip: Arc<AtomicBool>,
    /// Screens whose pictures were skipped: their decoder waits for a whole picture before it goes on.
    stale: HashSet<u16>,
}

impl Decoders {
    pub fn new(done: DoneSender, on_picture: OnPicture, need_key: OnNeedKey) -> Self {
        Self { workers: HashMap::new(), done, on_picture, need_key, skip: Arc::new(AtomicBool::new(false)), stale: HashSet::new() }
    }

    /// Pictures go undecoded while `skip` is set (see `skip`).
    pub fn skipping(mut self, skip: Arc<AtomicBool>) -> Self {
        self.skip = skip;
        self
    }

    /// Hand a picture of `screen` to its decoder. False when the decoder could not be started (the frame is
    /// then reported done at once, so the server is not left waiting).
    pub fn decode(&mut self, screen: &Arc<Screen>, job: Job) -> bool {
        let surface = screen.place().surface;
        if self.skip.load(Ordering::Relaxed) {
            self.stale.insert(surface);
            let _ = self.done.send(Done { surface, frame_id: job.frame_id, ms: 0.0, ok: true });
            return true;
        }
        if self.stale.contains(&surface) {
            // After skipped pictures, the next ones would be decoded against an old one (smears): only from a
            // whole picture on, which the app asks for when it decodes again.
            if !is_key_frame(&job.data) {
                let _ = self.done.send(Done { surface, frame_id: job.frame_id, ms: 0.0, ok: true });
                return true;
            }
            self.stale.remove(&surface);
        }
        if !self.workers.contains_key(&surface) {
            #[cfg(not(target_os = "android"))]
            let made = spawn(Arc::clone(screen), self.done.clone(), Arc::clone(&self.on_picture));
            #[cfg(target_os = "android")]
            let made = crate::mediacodec::spawn(Arc::clone(screen), self.done.clone(), Arc::clone(&self.need_key))
                .map(|(jobs, thread)| Worker { jobs, thread: Some(thread) });
            match made {
                Ok(w) => {
                    self.workers.insert(surface, w);
                }
                Err(e) => {
                    log!("[decode] surface {surface}: no decoder: {e}");
                    let _ = self.done.send(Done { surface, frame_id: job.frame_id, ms: 0.0, ok: false });
                    return false;
                }
            }
        }
        let frame_id = job.frame_id;
        if self.workers[&surface].jobs.send(job).is_err() {
            self.workers.remove(&surface);
            let _ = self.done.send(Done { surface, frame_id, ms: 0.0, ok: false });
            return false;
        }
        true
    }

    /// The surface is gone (or the graphics were reset): its decoder too.
    pub fn remove(&mut self, surface: u16) {
        self.workers.remove(&surface);
    }

    pub fn clear(&mut self) {
        self.workers.clear();
    }
}

#[cfg_attr(target_os = "android", allow(dead_code))]
fn spawn(screen: Arc<Screen>, done: DoneSender, on_picture: OnPicture) -> anyhow::Result<Worker> {
    let surface = screen.place().surface;
    let mut decoder = Decoder::with_api_config(OpenH264API::from_source(), DecoderConfig::new())?;
    let (tx, rx) = mpsc::channel::<Job>();
    let thread = std::thread::Builder::new().name(format!("pl-decode-{surface}")).spawn(move || {
        let mut annex_b = Vec::new();
        for job in rx {
            let t = Instant::now();
            let data = to_annex_b(&job.data, &mut annex_b);
            let ok = match decoder.decode(data) {
                Ok(Some(yuv)) => {
                    let place = screen.place();
                    let (dw, dh) = yuv.dimensions();
                    // The surface's own size; the decoder's picture is that, rounded up to blocks of 16.
                    let (w, h) = (place.width.min(dw as u32), place.height.min(dh as u32));
                    let (ys, us, _) = yuv.strides();
                    let mut p = screen.take_spare();
                    p.fill(w, h, yuv.y(), yuv.u(), yuv.v(), ys, us);
                    screen.publish(p);
                    on_picture(surface);
                    true
                }
                Ok(None) => true, // nothing to show yet (parameter sets only)
                Err(e) => {
                    log!("[decode] surface {surface}, frame {}: {e}", job.frame_id);
                    false
                }
            };
            let ms = t.elapsed().as_secs_f64() * 1000.0;
            if done.send(Done { surface, frame_id: job.frame_id, ms, ok }).is_err() {
                break; // the session is gone
            }
        }
    })?;
    Ok(Worker { jobs: tx, thread: Some(thread) })
}

/// Whether an access unit (Annex B) starts a new picture from scratch: it holds an IDR slice or the
/// parameter sets (our agent sends both together). A decoder that missed the stream so far starts there.
pub fn is_key_frame(data: &[u8]) -> bool {
    let mut i = 0;
    while i + 3 < data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            let kind = data[i + 3] & 0x1f;
            if kind == 5 || kind == 7 {
                return true;
            }
            i += 3;
        } else {
            i += 1;
        }
    }
    false
}

/// The H.264 data as OpenH264 takes it: Annex B (start codes). Our agent sends Annex B already; the
/// RDP specification's AVC format (a 4-byte big-endian length before each unit) is converted into `buf`.
pub fn to_annex_b<'a>(data: &'a [u8], buf: &'a mut Vec<u8>) -> &'a [u8] {
    if data.starts_with(&[0, 0, 0, 1]) || data.starts_with(&[0, 0, 1]) {
        return data;
    }
    buf.clear();
    let mut rest = data;
    while rest.len() >= 4 {
        let n = u32::from_be_bytes([rest[0], rest[1], rest[2], rest[3]]) as usize;
        rest = &rest[4..];
        let n = n.min(rest.len());
        buf.extend_from_slice(&[0, 0, 0, 1]);
        buf.extend_from_slice(&rest[..n]);
        rest = &rest[n..];
    }
    buf
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::screens::Place;

    #[test]
    fn annex_b_stays_and_avc_is_converted() {
        let mut buf = Vec::new();
        let annex = [0, 0, 0, 1, 0x67, 1, 2, 0, 0, 1, 0x68, 3];
        assert_eq!(to_annex_b(&annex, &mut buf), &annex);
        let avc = [0, 0, 0, 3, 0x67, 1, 2, 0, 0, 0, 2, 0x68, 3];
        assert_eq!(to_annex_b(&avc, &mut buf), &[0, 0, 0, 1, 0x67, 1, 2, 0, 0, 0, 1, 0x68, 3]);
    }

    #[test]
    fn key_frames_are_told_from_the_others() {
        // SPS + PPS + IDR, as our agent sends a key frame; then a P slice alone.
        assert!(is_key_frame(&[0, 0, 0, 1, 0x67, 9, 0, 0, 0, 1, 0x68, 9, 0, 0, 1, 0x65, 9]));
        assert!(is_key_frame(&[0, 0, 1, 0x65, 1, 2]));
        assert!(!is_key_frame(&[0, 0, 0, 1, 0x41, 1, 2, 3]));
        assert!(!is_key_frame(&[]));
    }

    /// A tab behind that records (M14): its pictures are reported done at once, none decoded; decoding again,
    /// pictures before the next whole one are still passed over.
    #[test]
    fn skipped_pictures_are_done_at_once_and_decoding_starts_again_at_a_key_frame() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let skip = Arc::new(AtomicBool::new(true));
        let mut d = Decoders::new(tx, Arc::new(|_| {}), Arc::new(|| {})).skipping(Arc::clone(&skip));
        let screen = Arc::new(Screen::new(Place { surface: 3, x: 0, y: 0, width: 64, height: 48, mapped: true }));
        let p_slice = vec![0, 0, 0, 1, 0x41, 1, 2];
        assert!(d.decode(&screen, Job { frame_id: 1, data: p_slice.clone() }));
        assert_eq!(rx.try_recv().unwrap(), Done { surface: 3, frame_id: 1, ms: 0.0, ok: true });
        assert!(d.workers.is_empty(), "nothing was decoded");
        skip.store(false, Ordering::Relaxed);
        assert!(d.decode(&screen, Job { frame_id: 2, data: p_slice }));
        assert_eq!(rx.try_recv().unwrap().frame_id, 2);
        assert!(d.workers.is_empty(), "not from a picture that is not whole");
        assert!(d.stale.contains(&3));
    }

    /// Two screens, each its own stream, frames interleaved as they come over the wire: each decoder sees
    /// only its own screen's frames, and every picture comes out as it went in.
    #[test]
    fn two_interleaved_streams_decode_each_on_its_own() {
        use openh264::encoder::{Encoder, EncoderConfig};
        use openh264::formats::YUVBuffer;

        let (w, h) = (64usize, 48usize);
        let mut encoders: Vec<Encoder> = (0..2)
            .map(|_| Encoder::with_api_config(OpenH264API::from_source(), EncoderConfig::new()).unwrap())
            .collect();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen2 = Arc::clone(&seen);
        let mut decoders = Decoders::new(tx, Arc::new(move |s| seen2.lock().unwrap().push(s)), Arc::new(|| {}));
        let screens: Vec<Arc<Screen>> = (1..=2u16)
            .map(|s| Arc::new(Screen::new(Place { surface: s, x: 0, y: 0, width: w as u32, height: h as u32, mapped: true })))
            .collect();
        // Screen 1 grows brighter, screen 2 darker: a picture decoded against the other's would be far off.
        let mut frame_id = 0;
        for step in 0..6u8 {
            for (i, enc) in encoders.iter_mut().enumerate() {
                let level = if i == 0 { 40 + step * 30 } else { 220 - step * 30 };
                let rgb = vec![level; w * h * 3];
                let yuv = YUVBuffer::from_rgb8_source(openh264::formats::RgbSliceU8::new(&rgb, (w, h)));
                let au = enc.encode(&yuv).unwrap().to_vec();
                frame_id += 1;
                assert!(decoders.decode(&screens[i], Job { frame_id, data: au }));
            }
        }
        let mut done = Vec::new();
        while done.len() < 12 {
            done.push(rx.blocking_recv().unwrap());
        }
        assert!(done.iter().all(|d| d.ok), "{done:?}");
        for (i, s) in screens.iter().enumerate() {
            let y = s.with_shown(|p, _, _| (p.width, p.height, p.y[p.y.len() / 2])).unwrap();
            assert_eq!((y.0, y.1), (w as u32, h as u32));
            // The last levels were 190 (screen 1) and 70 (screen 2): their brightness, give or take.
            let want = if i == 0 { 190.0 } else { 70.0 };
            let got = f64::from(y.2);
            assert!((got - want * 0.86 - 16.0).abs() < 12.0, "screen {}: Y {got} for level {want}", i + 1);
        }
        assert_eq!(seen.lock().unwrap().len(), 12);
    }
}
