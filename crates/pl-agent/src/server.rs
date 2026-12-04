//! The agent's RDP side that is the same on every system (M7 took it out of the Linux code): ironrdp-server
//! with EGFX, one surface and one H.264 encoder per screen, the pointer, the viewer's input on a thread of its
//! own, the TLS identity, the "who are you" answer, and the loop that takes connections (a newer viewer
//! takes the place of the current one at once).
//!
//! Each system gives its screens, their pictures (`Pipeline::send`), and what to do with keys and the mouse
//! (`Inject`).

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use ironrdp_egfx::pdu::{Avc420Region, CapabilitiesAdvertisePdu, CapabilitySet};
use ironrdp_egfx::server::{GraphicsPipelineHandler, GraphicsPipelineServer};
use ironrdp_pdu::gcc::{Monitor, MonitorFlags};
use ironrdp_server::{
    DesktopSize, DisplayUpdate, EgfxServerMessage, GfxDvcBridge, GfxServerFactory, GfxServerHandle, KeyboardEvent,
    MouseEvent, RdpServer, RdpServerDisplay, RdpServerDisplayUpdates, RdpServerInputHandler, ServerEvent,
    ServerEventSender, TlsIdentityCtx,
};
use tokio::sync::mpsc::UnboundedSender;

use crate::encoder::H264;
use crate::frame::Frame;

/// The viewer's last absolute mouse position and when (to tell its own moves from others').
pub type LastInput = Option<((i32, i32), Instant)>;

/// What a connection shares with the picture loop and the input thread.
#[derive(Default)]
pub struct Shared {
    pub ready: AtomicBool,
    /// Bumps on every new EGFX channel (a new viewer).
    pub generation: AtomicU64,
    pub sender: Mutex<Option<UnboundedSender<ServerEvent>>>,
    pub handle: Mutex<Option<GfxServerHandle>>,
    pub desktop: Mutex<(u32, u32)>,
    /// Display updates of the current connection (the pointer; pictures go through EGFX).
    pub updates: Mutex<Option<UnboundedSender<DisplayUpdate>>>,
    pub last_input: Mutex<LastInput>,
    /// When the viewer last pressed a key or used the mouse (any of it): the picture loop looks at the
    /// screens at the full rate while that is recent.
    pub touched: Mutex<Option<Instant>>,
    /// The screens as the "who are you" answer gives them.
    pub monitors: Mutex<Vec<pl_proto::Monitor>>,
    /// Set while the viewer does not show the pictures (RDP Suppress Output: the Android app in the
    /// background); IronRDP sets and clears it. No pictures go meanwhile, and whole ones when it clears.
    pub suppressed: Arc<AtomicBool>,
    /// The viewer records the screens (M14), until then: the app says so again every 10 s while it does.
    pub recording_until: Mutex<Option<Instant>>,
    /// The pointer as it is now, for a recording (its own plane on Linux, DXGI's shape on Windows): drawn into
    /// the pictures while the viewer records.
    pub cursor: Mutex<Option<Arc<CursorPic>>>,
    /// How much smaller the viewer sees the screens (`Fit`): the pointer goes back the other way.
    pub fit: Mutex<Fit>,
}

/// The largest screen OpenH264 encodes: 3840×2160 lying, 2160×3840 standing (measured 28/11/2026: «Encoder max
/// resolution 3840x2160 horizontal or 2160x3840 vertical»; 5120×1440 and 5120×2880 were refused, and the viewer
/// got no picture at all). `PORTLIGHT_MAX_SCREEN=1280x720` lowers it, for tests on ordinary screens.
pub fn max_screen() -> (u32, u32) {
    static MAX: std::sync::OnceLock<(u32, u32)> = std::sync::OnceLock::new();
    *MAX.get_or_init(|| {
        std::env::var("PORTLIGHT_MAX_SCREEN")
            .ok()
            .and_then(|v| {
                let (w, h) = v.trim().split_once(['x', 'X'])?;
                Some((w.trim().parse().ok()?, h.trim().parse().ok()?))
            })
            .filter(|&(w, h): &(u32, u32)| (64..=3840).contains(&w) && (64..=2160).contains(&h) && w >= h)
            .unwrap_or((3840, 2160))
    })
}

/// How the viewer sees the screens: as they are, or all of them smaller by one factor when one is larger than
/// the encoder takes (a 5120×1440 screen goes as 3840×1080, a screen beside it by the same factor, so they keep
/// their places). Pictures are made smaller before they are encoded, and the viewer's pointer goes back up.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Fit(pub f64);

