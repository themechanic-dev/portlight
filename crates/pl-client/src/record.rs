//! Recording a connection (M14, his choice 26/11/2026: «A · Record + Claude»): each remote screen into an MP4 of
//! its own, its H.264 as it came over the wire (nothing encoded again: the processor hardly notices), with the
//! computer's sound and, when it is on, this device's microphone, mixed into one Opus track.
//!
//! The files are fragmented MP4: a header first, then a fragment (`moof` + `mdat`) about every 2 s. A file cut
//! short (the app, the computer or the power gone) plays up to its last fragment. VLC, browsers, ffmpeg and
//! Windows' own player read them.
//!
//! Times are this device's: a picture is placed when it arrives, the sound as it is played. A screen's file
//! starts at its first whole picture (a key frame, asked for when the recording starts), at 0; a screen that comes
//! later (another monitor, a new size) gets a file of its own, and a screen that goes (the old size) ends its file
//! there (29/11/2026: after a new size the old file went on with the sound to the end, and the new one began at
//! the recording's 31 s, black before).

use std::collections::{HashMap, VecDeque};
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use serde_json::{Value, json};

use crate::events::Events;
use crate::screens::Screens;

/// Units a second of the pictures' times (the usual for video).
const VIDEO_SCALE: u64 = 90_000;
/// Units a second of the sound's times: its samples.
const AUDIO_SCALE: u64 = pl_audio::RATE as u64;
/// Samples of one channel in an Opus packet (20 ms).
const AUDIO_FRAME: u64 = pl_audio::FRAME as u64;
/// A fragment about this often.
const FRAGMENT: Duration = Duration::from_secs(2);
/// The sound is written this long after its time, so that packets that came a little late are in it.
const AUDIO_LATE: Duration = Duration::from_millis(100);
/// More sound waiting than this (the computer's clock a little fast, a burst after a stall): the oldest goes.
const AUDIO_BACKLOG_MS: u32 = 300;
/// The last picture of a file is shown at least this long.
const LAST_PICTURE: Duration = Duration::from_millis(33);

const SYNC: u32 = 0x0200_0000; // depends on no other sample
const NOT_SYNC: u32 = 0x0101_0000; // depends on others, not a sync sample

/// Where recordings are: in the session (`Shared`), the graphics channel and the sound.
pub type RecordSlot = Arc<Mutex<Option<Arc<Recorder>>>>;

/// What a recording left: its files (those with pictures in them).
#[derive(Debug, Clone, Default)]
pub struct Saved {
    pub files: Vec<PathBuf>,
    pub seconds: f64,
    pub bytes: u64,
    pub error: Option<String>,
}

impl Saved {
    pub fn json(&self) -> Value {
        json!({
            "ok": self.error.is_none(),
            "files": self.files.iter().map(|p| p.to_string_lossy()).collect::<Vec<_>>(),
            "seconds": self.seconds,
            "bytes": self.bytes,
            "error": self.error,
        })
    }
}

pub struct Recorder {
    started: Instant,
    inner: Mutex<Inner>,
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
}

struct Inner {
    started: Instant,
    dir: PathBuf,
    name: String,
    screens: Arc<Screens>,
    events: Arc<Events>,
    /// By surface: the files being written.
    files: HashMap<u16, Mp4>,
    /// Names given so far (a later file never takes one).
    names: Vec<PathBuf>,
    /// Files ended with pictures in them, in order.
    done: Vec<PathBuf>,
    bytes_done: u64,
    sound: Option<Mix>,
    last_fragment: Instant,
    error: Option<String>,
    /// Ended: what it left (a second stop gets the same).
    saved: Option<Saved>,
}

/// The sound of the recording: the computer's and the microphone's, mixed and encoded again (Opus).
struct Mix {
    encoder: pl_audio::codec::Encoder,
    preskip: u16,
    sound: VecDeque<i16>, // stereo
    mic: VecDeque<i16>,   // mono
    frames: u64,          // written so far, 20 ms each
    pcm: Vec<i16>,
}

impl Recorder {
    /// Start recording into `dir` (made if missing), the files named after `name`. `sound`: the session has a
    /// sound connection (the files get a sound track).
    pub fn start(dir: &Path, name: &str, screens: Arc<Screens>, events: Arc<Events>, sound: bool) -> Result<Arc<Self>> {
        std::fs::create_dir_all(dir).with_context(|| format!("make {}", dir.display()))?;
        let mix = if sound {
            let mut encoder = pl_audio::codec::Encoder::sound()?;
            let preskip = encoder.lookahead();
            Some(Mix { encoder, preskip, sound: VecDeque::new(), mic: VecDeque::new(), frames: 0, pcm: Vec::new() })
        } else {
            None
        };
        let now = Instant::now();
        let recorder = Arc::new(Self {
            started: now,
            inner: Mutex::new(Inner {
                started: now,
                dir: dir.to_owned(),
                name: name.to_owned(),
                screens,
                events,
                files: HashMap::new(),
                names: Vec::new(),
                done: Vec::new(),
                bytes_done: 0,
                sound: mix,
                last_fragment: now,
                error: None,
                saved: None,
            }),
            thread: Mutex::new(None),
        });
        // A small thread writes the sound as it becomes due, and a fragment every 2 s.
        let weak = Arc::downgrade(&recorder);
        let thread = std::thread::Builder::new().name("pl-record".into()).spawn(move || {
            loop {
                std::thread::sleep(Duration::from_millis(100));
                let Some(r) = weak.upgrade() else { return };
                if !r.tick() {
                    return;
                }
            }
        })?;
        *recorder.thread.lock().unwrap() = Some(thread);
        Ok(recorder)
    }

