//! Android (M10, 20/11/2026): each remote screen decoded by the phone's own hardware (MediaCodec), straight
//! into the app's texture: no picture passes through the processor (phase 0, test 6: four 1080p screens at
//! 30 frames a second, 12 ms each, on the S22). The H.264 data is the same as on Linux (`gfx`); only the
//! decoder differs, behind the same `Job`/`Done`.
//!
//! The texture comes from the app a little after the first pictures, and goes when the app goes to the
//! background. So the stream since its last key frame is kept (up to `KEEP_BYTES`) for a decoder made later;
//! when that is not enough, the decoder asks the session for a whole picture (`OnNeedKey`).
//!
//! A frame is reported done when the decoder has drawn it, so the computer sends only as fast as the phone
//! shows (the same flow control as on Linux).

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::anyhow;
use ndk::media::media_codec::{DequeuedInputBufferResult, DequeuedOutputBufferInfoResult, MediaCodec, MediaCodecDirection};
use ndk::media::media_format::MediaFormat;
use ndk::native_window::NativeWindow;

use crate::decode::{Done, DoneSender, Job, OnNeedKey, is_key_frame, to_annex_b};
use crate::screens::{Place, Screen};

/// The stream since its last key frame, kept for a decoder made later (per screen).
const KEEP_BYTES: usize = 4 << 20;
/// At most one request for a whole picture in this long.
const ASK_AGAIN: Duration = Duration::from_millis(1500);
/// A frame the decoder has not drawn after this long is reported anyway (the computer must not wait).
const GIVE_UP: Duration = Duration::from_millis(500);
/// How long to wait for a free input buffer before the decoder counts as stuck.
const INPUT_WAIT: Duration = Duration::from_millis(100);
/// Frames kept for a later decoder are not reported again.
const KEPT: u32 = u32::MAX;

pub fn spawn(screen: Arc<Screen>, done: DoneSender, need_key: OnNeedKey) -> anyhow::Result<(mpsc::Sender<Job>, JoinHandle<()>)> {
    let surface = screen.place().surface;
    let (tx, rx) = mpsc::channel::<Job>();
    let thread = std::thread::Builder::new().name(format!("pl-mediacodec-{surface}")).spawn(move || {
        Worker {
            screen,
            surface,
            done,
            need_key,
            codec: None,
            failed: None,
            kept: Vec::new(),
            kept_bytes: 0,
            kept_whole: false,
            seen: false,
            inflight: VecDeque::new(),
            pts: 0,
            asked: None,
            alive: true,
        }
        .run(rx);
    })?;
    Ok((tx, thread))
}

struct Codec {
    /// The texture's number (`Screen::window`) this decoder draws into.
    generation: u64,
    codec: MediaCodec,
    /// It has had a key frame: what follows can be decoded.
    keyed: bool,
}

struct Worker {
    screen: Arc<Screen>,
    surface: u16,
    done: DoneSender,
    need_key: OnNeedKey,
    codec: Option<Codec>,
    /// The texture whose decoder could not be made: not tried again until the texture changes.
    failed: Option<u64>,
    /// The stream since its last key frame (Annex B access units), and whether it starts with that key frame.
    kept: Vec<Vec<u8>>,
    kept_bytes: usize,
    kept_whole: bool,
    /// Pictures have come (before the first, there is nothing to ask for: it is a key frame).
    seen: bool,
    /// In the decoder, oldest first: (presentation time, frame, when it came).
    inflight: VecDeque<(u64, u32, Instant)>,
    pts: u64,
    asked: Option<Instant>,
    alive: bool,
}