impl Default for Fit {
    fn default() -> Self {
        Self(1.0)
    }
}

impl Fit {
    pub fn of(places: &[Place], max: (u32, u32)) -> Self {
        Self(places.iter().fold(1.0_f64, |f, p| {
            let (mw, mh) = if p.height > p.width { (max.1, max.0) } else { max };
            f.min(f64::from(mw) / f64::from(p.width.max(1))).min(f64::from(mh) / f64::from(p.height.max(1)))
        }))
    }

    pub fn smaller(self) -> bool {
        self.0 < 1.0
    }

    /// The screens as the viewer gets them (even sizes, as H.264's 4:2:0 wants, and never over the limit).
    pub fn shown(self, places: &[Place]) -> Vec<Place> {
        if !self.smaller() {
            return places.to_vec();
        }
        let f = self.0;
        places
            .iter()
            .map(|p| Place {
                x: (f64::from(p.x) * f).round() as i32,
                y: (f64::from(p.y) * f).round() as i32,
                width: (((f64::from(p.width) * f) as u32) & !1).max(2),
                height: (((f64::from(p.height) * f) as u32) & !1).max(2),
                primary: p.primary,
            })
            .collect()
    }

    /// A point the viewer gave, on the real desktop.
    pub fn to_real(self, x: u16, y: u16) -> (u16, u16) {
        if !self.smaller() {
            return (x, y);
        }
        let up = |v: u16| (f64::from(v) / self.0).round().min(f64::from(u16::MAX)) as u16;
        (up(x), up(y))
    }

    /// A point on the real desktop, as the viewer sees it.
    pub fn to_shown(self, x: u16, y: u16) -> (u16, u16) {
        if !self.smaller() {
            return (x, y);
        }
        let down = |v: u16| (f64::from(v) * self.0).round() as u16;
        (down(x), down(y))
    }
}

/// The desktop as the viewer gets it.
pub fn shown_desktop(places: &[Place]) -> (u32, u32) {
    desktop_size(&Fit::of(places, max_screen()).shown(places))
}

/// How long the agent keeps helping a recording after the app last said it records (M14).
pub const RECORDING_LEASE: Duration = Duration::from_secs(30);
/// While recording: a whole picture this often (a player can start anywhere within this much)...
const RECORD_KEY_EVERY: Duration = Duration::from_secs(4);
/// ...and a picture at least this often, a still screen too (a frame to show at any moment).
const RECORD_STILL_EVERY: Duration = Duration::from_secs(1);

/// The pointer's picture where it is on the desktop, as a recording draws it.
#[derive(Debug, Clone, PartialEq)]
pub struct CursorPic {
    /// The picture's top-left corner, in desktop coordinates.
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    /// B, G, R, A, rows top-down.
    pub bgra: Vec<u8>,
    /// The colours are already multiplied by alpha (Linux's cursor plane); else straight (Windows).
    pub premultiplied: bool,
    /// Bumps whenever the picture or its place changes.
    pub seq: u64,
}

impl Shared {
    /// The app records (M14): the agent helps until `RECORDING_LEASE` after the last word, or until "off". (Windows:
    /// the helper in the screen's session reads the service's file instead.)
    #[cfg_attr(windows, allow(dead_code))]
    pub fn set_recording(&self, on: bool) {
        *self.recording_until.lock().unwrap() = on.then(|| Instant::now() + RECORDING_LEASE);
    }

    pub fn recording(&self) -> bool {
        self.recording_until.lock().unwrap().is_some_and(|until| Instant::now() < until)
    }

    /// The pointer now (None: it does not show): a new `seq` only when it changed.
    pub fn set_cursor(&self, cursor: Option<(i32, i32, u32, u32, Vec<u8>, bool)>) {
        let mut slot = self.cursor.lock().unwrap();
        let Some((x, y, width, height, bgra, premultiplied)) = cursor else {
            *slot = None;
            return;
        };
        if let Some(c) = slot.as_ref()
            && c.x == x && c.y == y && c.width == width && c.height == height && c.bgra == bgra
        {
            return;
        }
        let seq = slot.as_ref().map_or(1, |c| c.seq + 1);
        *slot = Some(Arc::new(CursorPic { x, y, width, height, bgra, premultiplied, seq }));
    }