    /// Still recording: not ended, nor stopped by a failure.
    pub fn recording(&self) -> bool {
        self.inner.lock().unwrap().saved.is_none()
    }

    /// How long it has been recording.
    pub fn seconds(&self) -> f64 {
        self.started.elapsed().as_secs_f64()
    }

    /// A picture of `surface` as it came (an H.264 access unit, Annex B or AVC).
    pub fn video(&self, surface: u16, data: &[u8]) {
        let t = self.since(Instant::now());
        let mut i = self.inner.lock().unwrap();
        if i.saved.is_some() {
            return;
        }
        if let Err(e) = i.video(surface, data, t) {
            i.fail(format!("{e:#}"));
        }
    }

    /// The computer's sound as it is played: 48 kHz, stereo.
    pub fn sound(&self, pcm: &[i16]) {
        let mut i = self.inner.lock().unwrap();
        if let Some(m) = i.sound.as_mut() {
            m.sound.extend(pcm.iter().copied());
            trim(&mut m.sound, 2);
        }
    }

    /// This device's microphone as it is heard: 48 kHz, mono.
    pub fn mic(&self, pcm: &[i16]) {
        let mut i = self.inner.lock().unwrap();
        if let Some(m) = i.sound.as_mut() {
            m.mic.extend(pcm.iter().copied());
            trim(&mut m.mic, 1);
        }
    }

    /// End it: the last fragment, every file closed. What it left (again on a second call).
    pub fn stop(&self) -> Saved {
        let saved = {
            let mut i = self.inner.lock().unwrap();
            if let Some(s) = &i.saved {
                return s.clone();
            }
            let now = self.since(Instant::now());
            i.finish(now)
        };
        if let Some(t) = self.thread.lock().unwrap().take() {
            let _ = t.join();
        }
        saved
    }

    fn since(&self, at: Instant) -> Duration {
        at.saturating_duration_since(self.started)
    }

    /// The thread's step: false once ended.
    fn tick(&self) -> bool {
        let now = self.since(Instant::now());
        let mut i = self.inner.lock().unwrap();
        if i.saved.is_some() {
            return false;
        }
        let r = (|| -> Result<()> {
            i.close_gone(now)?;
            i.write_sound(now.saturating_sub(AUDIO_LATE))?;
            if i.last_fragment.elapsed() >= FRAGMENT {
                i.last_fragment = Instant::now();
                for f in i.files.values_mut() {
                    f.fragment()?;
                }
            }
            Ok(())
        })();
        if let Err(e) = r {
            i.fail(format!("{e:#}"));
            return false;
        }
        true
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        // Never left half-written: the files end with their last fragment.
        let mut i = self.inner.lock().unwrap();
        if i.saved.is_none() {
            let now = self.started.elapsed();
            i.finish(now);
        }
    }
}

/// Keeps a queue of sound (`channels` interleaved) under `AUDIO_BACKLOG_MS`.
fn trim(q: &mut VecDeque<i16>, channels: usize) {
    let most = pl_audio::samples_for_ms(AUDIO_BACKLOG_MS, channels);
    if q.len() > most {
        let keep = pl_audio::samples_for_ms(AUDIO_BACKLOG_MS / 3, channels);
        q.drain(..q.len() - keep);
    }
}

impl Inner {
    fn video(&mut self, surface: u16, data: &[u8], t: Duration) -> Result<()> {
        let mut buf = Vec::new();
        let data = crate::decode::to_annex_b(data, &mut buf);
        let units = nal_units(data);
        let key = units.iter().any(|u| nal_type(u) == 5);
        let sps = units.iter().find(|u| nal_type(u) == 7);
        let pps = units.iter().find(|u| nal_type(u) == 8);
        // New parameter sets on a screen being written (a new size): that file ends, a new one begins.
        let changed = match (self.files.get(&surface), sps, pps) {
            (Some(f), Some(s), Some(p)) => f.sps.as_slice() != *s || f.pps.as_slice() != *p,
            _ => false,
        };
        if changed && let Some(f) = self.files.remove(&surface) {
            self.close(f, t)?;
        }
        self.close_gone(t)?;
        if !self.files.contains_key(&surface) {
            // A file starts at a whole picture.
            let (true, Some(sps), Some(pps)) = (key, sps, pps) else { return Ok(()) };
            let path = self.new_path(surface);
            let place = self.screens.get(surface).map(|s| s.place());
            let (w, h) = place.map_or((0, 0), |p| (p.width, p.height));
            let (w, h) = if w == 0 || h == 0 { sps_size(sps).unwrap_or((1920, 1080)) } else { (w, h) };
            let audio = self.sound.as_ref().map(|m| m.preskip);
            let mp4 = Mp4::create(&path, w, h, sps, pps, audio, t)?;
            log!("[record] screen {surface}: {} ({w}x{h})", path.display());
            self.files.insert(surface, mp4);
        }
        let f = self.files.get_mut(&surface).expect("made above");
        let mut sample = Vec::with_capacity(data.len() + 16);
        for u in &units {
            // The parameter sets are in the file's header; access unit delimiters are not needed.
            if matches!(nal_type(u), 7..=9) {
                continue;
            }
            sample.extend_from_slice(&(u.len() as u32).to_be_bytes());
            sample.extend_from_slice(u);
        }
        if !sample.is_empty() {
            f.picture(sample, key, ticks(t, VIDEO_SCALE));
        }
        Ok(())
    }