impl Worker {
    fn run(mut self, rx: mpsc::Receiver<Job>) {
        let mut annex_b = Vec::new();
        while self.alive {
            self.follow_texture();
            match rx.recv_timeout(Duration::from_millis(4)) {
                Ok(job) => {
                    let came = Instant::now();
                    let data = to_annex_b(&job.data, &mut annex_b).to_vec();
                    self.take(job.frame_id, data, came);
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break, // the screen or the session is gone
            }
            self.drain();
        }
        self.drop_codec();
    }

    /// A decoder for the texture the app gives now: made when one comes, dropped when it goes.
    fn follow_texture(&mut self) {
        let (generation, window) = self.screen.window();
        if self.codec.as_ref().is_some_and(|c| c.generation == generation) {
            return;
        }
        if self.codec.is_none() && (window.is_none() || self.failed == Some(generation)) {
            return;
        }
        self.drop_codec();
        let Some(window) = window else { return };
        match make(&window, self.screen.place()) {
            Ok(codec) => {
                log!("[mediacodec] surface {}: decoder ready ({}x{})", self.surface, self.screen.place().width,
                          self.screen.place().height);
                self.codec = Some(Codec { generation, codec, keyed: false });
                // What came before the texture, from its last key frame on, so the picture shows at once.
                if self.kept_whole {
                    let kept = std::mem::take(&mut self.kept);
                    for data in &kept {
                        if !self.queue(KEPT, data, Instant::now()) {
                            break;
                        }
                    }
                    if self.kept.is_empty() {
                        self.kept = kept;
                    }
                } else if self.seen {
                    self.ask_key();
                }
            }
            Err(e) => {
                log!("[mediacodec] surface {}: no decoder: {e:#}", self.surface);
                self.failed = Some(generation);
            }
        }
    }

    fn take(&mut self, frame_id: u32, data: Vec<u8>, came: Instant) {
        self.seen = true;
        let key = is_key_frame(&data);
        let usable = match &self.codec {
            None => false,                     // no texture: nothing to show it on (kept for later)
            Some(c) => c.keyed || key,
        };
        if usable {
            self.queue(frame_id, &data, came);
        } else {
            if self.codec.is_some() {
                self.ask_key();
            }
            self.report(frame_id, came, true);
        }
        self.keep(data, key);
    }

    /// The stream since its last key frame, while it fits.
    fn keep(&mut self, data: Vec<u8>, key: bool) {
        if key {
            self.kept.clear();
            self.kept_bytes = 0;
            self.kept_whole = true;
        }
        if !self.kept_whole {
            return;
        }
        if self.kept_bytes + data.len() > KEEP_BYTES {
            self.kept.clear();
            self.kept_bytes = 0;
            self.kept_whole = false;
            return;
        }
        self.kept_bytes += data.len();
        self.kept.push(data);
    }

    /// Into the decoder. False when it could not take it (then it is dropped, and made again).
    fn queue(&mut self, frame_id: u32, data: &[u8], came: Instant) -> bool {
        let deadline = Instant::now() + INPUT_WAIT;
        while let Some(c) = self.codec.as_mut() {
            match c.codec.dequeue_input_buffer(Duration::from_millis(5)) {
                Ok(DequeuedInputBufferResult::Buffer(mut buffer)) => {
                    let room = buffer.buffer_mut();
                    if room.len() < data.len() {
                        log!("[mediacodec] surface {}: a picture of {} bytes, room for {}", self.surface, data.len(),
                                  room.len());
                        break;
                    }
                    for (to, from) in room.iter_mut().zip(data) {
                        to.write(*from);
                    }
                    let pts = self.pts;
                    self.pts += 33_333;
                    if let Err(e) = c.codec.queue_input_buffer(buffer, 0, data.len(), pts, 0) {
                        log!("[mediacodec] surface {}: queue: {e:?}", self.surface);
                        break;
                    }
                    if is_key_frame(data) {
                        c.keyed = true;
                    }
                    self.inflight.push_back((pts, frame_id, came));
                    return true;
                }
                Ok(DequeuedInputBufferResult::TryAgainLater) => {
                    self.drain();
                    if Instant::now() >= deadline {
                        log!("[mediacodec] surface {}: no input buffer for {} ms", self.surface,
                                  INPUT_WAIT.as_millis());
                        break;
                    }
                }
                Err(e) => {
                    log!("[mediacodec] surface {}: input: {e:?}", self.surface);
                    break;
                }
            }
        }
        // The decoder is stuck or broken: this frame is reported, and a new decoder starts from what was kept.
        self.report(frame_id, came, false);
        self.drop_codec();
        false
    }

    /// Draw what the decoder has finished, and report those frames.
    fn drain(&mut self) {
        let Self { codec, inflight, done, surface, alive, .. } = self;
        if let Some(c) = codec.as_ref() {
            loop {
                match c.codec.dequeue_output_buffer(Duration::ZERO) {
                    Ok(DequeuedOutputBufferInfoResult::Buffer(out)) => {
                        let pts = u64::try_from(out.info().presentation_time_us()).unwrap_or(0);
                        if let Err(e) = c.codec.release_output_buffer(out, true) {
                            log!("[mediacodec] surface {surface}: draw: {e:?}");
                        }
                        // Every frame up to this one is done (a decoder may skip one).
                        while let Some(&(p, frame_id, came)) = inflight.front() {
                            if p > pts {
                                break;
                            }
                            inflight.pop_front();
                            *alive &= report(done, *surface, frame_id, came, true);
                        }
                    }
                    Ok(DequeuedOutputBufferInfoResult::TryAgainLater) => break,
                    Ok(_) => {} // a new output format: the texture follows by itself
                    Err(e) => {
                        log!("[mediacodec] surface {surface}: output: {e:?}");
                        break;
                    }
                }
            }
        }
        // Frames the decoder holds too long are reported anyway.
        while let Some(&(_, frame_id, came)) = inflight.front() {
            if came.elapsed() < GIVE_UP {
                break;
            }
            inflight.pop_front();
            *alive &= report(done, *surface, frame_id, came, false);
        }
    }

    fn drop_codec(&mut self) {
        if let Some(c) = self.codec.take() {
            let _ = c.codec.stop();
        }
        while let Some((_, frame_id, came)) = self.inflight.pop_front() {
            self.report(frame_id, came, true);
        }
    }

    fn ask_key(&mut self) {
        if self.asked.is_some_and(|t| t.elapsed() < ASK_AGAIN) {
            return;
        }
        self.asked = Some(Instant::now());
        log!("[mediacodec] surface {}: asking for a whole picture", self.surface);
        (self.need_key)();
    }

    fn report(&mut self, frame_id: u32, came: Instant, ok: bool) {
        self.alive &= report(&self.done, self.surface, frame_id, came, ok);
    }
}

/// Tell the session a frame is done (not for kept frames, already told). False when the session is gone.
fn report(done: &DoneSender, surface: u16, frame_id: u32, came: Instant, ok: bool) -> bool {
    if frame_id == KEPT {
        return true;
    }
    let ms = came.elapsed().as_secs_f64() * 1000.0;
    done.send(Done { surface, frame_id, ms, ok }).is_ok()
}

/// An H.264 decoder drawing into `window`, for a screen of `place`'s size, as fast as it can (low latency).
fn make(window: &NativeWindow, place: Place) -> anyhow::Result<MediaCodec> {
    let codec = MediaCodec::from_decoder_type("video/avc").ok_or_else(|| anyhow!("no H.264 decoder"))?;
    let mut format = MediaFormat::new();
    format.set_str("mime", "video/avc");
    format.set_i32("width", place.width as i32);
    format.set_i32("height", place.height as i32);
    // Android 11 and later: no pictures held back for reordering (our agent sends none to reorder).
    format.set_i32("low-latency", 1);
    // Real time, not as fast as possible.
    format.set_i32("priority", 0);
    codec.configure(&format, Some(window), MediaCodecDirection::Decoder).map_err(|e| anyhow!("configure: {e:?}"))?;
    codec.start().map_err(|e| anyhow!("start: {e:?}"))?;
    Ok(codec)
}