    /// The pointer's updates for the current viewer.
    pub fn send_updates(&self, updates: Vec<DisplayUpdate>) {
        if updates.is_empty() {
            return;
        }
        let fit = *self.fit.lock().unwrap();
        if let Some(tx) = self.updates.lock().unwrap().as_ref() {
            for u in updates {
                let u = match u {
                    DisplayUpdate::PointerPosition(p) if fit.smaller() => {
                        let (x, y) = fit.to_shown(p.x, p.y);
                        DisplayUpdate::PointerPosition(ironrdp_pdu::pointer::PointerPositionAttribute { x, y })
                    }
                    other => other,
                };
                let _ = tx.send(u);
            }
        }
    }
}

// --- EGFX glue ------------------------------------------------------------------------------------------

struct Handler {
    shared: Arc<Shared>,
}

impl GraphicsPipelineHandler for Handler {
    fn capabilities_advertise(&mut self, _pdu: &CapabilitiesAdvertisePdu) {}

    fn on_ready(&mut self, negotiated: &CapabilitySet) {
        eprintln!("[rdp] viewer ready ({negotiated:?})");
        self.shared.ready.store(true, Ordering::SeqCst);
    }

    fn on_close(&mut self) {
        eprintln!("[rdp] viewer gone");
        self.shared.ready.store(false, Ordering::SeqCst);
    }
}

pub struct Factory {
    pub shared: Arc<Shared>,
}

impl ServerEventSender for Factory {
    fn set_sender(&mut self, sender: UnboundedSender<ServerEvent>) {
        *self.shared.sender.lock().unwrap() = Some(sender);
    }
}

impl GfxServerFactory for Factory {
    fn build_gfx_handler(&self) -> Box<dyn GraphicsPipelineHandler> {
        Box::new(Handler { shared: Arc::clone(&self.shared) })
    }

    fn build_server_with_handle(&self) -> Option<(GfxDvcBridge, GfxServerHandle)> {
        let (w, h) = *self.shared.desktop.lock().unwrap();
        let mut server = GraphicsPipelineServer::new(self.build_gfx_handler());
        server.set_output_dimensions(w as u16, h as u16);
        let handle: GfxServerHandle = Arc::new(Mutex::new(server));
        *self.shared.handle.lock().unwrap() = Some(Arc::clone(&handle));
        self.shared.ready.store(false, Ordering::SeqCst);
        self.shared.generation.fetch_add(1, Ordering::SeqCst);
        Some((GfxDvcBridge::new(Arc::clone(&handle)), handle))
    }
}

pub fn flush(gfx: &mut GraphicsPipelineServer, sender: &UnboundedSender<ServerEvent>) -> Result<()> {
    let Some(channel_id) = gfx.channel_id() else { return Ok(()) };
    let msgs = gfx.drain_output();
    if msgs.is_empty() {
        return Ok(());
    }
    let svc = ironrdp_dvc::encode_dvc_messages(channel_id, msgs, ironrdp_svc::ChannelFlags::SHOW_PROTOCOL)
        .map_err(|e| anyhow::anyhow!("encode DVC: {e}"))?;
    // A closed queue means the connection just ended (each connection has its own server and queue, see
    // `serve`): nothing to send to, not an error.
    let _ = sender.send(ServerEvent::Egfx(EgfxServerMessage::SendMessages { messages: svc }));
    Ok(())
}

// --- display and input handlers -------------------------------------------------------------------------

pub struct Display {
    pub shared: Arc<Shared>,
}

/// Pointer updates for one connection. Pictures go through EGFX, so the bitmap path only carries the pointer.
struct Updates(tokio::sync::mpsc::UnboundedReceiver<DisplayUpdate>);

#[async_trait::async_trait]
impl RdpServerDisplayUpdates for Updates {
    async fn next_update(&mut self) -> Result<Option<DisplayUpdate>> {
        // recv() is cancel safe, as ironrdp-server requires.
        Ok(self.0.recv().await)
    }
}

#[async_trait::async_trait]
impl RdpServerDisplay for Display {
    async fn size(&mut self) -> DesktopSize {
        let (w, h) = *self.shared.desktop.lock().unwrap();
        DesktopSize { width: w as u16, height: h as u16 }
    }

    async fn updates(&mut self) -> Result<Box<dyn RdpServerDisplayUpdates>> {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        *self.shared.updates.lock().unwrap() = Some(tx);
        Ok(Box::new(Updates(rx)))
    }
}

/// What a system does with the viewer's keys and mouse (in the order they come, on one thread).
pub trait Inject: Send + 'static {
    fn key(&mut self, event: KeyboardEvent);
    fn mouse(&mut self, event: MouseEvent);
}