    /// The sound up to `until`: 20 ms frames of the computer's sound and the microphone together.
    fn write_sound(&mut self, until: Duration) -> Result<()> {
        let Some(m) = self.sound.as_mut() else { return Ok(()) };
        let frame = pl_audio::FRAME;
        while Duration::from_millis((m.frames + 1) * u64::from(pl_audio::FRAME_MS)) <= until {
            m.pcm.clear();
            m.pcm.resize(frame * 2, 0);
            for (n, s) in m.sound.drain(..m.sound.len().min(frame * 2)).enumerate() {
                m.pcm[n] = s;
            }
            for (n, s) in m.mic.drain(..m.mic.len().min(frame)).enumerate() {
                for c in 0..2 {
                    let at = n * 2 + c;
                    m.pcm[at] = m.pcm[at].saturating_add(s);
                }
            }
            let packet = m.encoder.encode(&m.pcm)?.to_vec();
            let at = m.frames * AUDIO_FRAME;
            m.frames += 1;
            for f in self.files.values_mut() {
                f.sound(&packet, at);
            }
        }
        Ok(())
    }

    /// The file for a screen: «name.mp4», or «name screen 2.mp4» when there are several; never one there already.
    fn new_path(&mut self, surface: u16) -> PathBuf {
        let mut places = self.screens.places();
        places.sort_by_key(|p| (p.y, p.x));
        let file = match places.iter().position(|p| p.surface == surface) {
            Some(i) if places.len() > 1 => format!("{} screen {}.mp4", self.name, i + 1),
            _ => format!("{}.mp4", self.name),
        };
        let mut n = 0;
        loop {
            let p = self.dir.join(pl_proto::numbered(&file, n));
            if !p.exists() && !self.names.contains(&p) {
                self.names.push(p.clone());
                return p;
            }
            n += 1;
        }
    }

    /// The files of screens the computer no longer has (a new size makes a new screen and drops the old one): they
    /// end now, not with the recording.
    fn close_gone(&mut self, t: Duration) -> Result<()> {
        let gone: Vec<u16> = self.files.keys().copied().filter(|s| self.screens.get(*s).is_none()).collect();
        for s in gone {
            if let Some(f) = self.files.remove(&s) {
                self.close(f, t)?;
            }
        }
        Ok(())
    }

    fn close(&mut self, mut f: Mp4, t: Duration) -> Result<()> {
        f.end(ticks(t, VIDEO_SCALE))?;
        self.bytes_done += f.bytes;
        if f.pictures > 0 {
            self.done.push(f.path.clone());
        } else {
            let _ = std::fs::remove_file(&f.path);
        }
        Ok(())
    }

    fn finish(&mut self, now: Duration) -> Saved {
        if let Some(s) = &self.saved {
            return s.clone();
        }
        if self.error.is_none()
            && let Err(e) = self.write_sound(now)
        {
            self.error = Some(format!("{e:#}"));
        }
        let mut files: Vec<_> = self.files.drain().collect();
        files.sort_by_key(|(s, _)| *s);
        for (_, f) in files {
            if let Err(e) = self.close(f, now) {
                self.error.get_or_insert(format!("{e:#}"));
            }
        }
        let saved = Saved { files: self.done.clone(), seconds: now.as_secs_f64(), bytes: self.bytes_done, error: self.error.clone() };
        log!("[record] ended: {} file(s), {:.1} s, {} bytes{}", saved.files.len(), saved.seconds, saved.bytes,
                  saved.error.as_ref().map(|e| format!(", {e}")).unwrap_or_default());
        self.saved = Some(saved.clone());
        saved
    }

    /// Writing failed (the disk full, the folder gone): the recording ends with what it has, and the app is told.
    fn fail(&mut self, e: String) {
        log!("[record] {e}");
        self.error = Some(e.clone());
        let saved = self.finish(self.started.elapsed());
        self.events.push(json!({"event": "recording", "stopped": true, "error": e, "files": saved.json()["files"].clone()}));
    }
}

fn ticks(t: Duration, scale: u64) -> u64 {
    (t.as_nanos() * u128::from(scale) / 1_000_000_000) as u64
}

// --- H.264 ---------------------------------------------------------------------------------------------------

/// The NAL units of an Annex B access unit, without their start codes.
pub fn nal_units(data: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new(); // (where the start code begins, where the unit begins)
    let mut i = 0;
    while i + 3 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            let begin = if i > 0 && data[i - 1] == 0 { i - 1 } else { i };
            starts.push((begin, i + 3));
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut units = Vec::with_capacity(starts.len());
    for (n, &(_, from)) in starts.iter().enumerate() {
        let to = starts.get(n + 1).map_or(data.len(), |&(b, _)| b);
        let mut unit = &data[from..to.max(from)];
        // Zero bytes after a unit belong to no unit (trailing_zero_8bits).
        while let [rest @ .., 0] = unit {
            unit = rest;
        }
        if !unit.is_empty() {
            units.push(unit);
        }
    }
    units
}