enum InputEvent {
    Key(KeyboardEvent),
    Mouse(MouseEvent),
}

/// The viewer's keys and mouse. ironrdp-server calls this inside its own task, which must never wait: the
/// events go to a thread of their own, which injects them in order.
pub struct InputHandler {
    events: std::sync::mpsc::Sender<InputEvent>,
}

impl InputHandler {
    /// `inject` is shared by the connections (one at a time): the thread of an old connection ends with it.
    pub fn start(inject: Arc<Mutex<Box<dyn Inject>>>, shared: Arc<Shared>) -> Self {
        let (events, rx) = std::sync::mpsc::channel::<InputEvent>();
        std::thread::Builder::new()
            .name("input".into())
            .spawn(move || {
                for event in rx {
                    *shared.touched.lock().unwrap() = Some(Instant::now());
                    match event {
                        InputEvent::Key(e) => inject.lock().unwrap().key(e),
                        InputEvent::Mouse(e) => {
                            // A point on the desktop the viewer sees, on the real one (`Fit`).
                            let e = match e {
                                MouseEvent::Move { x, y } => {
                                    let (x, y) = shared.fit.lock().unwrap().to_real(x, y);
                                    *shared.last_input.lock().unwrap() = Some(((i32::from(x), i32::from(y)), Instant::now()));
                                    MouseEvent::Move { x, y }
                                }
                                other => other,
                            };
                            inject.lock().unwrap().mouse(e);
                        }
                    }
                }
            })
            .expect("input thread");
        Self { events }
    }
}

impl RdpServerInputHandler for InputHandler {
    fn keyboard(&mut self, event: KeyboardEvent) {
        let _ = self.events.send(InputEvent::Key(event));
    }

    fn mouse(&mut self, event: MouseEvent) {
        let _ = self.events.send(InputEvent::Mouse(event));
    }
}

// --- the pictures ---------------------------------------------------------------------------------------

/// A screen's place on the remote desktop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Place {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub primary: bool,
}

/// The bounding box of the screens (all at x, y ≥ 0).
pub fn desktop_size(places: &[Place]) -> (u32, u32) {
    places.iter().fold((0, 0), |(w, h), p| {
        (w.max((p.x.max(0) as u32) + p.width), h.max((p.y.max(0) as u32) + p.height))
    })
}

fn monitors_for(places: &[Place]) -> Vec<Monitor> {
    let primary = places.iter().position(|s| s.primary).unwrap_or(0);
    places
        .iter()
        .enumerate()
        .map(|(i, s)| Monitor {
            left: s.x,
            top: s.y,
            right: s.x + s.width as i32 - 1,
            bottom: s.y + s.height as i32 - 1,
            flags: if i == primary { MonitorFlags::PRIMARY } else { MonitorFlags::empty() },
        })
        .collect()
}

/// The screens as the "who are you" answer gives them.
pub fn info_monitors(places: &[Place]) -> Vec<pl_proto::Monitor> {
    // As the viewer gets them (`Fit`): Claude's clicks and the app's card match the pictures.
    Fit::of(places, max_screen())
        .shown(places)
        .iter()
        .enumerate()
        .map(|(i, s)| pl_proto::Monitor { id: i as u32, x: s.x, y: s.y, width: s.width, height: s.height, primary: s.primary })
        .collect()
}

struct Stream {
    place: Place,
    /// Its place as the viewer gets it (smaller than `place` when the screen is larger than the encoder takes).
    shown: Place,
    surface: u16,
    encoder: H264,
    last: Option<Vec<u8>>,
    /// When its last picture went, and its last whole one (M14: while recording, the agent sends them regularly).
    sent_at: Instant,
    key_at: Instant,
    /// The pointer drawn into its last picture (place and `seq`), while recording.
    cursor_drawn: Option<(i32, i32, u64)>,
}

/// From pictures to the viewer: a surface and an encoder per screen, made again for each new viewer and
/// whenever the screens change.
pub struct Pipeline {
    fps: u32,
    bitrate_mbps: u32,
    streams: Vec<Stream>,
    seen_generation: u64,
    /// The viewer hid the pictures (`Shared::suppressed`) and has not shown them again yet.
    held: bool,
    stats: (Instant, u32, usize, f64), // since, frames, bytes, encode ms
}

impl Pipeline {
    pub fn new(fps: u32, bitrate_mbps: u32) -> Self {
        Self { fps, bitrate_mbps, streams: Vec::new(), seen_generation: 0, held: false, stats: (Instant::now(), 0, 0, 0.0) }
    }

    /// Ready to send pictures of `places`: true when a viewer is there, with one surface per screen (made
    /// again for a new viewer or new screens; `on_new` hears when).
    pub fn sync(&mut self, shared: &Shared, places: &[Place], on_new: impl FnOnce()) -> Result<bool> {
        let fit = Fit::of(places, max_screen());
        let shown = fit.shown(places);
        let desk = desktop_size(&shown);
        if *shared.desktop.lock().unwrap() != desk || *shared.fit.lock().unwrap() != fit {
            *shared.desktop.lock().unwrap() = desk;
            *shared.fit.lock().unwrap() = fit;
            self.streams.clear();
            if fit.smaller() {
                eprintln!("[rdp] a screen is larger than the encoder takes ({}x{} at most): the viewer gets them at {:.3} ({}x{})",
                          max_screen().0, max_screen().1, fit.0, desk.0, desk.1);
            }
        }
        if !shared.ready.load(Ordering::SeqCst) {
            self.streams.clear();
            return Ok(false);
        }
        let Some(handle) = shared.handle.lock().unwrap().clone() else { return Ok(false) };
        let Some(sender) = shared.sender.lock().unwrap().clone() else { return Ok(false) };
        let generation = shared.generation.load(Ordering::SeqCst);
        let changed = self.streams.len() != places.len() || self.streams.iter().zip(places).any(|(s, p)| s.place != *p);
        let mut new = false;
        if generation != self.seen_generation || changed {
            // The same viewer, other screens (one changed its size: a console at boot, M11): its old surfaces go.
            let same_viewer = generation == self.seen_generation;
            self.seen_generation = generation;
            self.streams.clear();
            new = true;
            let mut gfx = handle.lock().unwrap();
            if places.len() > 1 {
                gfx.resize_with_monitors(desk.0 as u16, desk.1 as u16, monitors_for(&shown));
            } else if same_viewer {
                // A new surface alone left the old one in place: the app saw two screens, one on the other.
                gfx.resize(desk.0 as u16, desk.1 as u16);
            }
            for (p, s) in places.iter().zip(&shown) {
                let id = gfx.create_surface(s.width as u16, s.height as u16).context("create surface")?;
                gfx.map_surface_to_output(id, s.x.max(0) as u32, s.y.max(0) as u32);
                let mut encoder = H264::new(s.width, s.height, self.fps as f32, self.bitrate_mbps * 1_000_000)?;
                encoder.force_key_frame();
                let now = Instant::now();
                self.streams.push(Stream { place: *p, shown: *s, surface: id, encoder, last: None, sent_at: now, key_at: now,
                                           cursor_drawn: None });
            }
            flush(&mut gfx, &sender)?;
            eprintln!("[rdp] streaming {} screen(s), desktop {}x{}", self.streams.len(), desk.0, desk.1);
        }
        // The viewer hides the pictures (the Android app in the background, or it asks for a whole picture):
        // none go. Shown again, every screen starts over with a whole picture (a key frame), sent even if
        // nothing changed.
        if shared.suppressed.load(Ordering::SeqCst) {
            if !self.held {
                self.held = true;
                eprintln!("[rdp] the viewer hid the pictures");
            }
            if new {
                on_new();
            }
            return Ok(false);
        }
        if self.held {
            self.held = false;
            for st in &mut self.streams {
                st.encoder.force_key_frame();
                st.key_at = Instant::now();
                st.last = None;
            }
            eprintln!("[rdp] the viewer shows the pictures again: whole pictures");
            new = true;
        }
        if new {
            on_new();
        }
        Ok(true)
    }

    /// Whether the viewer is behind (skip pictures until it catches up).
    pub fn backpressure(&self, shared: &Shared) -> bool {
        shared.handle.lock().unwrap().as_ref().is_some_and(|h| h.lock().unwrap().should_backpressure())
    }