fn nal_type(unit: &[u8]) -> u8 {
    unit.first().map_or(0, |b| b & 0x1f)
}

/// The picture's size from its sequence parameter set (only when the screen's own size is not known).
fn sps_size(sps: &[u8]) -> Option<(u32, u32)> {
    // Emulation prevention bytes out, then the Exp-Golomb fields up to the size.
    let mut rbsp = Vec::with_capacity(sps.len());
    let mut zeros = 0;
    for &b in sps.get(1..)? {
        if zeros >= 2 && b == 3 {
            zeros = 0;
            continue;
        }
        zeros = if b == 0 { zeros + 1 } else { 0 };
        rbsp.push(b);
    }
    let mut r = Bits { data: &rbsp, at: 0 };
    let profile = r.bits(8)?;
    r.bits(16)?; // constraints, level
    r.ue()?; // seq_parameter_set_id
    let mut chroma = 1;
    if matches!(profile, 100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135) {
        chroma = r.ue()?;
        if chroma == 3 {
            r.bits(1)?;
        }
        r.ue()?;
        r.ue()?;
        r.bits(1)?;
        if r.bits(1)? == 1 {
            return None; // scaling lists: not ours
        }
    }
    r.ue()?; // log2_max_frame_num
    let poc = r.ue()?;
    if poc == 0 {
        r.ue()?;
    } else if poc == 1 {
        r.bits(1)?;
        r.se()?;
        r.se()?;
        for _ in 0..r.ue()? {
            r.se()?;
        }
    }
    r.ue()?; // max_num_ref_frames
    r.bits(1)?;
    let w_mbs = r.ue()? + 1;
    let h_units = r.ue()? + 1;
    let frame_only = r.bits(1)?;
    if frame_only == 0 {
        r.bits(1)?;
    }
    r.bits(1)?;
    let (mut w, mut h) = (w_mbs * 16, h_units * 16 * (2 - frame_only));
    if r.bits(1)? == 1 {
        let (cx, cy) = if chroma == 0 { (1, 2 - frame_only) } else { (2, 2 * (2 - frame_only)) };
        let (l, rr, t, b) = (r.ue()?, r.ue()?, r.ue()?, r.ue()?);
        w = w.checked_sub(cx * (l + rr))?;
        h = h.checked_sub(cy * (t + b))?;
    }
    Some((w, h))
}

struct Bits<'a> {
    data: &'a [u8],
    at: usize,
}

impl Bits<'_> {
    fn bits(&mut self, n: u32) -> Option<u32> {
        let mut v = 0u32;
        for _ in 0..n {
            let byte = *self.data.get(self.at / 8)?;
            v = (v << 1) | u32::from((byte >> (7 - self.at % 8)) & 1);
            self.at += 1;
        }
        Some(v)
    }

    fn ue(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while self.bits(1)? == 0 {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        Some((1u32 << zeros) - 1 + self.bits(zeros)?)
    }

    fn se(&mut self) -> Option<i32> {
        let k = self.ue()?;
        Some(if k % 2 == 1 { k.div_ceil(2) as i32 } else { -((k / 2) as i32) })
    }
}

// --- the file ------------------------------------------------------------------------------------------------

struct Sample {
    duration: u32,
    size: u32,
    flags: u32,
}

#[derive(Default)]
struct Run {
    /// Time of the first sample in it.
    start: u64,
    samples: Vec<Sample>,
    data: Vec<u8>,
}

/// One screen's MP4: track 1 its pictures, track 2 the sound (when the session has sound).
struct Mp4 {
    path: PathBuf,
    out: BufWriter<File>,
    sps: Vec<u8>,
    pps: Vec<u8>,
    audio: bool,
    sequence: u32,
    /// The newest picture waits for the next one: its length is the time until then.
    waiting: Option<(Vec<u8>, bool, u64)>,
    video: Run,
    sound: Run,
    /// The next sound sample's time.
    sound_next: Option<u64>,
    pictures: u64,
    bytes: u64,
    /// Where the file begins in the recording, in each track's units: its times count from there.
    video_origin: u64,
    sound_origin: u64,
}

impl Mp4 {
    fn create(path: &Path, w: u32, h: u32, sps: &[u8], pps: &[u8], preskip: Option<u16>, origin: Duration) -> Result<Self> {
        let file = File::create(path).with_context(|| format!("make {}", path.display()))?;
        let mut out = BufWriter::new(file);
        let head = header(w, h, sps, pps, preskip);
        out.write_all(&head)?;
        out.flush()?;
        Ok(Self {
            path: path.to_owned(),
            out,
            sps: sps.to_vec(),
            pps: pps.to_vec(),
            audio: preskip.is_some(),
            sequence: 0,
            waiting: None,
            video: Run::default(),
            sound: Run::default(),
            sound_next: None,
            pictures: 0,
            bytes: head.len() as u64,
            video_origin: ticks(origin, VIDEO_SCALE),
            sound_origin: ticks(origin, AUDIO_SCALE),
        })
    }

    fn picture(&mut self, sample: Vec<u8>, key: bool, t: u64) {
        let t = t.saturating_sub(self.video_origin);
        if let Some((data, key, at)) = self.waiting.take() {
            // Never 0 long, never backwards: a picture that came at the same moment lasts one unit.
            let t = t.max(at + 1);
            self.push_picture(data, key, at, t - at);
        }
        self.waiting = Some((sample, key, t));
    }

    fn push_picture(&mut self, data: Vec<u8>, key: bool, at: u64, duration: u64) {
        if self.video.samples.is_empty() {
            self.video.start = at;
        }
        self.video.samples.push(Sample {
            duration: duration.min(u64::from(u32::MAX)) as u32,
            size: data.len() as u32,
            flags: if key { SYNC } else { NOT_SYNC },
        });
        self.video.data.extend_from_slice(&data);
        self.pictures += 1;
    }

    fn sound(&mut self, packet: &[u8], at: u64) {
        if !self.audio || packet.is_empty() {
            return;
        }
        // Sound from before this file began is not in it.
        if (self.sound_next.is_none() && self.video.samples.is_empty() && self.waiting.is_none()) || at < self.sound_origin {
            return;
        }
        let at = at - self.sound_origin;
        if self.sound.samples.is_empty() {
            self.sound.start = at;
        }
        self.sound.samples.push(Sample { duration: AUDIO_FRAME as u32, size: packet.len() as u32, flags: SYNC });
        self.sound.data.extend_from_slice(packet);
        self.sound_next = Some(at + AUDIO_FRAME);
    }

    /// The pictures and sound gathered so far, as one fragment.
    fn fragment(&mut self) -> Result<()> {
        if self.video.samples.is_empty() && self.sound.samples.is_empty() {
            return Ok(());
        }
        self.sequence += 1;
        let video = std::mem::take(&mut self.video);
        let sound = std::mem::take(&mut self.sound);
        let (moof, offsets) = moof(self.sequence, &video, &sound);
        let mut frag = moof;
        let mdat_size = 8 + video.data.len() + sound.data.len();
        // The data offsets are counted from the start of the `moof`.
        let moof_len = frag.len() as u32;
        for (at, before) in offsets {
            let v = moof_len + 8 + before;
            frag[at..at + 4].copy_from_slice(&v.to_be_bytes());
        }
        frag.extend_from_slice(&(mdat_size as u32).to_be_bytes());
        frag.extend_from_slice(b"mdat");
        self.out.write_all(&frag)?;
        self.out.write_all(&video.data)?;
        self.out.write_all(&sound.data)?;
        self.out.flush()?;
        self.bytes += (frag.len() + video.data.len() + sound.data.len()) as u64;
        Ok(())
    }

    /// The last picture (shown until `t`, at least a frame's time) and the last fragment.
    fn end(&mut self, t: u64) -> Result<()> {
        let t = t.saturating_sub(self.video_origin);
        if let Some((data, key, at)) = self.waiting.take() {
            let least = ticks(LAST_PICTURE, VIDEO_SCALE);
            self.push_picture(data, key, at, t.saturating_sub(at).max(least));
        }
        self.fragment()?;
        self.out.flush()?;
        Ok(())
    }
}

/// A box: its size, its kind, what `f` writes.
fn bx(out: &mut Vec<u8>, kind: &[u8; 4], f: impl FnOnce(&mut Vec<u8>)) {
    let start = out.len();
    out.extend_from_slice(&[0, 0, 0, 0]);
    out.extend_from_slice(kind);
    f(out);
    let size = (out.len() - start) as u32;
    out[start..start + 4].copy_from_slice(&size.to_be_bytes());
}

/// A full box: with its version and flags.
fn full(out: &mut Vec<u8>, kind: &[u8; 4], version: u8, flags: u32, f: impl FnOnce(&mut Vec<u8>)) {
    bx(out, kind, |o| {
        o.push(version);
        o.extend_from_slice(&flags.to_be_bytes()[1..]);
        f(o);
    });
}

fn u16b(o: &mut Vec<u8>, v: u16) {
    o.extend_from_slice(&v.to_be_bytes());
}

fn u32b(o: &mut Vec<u8>, v: u32) {
    o.extend_from_slice(&v.to_be_bytes());
}

fn zeros(o: &mut Vec<u8>, n: usize) {
    o.resize(o.len() + n, 0);
}

const MATRIX: [u32; 9] = [0x0001_0000, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000];

fn matrix(o: &mut Vec<u8>) {
    for v in MATRIX {
        u32b(o, v);
    }
}