    /// Whether screen `index` has a picture due though nothing on it changed (M14: while the viewer records,
    /// a whole one every few seconds, one at least every second, and one when the pointer moved). Windows asks
    /// before it hands a picture it already sent.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn wants(&self, shared: &Shared, index: usize) -> bool {
        let Some(st) = self.streams.get(index) else { return false };
        shared.recording() && (Self::due(st) || Self::pointer_moved(st, shared))
    }

    fn due(st: &Stream) -> bool {
        st.sent_at.elapsed() >= RECORD_STILL_EVERY || st.key_at.elapsed() >= RECORD_KEY_EVERY
    }

    fn pointer_moved(st: &Stream, shared: &Shared) -> bool {
        let now = shared.cursor.lock().unwrap().as_ref().map(|c| (c.x, c.y, c.seq));
        now != st.cursor_drawn
    }

    /// Screen `index`'s new picture to the viewer, unless it is the same as the last one. `prepare` turns the
    /// picture as captured into the one to encode (a turned screen made upright). Whether the screen changed.
    /// While the viewer records (M14), pictures go regularly too (see `wants`), with the pointer drawn in.
    pub fn send(&mut self, shared: &Shared, index: usize, raw: Frame, prepare: impl FnOnce(&Frame) -> Option<Frame>)
                -> Result<bool> {
        let recording = shared.recording();
        let Some(st) = self.streams.get_mut(index) else { return Ok(false) };
        let same = st.last.as_deref() == Some(raw.data.as_slice());
        let moved = recording && Self::pointer_moved(st, shared);
        if same && !(recording && (moved || Self::due(st))) {
            return Ok(false); // nothing changed on this screen
        }
        let (Some(handle), Some(sender)) = (shared.handle.lock().unwrap().clone(), shared.sender.lock().unwrap().clone())
        else {
            return Ok(false);
        };
        let t0 = Instant::now();
        if recording && st.key_at.elapsed() >= RECORD_KEY_EVERY {
            st.encoder.force_key_frame();
            st.key_at = t0;
        }
        let turned = prepare(&raw);
        let frame = turned.as_ref().unwrap_or(&raw);
        // The pointer is not in the screen's pixels (a plane, or drawn by the viewer): a recording gets it drawn in.
        let cursor = if recording { shared.cursor.lock().unwrap().clone() } else { None };
        let drawn;
        let frame = match &cursor {
            Some(c) if crate::frame::overlaps(&st.place, c) => {
                let mut f = frame.clone();
                crate::frame::draw_cursor(&mut f, &st.place, c);
                drawn = f;
                &drawn
            }
            _ => frame,
        };
        st.cursor_drawn = if recording { cursor.as_ref().map(|c| (c.x, c.y, c.seq)) } else { None };
        st.sent_at = t0;
        // A screen larger than the encoder takes goes smaller (`Fit`).
        let smaller;
        let frame = if st.shown != st.place && (frame.width, frame.height) != (st.shown.width, st.shown.height) {
            smaller = crate::frame::scaled(frame, st.shown.width, st.shown.height);
            &smaller
        } else {
            frame
        };
        let au = st.encoder.encode(frame)?;
        let enc_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let (w, h) = (frame.width, frame.height);
        st.last = Some(raw.data);
        if au.is_empty() {
            return Ok(true);
        }
        let region = Avc420Region { left: 0, top: 0, right: w as u16 - 1, bottom: h as u16 - 1, quantization_parameter: 22, quality: 100 };
        let mut gfx = handle.lock().unwrap();
        if gfx.send_avc420_frame(st.surface, &au, &[region], 0).is_some() {
            flush(&mut gfx, &sender)?;
            self.stats.1 += 1;
            self.stats.2 += au.len();
            self.stats.3 += enc_ms;
        }
        Ok(!same || moved)
    }

    /// Every 10 seconds, how it went.
    pub fn log_stats(&mut self) {
        let s = &mut self.stats;
        if s.0.elapsed() >= Duration::from_secs(10) && s.1 > 0 {
            let secs = s.0.elapsed().as_secs_f64();
            eprintln!("[rdp] {:.1} frames/s sent, {:.2} Mbit/s, encode avg {:.1} ms", f64::from(s.1) / secs,
                      s.2 as f64 * 8.0 / secs / 1e6, s.3 / f64::from(s.1));
            *s = (Instant::now(), 0, 0, 0.0);
        }
    }
}

// --- identity, "who are you", connections ---------------------------------------------------------------

pub fn tls_identity(state_dir: &Path) -> Result<TlsIdentityCtx> {
    let cert_path = state_dir.join("rdp-cert.pem");
    let key_path = state_dir.join("rdp-key.pem");
    if !cert_path.exists() || !key_path.exists() {
        let cert = rcgen::generate_simple_self_signed(vec!["portlight-agent".to_owned()])?;
        std::fs::write(&cert_path, cert.cert.pem())?;
        std::fs::write(&key_path, cert.signing_key.serialize_pem())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o600))?;
        }
    }
    TlsIdentityCtx::init_from_paths(&cert_path, &key_path)
}