/// `ftyp` and `moov`: the file's tracks, no samples (they come in the fragments).
fn header(w: u32, h: u32, sps: &[u8], pps: &[u8], preskip: Option<u16>) -> Vec<u8> {
    let mut o = Vec::with_capacity(1024);
    bx(&mut o, b"ftyp", |o| {
        o.extend_from_slice(b"isom");
        u32b(o, 0x200);
        for b in [b"isom", b"iso6", b"iso2", b"avc1", b"mp41"] {
            o.extend_from_slice(b);
        }
    });
    bx(&mut o, b"moov", |o| {
        full(o, b"mvhd", 0, 0, |o| {
            zeros(o, 8); // created, modified
            u32b(o, 1000);
            u32b(o, 0); // duration: in the fragments
            u32b(o, 0x0001_0000);
            u16b(o, 0x0100);
            zeros(o, 10);
            matrix(o);
            zeros(o, 24);
            u32b(o, if preskip.is_some() { 3 } else { 2 });
        });
        // The pictures.
        bx(o, b"trak", |o| {
            tkhd(o, 1, false, w, h);
            bx(o, b"mdia", |o| {
                mdhd(o, VIDEO_SCALE as u32);
                hdlr(o, b"vide", "Portlight screen");
                bx(o, b"minf", |o| {
                    full(o, b"vmhd", 0, 1, |o| zeros(o, 8));
                    dinf(o);
                    stbl(o, |o| {
                        bx(o, b"avc1", |o| {
                            zeros(o, 6);
                            u16b(o, 1); // data reference
                            zeros(o, 16);
                            u16b(o, w as u16);
                            u16b(o, h as u16);
                            u32b(o, 0x0048_0000);
                            u32b(o, 0x0048_0000);
                            u32b(o, 0);
                            u16b(o, 1); // one picture a sample
                            let mut name = [0u8; 32];
                            let n = b"Portlight";
                            name[0] = n.len() as u8;
                            name[1..=n.len()].copy_from_slice(n);
                            o.extend_from_slice(&name);
                            u16b(o, 0x0018);
                            u16b(o, 0xffff);
                            bx(o, b"avcC", |o| {
                                o.push(1);
                                o.extend_from_slice(&[sps.get(1).copied().unwrap_or(66), sps.get(2).copied().unwrap_or(0),
                                                      sps.get(3).copied().unwrap_or(40)]);
                                o.push(0xff); // 4-byte lengths
                                o.push(0xe1); // one SPS
                                u16b(o, sps.len() as u16);
                                o.extend_from_slice(sps);
                                o.push(1); // one PPS
                                u16b(o, pps.len() as u16);
                                o.extend_from_slice(pps);
                            });
                        });
                    });
                });
            });
        });
        // The sound.
        if let Some(preskip) = preskip {
            bx(o, b"trak", |o| {
                tkhd(o, 2, true, 0, 0);
                bx(o, b"mdia", |o| {
                    mdhd(o, AUDIO_SCALE as u32);
                    hdlr(o, b"soun", "Portlight sound");
                    bx(o, b"minf", |o| {
                        full(o, b"smhd", 0, 0, |o| zeros(o, 4));
                        dinf(o);
                        stbl(o, |o| {
                            bx(o, b"Opus", |o| {
                                zeros(o, 6);
                                u16b(o, 1);
                                zeros(o, 8);
                                u16b(o, 2); // channels
                                u16b(o, 16);
                                zeros(o, 4);
                                u32b(o, (AUDIO_SCALE as u32) << 16);
                                bx(o, b"dOps", |o| {
                                    o.push(0); // version
                                    o.push(2); // channels
                                    u16b(o, preskip);
                                    u32b(o, AUDIO_SCALE as u32);
                                    u16b(o, 0); // gain
                                    o.push(0); // mapping family: mono or stereo
                                });
                            });
                        });
                    });
                });
            });
        }
        bx(o, b"mvex", |o| {
            for track in 1..=if preskip.is_some() { 2 } else { 1 } {
                full(o, b"trex", 0, 0, |o| {
                    u32b(o, track);
                    u32b(o, 1);
                    zeros(o, 12);
                });
            }
        });
    });
    o
}

fn tkhd(o: &mut Vec<u8>, id: u32, sound: bool, w: u32, h: u32) {
    full(o, b"tkhd", 0, 3, |o| {
        zeros(o, 8);
        u32b(o, id);
        zeros(o, 4);
        u32b(o, 0); // duration
        zeros(o, 8);
        u16b(o, 0); // layer
        u16b(o, 0); // alternate group
        u16b(o, if sound { 0x0100 } else { 0 });
        zeros(o, 2);
        matrix(o);
        u32b(o, w << 16);
        u32b(o, h << 16);
    });
}

fn mdhd(o: &mut Vec<u8>, scale: u32) {
    full(o, b"mdhd", 0, 0, |o| {
        zeros(o, 8);
        u32b(o, scale);
        u32b(o, 0);
        u16b(o, 0x55c4); // "und"
        u16b(o, 0);
    });
}

fn hdlr(o: &mut Vec<u8>, kind: &[u8; 4], name: &str) {
    full(o, b"hdlr", 0, 0, |o| {
        u32b(o, 0);
        o.extend_from_slice(kind);
        zeros(o, 12);
        o.extend_from_slice(name.as_bytes());
        o.push(0);
    });
}

fn dinf(o: &mut Vec<u8>) {
    bx(o, b"dinf", |o| {
        full(o, b"dref", 0, 0, |o| {
            u32b(o, 1);
            full(o, b"url ", 0, 1, |_| {});
        });
    });
}

fn stbl(o: &mut Vec<u8>, entry: impl FnOnce(&mut Vec<u8>)) {
    bx(o, b"stbl", |o| {
        full(o, b"stsd", 0, 0, |o| {
            u32b(o, 1);
            entry(o);
        });
        full(o, b"stts", 0, 0, |o| u32b(o, 0));
        full(o, b"stsc", 0, 0, |o| u32b(o, 0));
        full(o, b"stsz", 0, 0, |o| zeros(o, 8));
        full(o, b"stco", 0, 0, |o| u32b(o, 0));
    });
}