/// The "who are you" answer, one line of JSON per connection: `info()` says it at that moment.
pub async fn info_server(listener: tokio::net::TcpListener, info: impl Fn() -> pl_proto::AgentInfo + Send + 'static) {
    use tokio::io::AsyncWriteExt as _;
    loop {
        let Ok((mut stream, _)) = listener.accept().await else { continue };
        let mut line = serde_json::to_vec(&info()).unwrap_or_default();
        line.push(b'\n');
        tokio::spawn(async move {
            let _ = tokio::time::timeout(Duration::from_secs(5), stream.write_all(&line)).await;
        });
    }
}

/// When the current viewer connected (unix ms), in the state folder's `viewer` file: the "who are you" answer
/// (another process on Windows) says how long ago, and an app whose connection ended learns from it that another
/// device took its place, instead of "the computer closed the connection" (25/11/2026).
static VIEWER_FILE: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();

/// The viewer file goes in `dir` (one left by an agent that stopped is removed).
pub fn viewer_file_in(dir: &std::path::Path) {
    let f = dir.join("viewer");
    let _ = std::fs::remove_file(&f);
    let _ = VIEWER_FILE.set(f);
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

fn viewer_started() {
    if let Some(f) = VIEWER_FILE.get() {
        let _ = std::fs::write(f, now_ms().to_string());
    }
}

fn viewer_ended() {
    if let Some(f) = VIEWER_FILE.get() {
        let _ = std::fs::remove_file(f);
    }
}

/// How long the current viewer has been on (ms), from the viewer file in `dir`; none when nobody is.
pub fn viewer_age_ms(dir: &std::path::Path) -> Option<u64> {
    let since: u64 = std::fs::read_to_string(dir.join("viewer")).ok()?.trim().parse().ok()?;
    Some(now_ms().saturating_sub(since))
}

/// Take connections until the process ends, one viewer at a time: `accept` gives the next allowed one,
/// `server` makes the server for it.
pub async fn serve_connections<A, F>(shared: Arc<Shared>, accept: impl Fn() -> A, server: impl Fn() -> RdpServer) -> Result<()>
where
    A: std::future::Future<Output = Result<F>>,
    F: tokio::io::AsyncRead + tokio::io::AsyncWrite + Send + Sync + Unpin,
{
    let mut next = Some(accept().await?);
    viewer_started();
    loop {
        let stream = match next.take() {
            Some(s) => s,
            None => {
                let s = accept().await?;
                viewer_started();
                s
            }
        };
        // A server of its own for each connection. IronRDP's server keeps one queue of events for its whole
        // life, and only its own `run` loop empties it between connections; taken one by one, the pictures
        // still queued when a viewer left went to the next viewer before its graphics channel existed, and it
        // dropped the connection ("access to non existing DVC channel", 19/11/2026, M3). A new server is a new
        // queue.
        let mut srv = server();
        // A sign of life every few seconds (the ECHO channel, MS-RDPEECO): an app whose agent restarted, or
        // whose network went away, notices the silence at once instead of at the user's next move (ΓΝΩΣΤΑ-BUG
        // 23/11/2026). IronRDP sends it only once the app has opened the channel; an older app gets none.
        let beat = {
            let echo = srv.echo_handle().clone();
            tokio::spawn(async move {
                let mut n: u8 = 0;
                loop {
                    tokio::time::sleep(HEARTBEAT).await;
                    n = n.wrapping_add(1);
                    if echo.send_request(vec![b'p', n]).is_err() {
                        break; // the connection's server is gone
                    }
                    let _ = echo.take_measurements(); // round trips are not kept
                }
            })
        };
        // Someone is on: no new version goes in meanwhile (`update`).
        let _busy = crate::busy::Busy::start();
        // A newer viewer takes the place of the current one at once: one that went away without a word kept
        // the place until its connection timed out (19/11/2026: 4.3 s and longer, measured on VM 303).
        let connection = srv.run_connection(stream);
        tokio::pin!(connection);
        tokio::select! {
            r = &mut connection => {
                viewer_ended();
                match r {
                    Ok(()) => eprintln!("[rdp] connection ended"),
                    Err(e) => eprintln!("[rdp] connection ended: {e:#}"),
                }
            }
            r = accept() => {
                next = Some(r?);
                // Said before the old connection closes: its app asks right after.
                viewer_started();
                eprintln!("[rdp] a new viewer: the previous connection is closed");
            }
        }
        beat.abort();
        shared.ready.store(false, Ordering::SeqCst);
        *shared.sender.lock().unwrap() = None;
    }
}

/// How often the agent gives its sign of life to the app (the app gives up after 12 s without one).
const HEARTBEAT: std::time::Duration = std::time::Duration::from_secs(4);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_viewer_file_says_how_long_ago() {
        let dir = std::env::temp_dir().join(format!("pl-viewer-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(viewer_age_ms(&dir), None);
        std::fs::write(dir.join("viewer"), (now_ms() - 1500).to_string()).unwrap();
        let age = viewer_age_ms(&dir).unwrap();
        assert!((1500..5000).contains(&age), "{age}");
        std::fs::write(dir.join("viewer"), "not a time").unwrap();
        assert_eq!(viewer_age_ms(&dir), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn screens_larger_than_the_encoder_takes_go_smaller_together() {
        let p = |x, y, w, h| Place { x, y, width: w, height: h, primary: false };
        let max = (3840, 2160);
        // Up to 3840×2160 lying (and 2160×3840 standing) nothing changes; 3440×1440 neither.
        for places in [vec![p(0, 0, 3840, 2160)], vec![p(0, 0, 3440, 1440)], vec![p(0, 0, 2160, 3840)],
                       vec![p(0, 0, 3840, 2160), p(3840, 0, 1920, 1080)]] {
            let fit = Fit::of(&places, max);
            assert!(!fit.smaller(), "{places:?}");
            assert_eq!(fit.shown(&places), places);
            assert_eq!(fit.to_real(1234, 567), (1234, 567));
        }
        // A 5120×1440 screen goes as 3840×1080, the 1080p screen beside it by the same factor, at its place.
        let places = vec![p(0, 0, 5120, 1440), p(5120, 0, 1920, 1080)];
        let fit = Fit::of(&places, max);
        assert!((fit.0 - 0.75).abs() < 1e-9);
        assert_eq!(fit.shown(&places), vec![p(0, 0, 3840, 1080), p(3840, 0, 1440, 810)]);
        assert_eq!(desktop_size(&fit.shown(&places)), (5280, 1080));
        // The viewer's pointer goes back up, and the agent's pointer down.
        assert_eq!(fit.to_real(3840 + 720, 405), (5120 + 960, 540)); // the middle of the 1080p screen
        assert_eq!(fit.to_real(1920, 540), (2560, 720));
        assert_eq!(fit.to_shown(2560, 720), (1920, 540));
        // 5K and 8K; standing; odd sizes come out even.
        assert_eq!(Fit::of(&[p(0, 0, 5120, 2880)], max).shown(&[p(0, 0, 5120, 2880)]), vec![p(0, 0, 3840, 2160)]);
        assert_eq!(Fit::of(&[p(0, 0, 7680, 4320)], max).shown(&[p(0, 0, 7680, 4320)]), vec![p(0, 0, 3840, 2160)]);
        assert_eq!(Fit::of(&[p(0, 0, 1440, 5120)], max).shown(&[p(0, 0, 1440, 5120)]), vec![p(0, 0, 1080, 3840)]);
        let odd = [p(0, 0, 5121, 1441)];
        let s = Fit::of(&odd, max).shown(&odd);
        assert!(s[0].width % 2 == 0 && s[0].height % 2 == 0 && s[0].width <= 3840 && s[0].height <= 2160, "{s:?}");
        // The tests' lower limit: a 1080p screen as 1280×720.
        assert_eq!(Fit::of(&[p(0, 0, 1920, 1080)], (1280, 720)).shown(&[p(0, 0, 1920, 1080)]), vec![p(0, 0, 1280, 720)]);
    }

    #[test]
    fn the_desktop_is_the_box_around_the_screens() {
        let p = |x, y, w, h| Place { x, y, width: w, height: h, primary: false };
        assert_eq!(desktop_size(&[p(0, 0, 1920, 1080), p(1920, 0, 1280, 1024)]), (3200, 1080));
        assert_eq!(desktop_size(&[]), (0, 0));
        let m = monitors_for(&[p(0, 0, 1920, 1080), Place { primary: true, ..p(1920, 0, 1280, 1024) }]);
        assert_eq!((m[1].left, m[1].right, m[1].bottom), (1920, 3199, 1023));
        assert!(m[1].flags.contains(MonitorFlags::PRIMARY) && !m[0].flags.contains(MonitorFlags::PRIMARY));
    }
}