/// A fragment's `moof`, and where its data offsets go: (position in it, bytes of data before that track's).
fn moof(sequence: u32, video: &Run, sound: &Run) -> (Vec<u8>, Vec<(usize, u32)>) {
    let mut o = Vec::with_capacity(64 + 12 * (video.samples.len() + sound.samples.len()));
    let mut offsets = Vec::new();
    bx(&mut o, b"moof", |o| {
        full(o, b"mfhd", 0, 0, |o| u32b(o, sequence));
        let mut before = 0u32;
        for (track, run) in [(1u32, video), (2, sound)] {
            if run.samples.is_empty() {
                continue;
            }
            bx(o, b"traf", |o| {
                full(o, b"tfhd", 0, 0x02_0000, |o| u32b(o, track)); // the data is counted from the moof
                full(o, b"tfdt", 1, 0, |o| o.extend_from_slice(&run.start.to_be_bytes()));
                // data offset, and each sample's duration, size and flags
                full(o, b"trun", 0, 0x0701, |o| {
                    u32b(o, run.samples.len() as u32);
                    offsets.push((o.len(), before));
                    u32b(o, 0);
                    for s in &run.samples {
                        u32b(o, s.duration);
                        u32b(o, s.size);
                        u32b(o, s.flags);
                    }
                });
            });
            before += run.data.len() as u32;
        }
    });
    (o, offsets)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::screens::Place;

    /// Real H.264 from OpenH264 (as the agent makes it): `n` pictures of `w`×`h`, the first a key frame.
    fn h264(w: usize, h: usize, n: usize) -> Vec<Vec<u8>> {
        use openh264::OpenH264API;
        use openh264::encoder::{Encoder, EncoderConfig};
        use openh264::formats::{RgbSliceU8, YUVBuffer};
        let mut enc = Encoder::with_api_config(OpenH264API::from_source(), EncoderConfig::new()).unwrap();
        (0..n)
            .map(|i| {
                let rgb: Vec<u8> = (0..w * h).flat_map(|p| [((p + i * 7) % 256) as u8, (i * 20 % 256) as u8, 90]).collect();
                let yuv = YUVBuffer::from_rgb8_source(RgbSliceU8::new(&rgb, (w, h)));
                enc.encode(&yuv).unwrap().to_vec()
            })
            .collect()
    }

    /// The boxes at the top of a file: (kind, size).
    fn top_boxes(data: &[u8]) -> Vec<(String, usize)> {
        let mut out = Vec::new();
        let mut at = 0;
        while at + 8 <= data.len() {
            let size = u32::from_be_bytes(data[at..at + 4].try_into().unwrap()) as usize;
            out.push((String::from_utf8_lossy(&data[at + 4..at + 8]).into_owned(), size));
            assert!(size >= 8, "a box of {size} bytes at {at}");
            at += size;
        }
        assert_eq!(at, data.len(), "the boxes fill the file exactly");
        out
    }

    #[test]
    fn units_of_an_access_unit() {
        let au = [0, 0, 0, 1, 0x67, 1, 2, 0, 0, 1, 0x68, 3, 0, 0, 0, 1, 0x65, 9, 9, 0];
        let u = nal_units(&au);
        assert_eq!(u, vec![&[0x67, 1, 2][..], &[0x68, 3][..], &[0x65, 9, 9][..]]);
        assert!(nal_units(&[]).is_empty());
    }

    #[test]
    fn the_size_comes_from_the_parameter_set() {
        let pictures = h264(320, 180, 1);
        let units = nal_units(&pictures[0]);
        let sps = units.iter().find(|u| nal_type(u) == 7).expect("an SPS in a key frame");
        assert_eq!(sps_size(sps), Some((320, 180)));
    }

    /// A screen recorded with its sound: a file of whole boxes, header then fragments, every picture in it, and
    /// the parameter sets only in the header.
    #[test]
    fn a_recording_is_a_whole_fragmented_mp4() {
        let dir = std::env::temp_dir().join(format!("pl-record-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let screens = Arc::new(Screens::default());
        screens.get_or_add(Place { surface: 7, x: 0, y: 0, width: 320, height: 180, mapped: true });
        let events = Arc::new(Events::default());
        let r = Recorder::start(&dir, "test computer 2026-11-26 22.30", screens, Arc::clone(&events), true).unwrap();
        let pictures = h264(320, 180, 40);
        // A P picture before any key frame: no file for it yet.
        r.video(7, &pictures[1]);
        let tone: Vec<i16> = (0..pl_audio::FRAME * 2).map(|i| ((i as f64 * 0.05).sin() * 6000.0) as i16).collect();
        for (n, p) in pictures.iter().enumerate() {
            r.video(7, p);
            r.sound(&tone);
            r.mic(&tone[..pl_audio::FRAME]);
            std::thread::sleep(Duration::from_millis(if n == 20 { 2100 } else { 20 }));
        }
        let saved = r.stop();
        assert!(saved.error.is_none(), "{:?}", saved.error);
        assert_eq!(saved.files.len(), 1);
        let file = &saved.files[0];
        assert!(file.ends_with("test computer 2026-11-26 22.30.mp4"), "{}", file.display());
        let data = std::fs::read(file).unwrap();
        let kinds: Vec<_> = top_boxes(&data).into_iter().map(|(k, _)| k).collect();
        assert_eq!(&kinds[..2], &["ftyp", "moov"]);
        assert!(kinds.iter().filter(|k| *k == "moof").count() >= 2, "at least two fragments: {kinds:?}");
        assert_eq!(kinds.iter().filter(|k| *k == "moof").count(), kinds.iter().filter(|k| *k == "mdat").count());
        assert!(data.windows(4).any(|w| w == b"avcC") && data.windows(4).any(|w| w == b"dOps"));
        assert_eq!(saved.bytes, data.len() as u64);
        if let Some(keep) = std::env::var_os("PL_RECORD_TEST_OUT") {
            std::fs::copy(file, keep).unwrap();
        }
        // A second stop says the same.
        assert_eq!(r.stop().files, saved.files);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Two screens: a file each, named by their order; a recording with no whole picture leaves nothing.
    #[test]
    fn two_screens_two_files_and_none_without_pictures() {
        let dir = std::env::temp_dir().join(format!("pl-record-test2-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let screens = Arc::new(Screens::default());
        screens.get_or_add(Place { surface: 1, x: 320, y: 0, width: 160, height: 96, mapped: true });
        screens.get_or_add(Place { surface: 2, x: 0, y: 0, width: 160, height: 96, mapped: true });
        let r = Recorder::start(&dir, "pc", Arc::clone(&screens), Arc::new(Events::default()), false).unwrap();
        let pictures = h264(160, 96, 3);
        for p in &pictures {
            r.video(1, p);
            r.video(2, p);
        }
        let saved = r.stop();
        let names: Vec<_> = saved.files.iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
        assert_eq!(names, vec!["pc screen 2.mp4", "pc screen 1.mp4"], "surface 1 is right of surface 2");
        let data = std::fs::read(&saved.files[0]).unwrap();
        assert!(!data.windows(4).any(|w| w == b"dOps"), "no sound track without sound");

        let none = Recorder::start(&dir, "empty", screens, Arc::new(Events::default()), true).unwrap();
        none.video(1, &pictures[1]); // never a key frame
        assert!(none.stop().files.is_empty());
        assert!(!dir.join("empty.mp4").exists());
        // The same name again: a new file beside the old, never over it.
        for want in ["pc.mp4", "pc (1).mp4"] {
            let again = Recorder::start(&dir, "pc", Arc::new(Screens::default()), Arc::new(Events::default()), false).unwrap();
            again.video(9, &pictures[0]);
            assert!(again.stop().files[0].ends_with(want), "{want}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The first `tfdt` of `track` in a file: where its first fragment starts.
    fn first_tfdt(data: &[u8], track: u32) -> Option<u64> {
        let mut at = 0;
        while let Some(i) = data[at..].windows(4).position(|w| w == b"tfhd") {
            let tfhd = at + i;
            let id = u32::from_be_bytes(data[tfhd + 8..tfhd + 12].try_into().unwrap());
            let tfdt = tfhd + 12 + 4; // the tfdt box's kind, right after tfhd (16 bytes)
            if id == track && &data[tfdt..tfdt + 4] == b"tfdt" {
                return Some(u64::from_be_bytes(data[tfdt + 8..tfdt + 16].try_into().unwrap()));
            }
            at = tfhd + 4;
        }
        None
    }

    /// A new size (29/11/2026, VM 301 during a recording): the computer makes a new screen and drops the old one.
    /// The old file ends there (no more sound in it), and the new one counts from 0, not from the recording's start.
    #[test]
    fn a_new_size_ends_the_old_file_and_the_new_one_starts_at_zero() {
        let dir = std::env::temp_dir().join(format!("pl-record-test3-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let screens = Arc::new(Screens::default());
        screens.get_or_add(Place { surface: 1, x: 0, y: 0, width: 320, height: 180, mapped: true });
        let r = Recorder::start(&dir, "pc", Arc::clone(&screens), Arc::new(Events::default()), true).unwrap();
        let tone: Vec<i16> = (0..pl_audio::FRAME * 2).map(|i| ((i as f64 * 0.05).sin() * 6000.0) as i16).collect();
        let big = h264(320, 180, 3);
        for p in &big {
            r.video(1, p);
            r.sound(&tone);
            std::thread::sleep(Duration::from_millis(400));
        }
        // The new size: surface 2 comes, surface 1 goes.
        screens.get_or_add(Place { surface: 2, x: 0, y: 0, width: 160, height: 96, mapped: true });
        screens.remove(1);
        let small = h264(160, 96, 3);
        r.video(2, &small[0]);
        {
            let i = r.inner.lock().unwrap();
            assert!(!i.files.contains_key(&1), "the old screen's file is closed when it goes");
            assert_eq!(i.done.len(), 1);
        }
        for p in &small[1..] {
            r.video(2, p);
            r.sound(&tone);
            std::thread::sleep(Duration::from_millis(400));
        }
        let saved = r.stop();
        let names: Vec<_> = saved.files.iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
        assert_eq!(names, vec!["pc.mp4", "pc (1).mp4"]);
        let new = std::fs::read(&saved.files[1]).unwrap();
        let start = first_tfdt(&new, 1).expect("the new file's pictures");
        assert!(start < VIDEO_SCALE / 10, "the new file's first picture at {start} (90 kHz), not at the recording's ~1.2 s");
        if let Some(sound) = first_tfdt(&new, 2) {
            assert!(sound < AUDIO_SCALE / 5, "the new file's sound at {sound} (48 kHz)");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
