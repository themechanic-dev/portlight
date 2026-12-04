//! A console through the bridge: a Proxmox guest's screen (VNC, through Proxmox's WebSocket), sent to the app
//! as a Portlight screen, H.264 over RDP, the same as the agent's own screens (his choice, 22/11/2026: «Στον
//! βοηθό-γέφυρα»). The app needs nothing new to show it, it costs little on a phone's mobile data, and the app's
//! keys and mouse go back to the guest.
//!
//! One connection, one console: its own RDP server, a picture loop of its own (a thread), and the console's
//! pieces drawn into a picture as they come. It ends when either side ends. A computer without the agent brings
//! its clipboard on the same connection (`clip`) and its sound on another one (`sound`, `RemoteSound`).

use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};
use ironrdp_server::{DisplayUpdate, KeyboardEvent, MouseEvent, RGBAPointer, RdpServer};
use pl_proto::{ConsoleTarget, WorkReply};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt as _};

use super::rfb::{self, Op};
use super::ws::{self, Out};
use crate::frame::Frame;
use crate::server::{Display, Factory, Inject, InputHandler, Pipeline, Place, Shared};

/// A console's pictures a second at most.
const FPS: u32 = 30;
/// Consoles change little: a lower rate than the agent's own screens.
const BITRATE_MBPS: u32 = 4;
/// The largest pointer RDP takes from us (each side).
const MAX_POINTER: usize = 96;
/// The desktop asked of a computer's own Remote Desktop when the app does not say its screen.
const REMOTE_SIZE: (u16, u16) = (1920, 1080);
/// The largest asked for the app's screen (a 4K monitor gets 2560×1440): the bridge decodes and encodes every
/// picture of it, often in a small VM.
const MAX_REMOTE: (u16, u16) = (2560, 1600);
/// The smallest a computer's desktop is asked to be.
const MIN_REMOTE: (u16, u16) = (800, 600);

/// The desktop to ask of a computer: the app's screen (his choice of 25/11/2026), in proportion within
/// `MAX_REMOTE`, the width a multiple of 4 and the height even; without it, `REMOTE_SIZE`.
fn remote_size(width: Option<u16>, height: Option<u16>) -> (u16, u16) {
    let (Some(w), Some(h)) = (width, height) else { return REMOTE_SIZE };
    if w == 0 || h == 0 {
        return REMOTE_SIZE;
    }
    let scale = (f64::from(MAX_REMOTE.0) / f64::from(w)).min(f64::from(MAX_REMOTE.1) / f64::from(h)).min(1.0);
    let w = ((f64::from(w) * scale) as u16).max(MIN_REMOTE.0) & !3;
    let h = ((f64::from(h) * scale) as u16).max(MIN_REMOTE.1) & !1;
    (w, h)
}

/// A connection the console runs on (the app's, through the tailnet).
pub trait Stream: AsyncRead + AsyncWrite + Unpin + Send + Sync {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send + Sync> Stream for T {}

/// The console's picture, drawn piece by piece.
struct Picture {
    width: u16,
    height: u16,
    /// B G R X, `width` × 4 bytes a row.
    data: Vec<u8>,
    /// Drawn into since the last picture went out.
    dirty: bool,
    /// The guest's pointer, for each new viewer.
    pointer: Option<DisplayUpdate>,
}

impl Picture {
    fn new(width: u16, height: u16) -> Self {
        Self { width, height, data: vec![0; usize::from(width) * usize::from(height) * 4], dirty: true, pointer: None }
    }

    fn apply(&mut self, op: Op) -> Option<DisplayUpdate> {
        let stride = usize::from(self.width) * 4;
        match op {
            Op::Raw { x, y, w, h, data } => {
                let (x, y, w, h) = (usize::from(x), usize::from(y), usize::from(w), usize::from(h));
                if x + w > usize::from(self.width) || y + h > usize::from(self.height) {
                    return None;
                }
                for row in 0..h {
                    let to = (y + row) * stride + x * 4;
                    self.data[to..to + w * 4].copy_from_slice(&data[row * w * 4..(row + 1) * w * 4]);
                }
                self.dirty = true;
            }
            Op::Copy { sx, sy, x, y, w, h } => {
                let (sx, sy, x, y, w, h) = (usize::from(sx), usize::from(sy), usize::from(x), usize::from(y), usize::from(w), usize::from(h));
                let (pw, ph) = (usize::from(self.width), usize::from(self.height));
                if sx + w > pw || sy + h > ph || x + w > pw || y + h > ph {
                    return None;
                }
                let mut rect = Vec::with_capacity(w * h * 4);
                for row in 0..h {
                    let from = (sy + row) * stride + sx * 4;
                    rect.extend_from_slice(&self.data[from..from + w * 4]);
                }
                for row in 0..h {
                    let to = (y + row) * stride + x * 4;
                    self.data[to..to + w * 4].copy_from_slice(&rect[row * w * 4..(row + 1) * w * 4]);
                }
                self.dirty = true;
            }
            Op::Size { w, h } => {
                *self = Self { pointer: self.pointer.take(), ..Self::new(w, h) };
            }
            Op::Clipboard(_) => {} // handled by the console's loop
            Op::Cursor { hot_x, hot_y, w, h, bgra } => {
                let update = pointer(hot_x, hot_y, w, h, &bgra);
                self.pointer = Some(update.clone());
                return Some(update);
            }
        }
        None
    }

    /// A piece IronRDP drew into its image (`src`: B G R X, `src_width` pixels a row), corners included.
    fn paste(&mut self, src: &[u8], src_width: u16, left: u16, top: u16, right: u16, bottom: u16) {
        let (sw, pw, ph) = (usize::from(src_width) * 4, usize::from(self.width), usize::from(self.height));
        let (l, t) = (usize::from(left), usize::from(top));
        let (r, b) = (usize::from(right).min(pw.saturating_sub(1)), usize::from(bottom).min(ph.saturating_sub(1)));
        if l > r || t > b || src.len() < (b + 1) * sw {
            return;
        }
        let stride = pw * 4;
        for y in t..=b {
            self.data[y * stride + l * 4..y * stride + (r + 1) * 4].copy_from_slice(&src[y * sw + l * 4..y * sw + (r + 1) * 4]);
        }
        self.dirty = true;
    }

    /// The picture as the encoder takes it: an even width and height (H.264 in 4:2:0 halves both), the odd
    /// last column or row left out.
    fn frame(&self) -> Frame {
        let (w, h) = (usize::from(self.width & !1), usize::from(self.height & !1));
        let stride = usize::from(self.width) * 4;
        let data = if w * 4 == stride {
            self.data[..h * stride].to_vec()
        } else {
            let mut d = Vec::with_capacity(w * h * 4);
            for row in 0..h {
                d.extend_from_slice(&self.data[row * stride..row * stride + w * 4]);
            }
            d
        };
        Frame { width: w as u32, height: h as u32, stride: w * 4, data }
    }
}

/// The guest's pointer as RDP takes it: rows from the bottom up, at most 96 pixels a side.
fn pointer(hot_x: u16, hot_y: u16, w: u16, h: u16, bgra: &[u8]) -> DisplayUpdate {
    let (w, h) = (usize::from(w), usize::from(h));
    if w == 0 || h == 0 {
        return DisplayUpdate::HidePointer;
    }
    let (cw, ch) = (w.min(MAX_POINTER), h.min(MAX_POINTER));
    let mut data = Vec::with_capacity(cw * ch * 4);
    for y in (0..ch).rev() {
        data.extend_from_slice(&bgra[y * w * 4..y * w * 4 + cw * 4]);
    }
    DisplayUpdate::RGBAPointer(RGBAPointer {
        cache_index: 0,
        width: cw as u16,
        height: ch as u16,
        hot_x: hot_x.min(cw as u16 - 1),
        hot_y: hot_y.min(ch as u16 - 1),
        data,
    })
}

/// The app's keys and mouse, to the guest.
struct ConsoleInject {
    out: Out,
    /// The console takes physical key codes (QEMU), else key symbols.
    ext_keys: Arc<AtomicBool>,
    buttons: u8,
    at: (u16, u16),
    /// Wheel turns not sent yet (RDP counts 120 a notch; phones and touchpads send less at a time).
    wheel: i32,
    /// The Shift keys down now (left 1, right 2), and Caps Lock as the app last said: what a key types.
    shift: u8,
    caps: bool,
    /// A computer's VNC server: its clipboard, whose gate a key waits at (the app's copy goes first).
    clip: Option<Arc<super::clip::Clip>>,
}

impl ConsoleInject {
    fn pointer(&self) {
        self.out.send(&rfb::pointer_event(self.buttons, self.at.0, self.at.1));
    }

    fn button(&mut self, bit: u8, down: bool) {
        if down {
            self.buttons |= bit;
        } else {
            self.buttons &= !bit;
        }
        self.pointer();
    }

    /// One notch: the wheel's "button" pressed and let go.
    fn notch(&self, bit: u8) {
        self.out.send(&rfb::pointer_event(self.buttons | bit, self.at.0, self.at.1));
        self.pointer();
    }

    fn wheel(&mut self, value: i32) {
        self.wheel += value;
        while self.wheel >= 120 {
            self.notch(8); // up
            self.wheel -= 120;
        }
        while self.wheel <= -120 {
            self.notch(16); // down
            self.wheel += 120;
        }
    }

    fn key_code(&mut self, down: bool, code: u8, extended: bool) {
        if !extended && (code == 0x2A || code == 0x36) {
            let bit = if code == 0x2A { 1 } else { 2 };
            if down {
                self.shift |= bit;
            } else {
                self.shift &= !bit;
            }
        }
        if !extended && code == 0x3A && down {
            self.caps = !self.caps;
        }
        // The symbol of what the key types now (see rfb::keysym_shifted): QEMU matches the guest's Caps Lock to it.
        let mut sym = if self.shift != 0 { rfb::keysym_shifted(code, extended) } else { rfb::keysym(code, extended) };
        if self.caps && sym < 0x80 && (sym as u8).is_ascii_alphabetic() {
            sym ^= 0x20;
        }
        self.send_key(down, sym, rfb::qnum(code, extended));
    }

    fn send_key(&self, down: bool, sym: u32, qnum: u32) {
        if self.ext_keys.load(Ordering::Relaxed) && qnum != 0 {
            self.out.send(&rfb::ext_key_event(down, sym, qnum));
        } else if sym != 0 {
            self.out.send(&rfb::key_event(down, sym));
        }
    }

    /// A character (RDP's Unicode event): its symbol, with Shift around it where a US keyboard needs one.
    fn character(&self, down: bool, unit: u16) {
        let Some(c) = char::from_u32(u32::from(unit)) else { return };
        let shift = down && self.shift == 0 && rfb::needs_shift(c);
        if shift {
            self.send_key(true, 0xFFE1, 0x2A);
        }
        self.send_key(down, rfb::keysym_of_char(c), 0);
        if shift {
            self.send_key(false, 0xFFE1, 0x2A);
        }
    }
}

impl Inject for ConsoleInject {
    fn key(&mut self, event: KeyboardEvent) {
        if let Some(clip) = &self.clip {
            let waited = clip.gate.wait();
            if waited > Duration::from_millis(1) {
                eprintln!("[bridge] a key waited {} ms for the app's copy", waited.as_millis());
            }
        }
        match event {
            KeyboardEvent::Pressed { code, extended } => self.key_code(true, code, extended),
            KeyboardEvent::Released { code, extended } => self.key_code(false, code, extended),
            KeyboardEvent::UnicodePressed(u) => self.character(true, u),
            KeyboardEvent::UnicodeReleased(u) => self.character(false, u),
            // The app's lock keys (RDP's Caps Lock bit is 4).
            KeyboardEvent::Synchronize(flags) => self.caps = flags.bits() & 0x04 != 0,
        }
    }

    fn mouse(&mut self, event: MouseEvent) {
        match event {
            MouseEvent::Move { x, y } => {
                self.at = (x, y);
                self.pointer();
            }
            MouseEvent::LeftPressed => self.button(1, true),
            MouseEvent::LeftReleased => self.button(1, false),
            MouseEvent::MiddlePressed => self.button(2, true),
            MouseEvent::MiddleReleased => self.button(2, false),
            MouseEvent::RightPressed => self.button(4, true),
            MouseEvent::RightReleased => self.button(4, false),
            MouseEvent::VerticalScroll { value } => self.wheel(i32::from(value)),
            MouseEvent::Scroll { y, .. } => self.wheel(y.signum() * 120),
            MouseEvent::Button4Pressed | MouseEvent::Button4Released | MouseEvent::Button5Pressed
            | MouseEvent::Button5Released | MouseEvent::RelMove { .. } => {}
        }
    }
}

/// The picture to the viewer, at most `FPS` a second, only when the console drew something (or for a new
/// viewer, who gets the whole picture and the pointer).
fn picture_loop(shared: Arc<Shared>, picture: Arc<(Mutex<Picture>, Condvar)>, stop: Arc<AtomicBool>) -> Result<()> {
    let period = Duration::from_secs_f64(1.0 / f64::from(FPS));
    let mut pipeline = Pipeline::new(FPS, BITRATE_MBPS);
    let mut next = Instant::now();
    // A new viewer is owed the whole picture (and the pointer), kept until it can go.
    let mut whole = false;
    while !stop.load(Ordering::SeqCst) {
        // Wait for something drawn (or the next tick, to notice a new viewer or the end).
        {
            let (lock, changed) = &*picture;
            let p = lock.lock().unwrap();
            if !p.dirty {
                let _ = changed.wait_timeout(p, Duration::from_millis(200)).unwrap();
            }
        }
        next += period;
        let now = Instant::now();
        if next > now {
            std::thread::sleep(next - now);
        } else {
            next = now;
        }
        let (w, h) = {
            let p = picture.0.lock().unwrap();
            (u32::from(p.width & !1), u32::from(p.height & !1))
        };
        let place = Place { x: 0, y: 0, width: w, height: h, primary: true };
        let mut new_viewer = false;
        let ready = pipeline.sync(&shared, &[place], || new_viewer = true)?;
        whole |= new_viewer;
        if !ready || pipeline.backpressure(&shared) {
            continue;
        }
        let (frame, pointer) = {
            let mut p = picture.0.lock().unwrap();
            if !p.dirty && !whole {
                continue;
            }
            p.dirty = false;
            (p.frame(), whole.then(|| p.pointer.clone()).flatten())
        };
        whole = false;
        if let Some(update) = pointer {
            shared.send_updates(vec![update]);
        }
        pipeline.send(&shared, 0, frame, |_| None)?;
        pipeline.log_stats();
    }
    Ok(())
}

/// Read the first line (the target), byte by byte so nothing of what follows is taken.
fn read_line(conn: &mut impl Read) -> Result<String> {
    let mut line = Vec::new();
    let mut b = [0u8];
    loop {
        if conn.read(&mut b)? == 0 {
            bail!("the app went away before it said which console");
        }
        if b[0] == b'\n' {
            break;
        }
        line.push(b[0]);
        if line.len() > 4096 {
            bail!("not a console request");
        }
    }
    Ok(String::from_utf8_lossy(&line).into_owned())
}

fn answer_line(reply: &WorkReply) -> Vec<u8> {
    let mut line = serde_json::to_vec(reply).unwrap_or_default();
    line.push(b'\n');
    line
}

/// What a console connection is: a Proxmox guest's VNC console, a computer's own Remote Desktop (at the size
/// asked), or the sound of one open now.
enum Source {
    Proxmox { api: super::pve::Api, path: String, password: String },
    Remote(super::Remote, (u16, u16)),
    Sound(std::sync::Weak<super::sound::Hub>),
}

/// One console connection, to its end (on a thread of its own). `into_async` makes the connection one the
/// RDP server runs on (inside the console's runtime).
pub fn serve<S: Read + Write>(mut conn: S, into_async: impl FnOnce(S) -> Result<Box<dyn Stream>>, state_dir: PathBuf) {
    let _busy = crate::busy::Busy::start(); // someone is on: no new version goes in meanwhile
    // The console's RDP server picks rustls' process-wide provider. On Linux the agent's own RDP server has set it
    // in this process already; on Windows the bridge lives in the service, where nothing had (23/11/2026: the
    // console thread panicked, «Could not automatically determine the process-level CryptoProvider»).
    let _ = rustls::crypto::ring::default_provider().install_default();
    let opened = read_line(&mut conn).and_then(|line| {
        let target: ConsoleTarget = serde_json::from_str(&line).context("not a console request")?;
        match target {
            ConsoleTarget::Proxmox { server, node, guest, vmid } => {
                eprintln!("[bridge] console of {guest} {vmid} on {node} (server {server})");
                let api = super::api_of(&server)?;
                let (path, password) = api.vncproxy(&node, &guest, vmid)?;
                Ok(Source::Proxmox { api, path, password })
            }
            ConsoleTarget::Remote { computer, width, height, .. } => {
                let r = super::remote_of(&computer)?;
                let size = remote_size(width, height);
                eprintln!("[bridge] Remote Desktop of {} ({computer}) at {}x{}", r.title(), size.0, size.1);
                Ok(Source::Remote(r, size))
            }
            ConsoleTarget::RemoteSound { computer } => {
                let hub = super::sound::of(&computer)?;
                eprintln!("[bridge] the sound of {computer}");
                Ok(Source::Sound(hub))
            }
        }
    });
    let source = match opened {
        Ok(o) => o,
        Err(e) => {
            eprintln!("[bridge] console: {e:#}");
            let _ = conn.write_all(&answer_line(&WorkReply::fail(format!("{e:#}"))));
            return;
        }
    };
    let runtime = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
        Ok(rt) => rt,
        Err(e) => {
            let _ = conn.write_all(&answer_line(&WorkReply::fail(format!("{e}"))));
            return;
        }
    };
    let ended = runtime.block_on(async move {
        let mut stream = into_async(conn)?;
        let ran = match &source {
            Source::Proxmox { api, path, password } => run(&mut stream, api, path, password, state_dir).await,
            Source::Remote(r, _) if r.kind == "vnc" => run_vnc(&mut stream, r, state_dir).await,
            Source::Remote(r, size) => run_remote(&mut stream, r, *size, state_dir).await,
            Source::Sound(hub) => match say_opened(&mut stream, serde_json::json!({})).await {
                Ok(()) => super::sound::serve(&mut stream, hub.clone()).await,
                Err(e) => Ok(format!("the app went away: {e}")),
            },
        };
        match ran {
            Ok(why) => Ok(why),
            Err(e) => {
                // Before the screen opened, the app is told why; after, the connection just ends.
                let _ = stream.write_all(&answer_line(&WorkReply::fail(format!("{e:#}")))).await;
                Err(e)
            }
        }
    });
    match ended {
        Ok(why) => eprintln!("[bridge] console ended: {why}"),
        Err(e) => eprintln!("[bridge] console: {e:#}"),
    }
}

/// The app's side of a console: an RDP server of its own and the picture thread.
struct Viewer {
    shared: Arc<Shared>,
    picture: Arc<(Mutex<Picture>, Condvar)>,
    stop: Arc<AtomicBool>,
    pictures: std::thread::JoinHandle<()>,
    server: RdpServer,
}

fn viewer(state_dir: &std::path::Path, width: u16, height: u16, inject: Box<dyn Inject>,
          clipboard: Option<Box<dyn ironrdp_server::CliprdrServerFactory>>) -> Result<Viewer> {
    let acceptor = crate::server::tls_identity(state_dir)?.make_acceptor()?;
    let shared = Arc::new(Shared::default());
    *shared.desktop.lock().unwrap() = crate::server::shown_desktop(&[Place {
        x: 0,
        y: 0,
        width: u32::from(width & !1),
        height: u32::from(height & !1),
        primary: true,
    }]);
    let picture = Arc::new((Mutex::new(Picture::new(width, height)), Condvar::new()));
    let inject: Arc<Mutex<Box<dyn Inject>>> = Arc::new(Mutex::new(inject));
    let server = RdpServer::builder()
        .with_addr(([127, 0, 0, 1], 0))
        .with_tls(acceptor)
        .with_input_handler(InputHandler::start(inject, Arc::clone(&shared)))
        .with_display_handler(Display { shared: Arc::clone(&shared) })
        .with_display_suppressed_handle(Arc::clone(&shared.suppressed))
        .with_gfx_factory(Some(Box::new(Factory { shared: Arc::clone(&shared) })))
        .with_cliprdr_factory(clipboard)
        .build();
    let stop = Arc::new(AtomicBool::new(false));
    let pictures = {
        let (shared, picture, stop) = (Arc::clone(&shared), Arc::clone(&picture), Arc::clone(&stop));
        std::thread::Builder::new().name("console-pictures".into()).spawn(move || {
            if let Err(e) = picture_loop(shared, picture, stop) {
                eprintln!("[bridge] console pictures: {e:#}");
            }
        })?
    };
    Ok(Viewer { shared, picture, stop, pictures, server })
}

/// The app hears the console opened, then RDP starts on the same connection.
async fn say_opened(stream: &mut Box<dyn Stream>, data: serde_json::Value) -> std::io::Result<()> {
    let ok = WorkReply { ok: true, data: Some(data), ..WorkReply::default() };
    stream.write_all(&answer_line(&ok)).await?;
    stream.flush().await
}

async fn run(stream: &mut Box<dyn Stream>, api: &super::pve::Api, path: &str, password: &str, state_dir: PathBuf)
             -> Result<String> {
    // The console: TLS to Proxmox (its certificate checked), the WebSocket, VNC.
    let (mut tls, host, auth) = api.console_connection().await?;
    let leftover = ws::open(&mut tls, &host, path, &[("Authorization", auth.as_str())]).await
        .context("the console did not open")?;
    let (rd, wr) = tokio::io::split(tls);
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let writer = tokio::spawn(ws::write_all(wr, rx));
    let out = Out::ws(tx);
    let vnc = rfb::Client::open(ws::Reader::new(rd, leftover, out.clone()), out.clone(), password).await?;
    eprintln!("[bridge] console \"{}\" {}x{}", vnc.name, vnc.width, vnc.height);
    show_rfb(stream, vnc, out, writer, None, state_dir).await
}

/// A computer's own VNC server, through the bridge (his choice of 25/11/2026, «A · Βασικό VNC»): plain TCP, its VNC
/// password, its clipboard's text. Its screen is the size it has.
async fn run_vnc(stream: &mut Box<dyn Stream>, r: &super::Remote, state_dir: PathBuf) -> Result<String> {
    let super::vnc::Opened { client, out, writer } = super::vnc::open(&r.address, &r.password).await?;
    eprintln!("[bridge] VNC of {}: \"{}\" {}x{}", r.title(), client.name, client.width, client.height);
    let clip = super::clip::Clip::for_vnc(out.clone());
    show_rfb(stream, client, out, writer, Some(clip), state_dir).await
}

/// A VNC screen to the app, until either side ends: a Proxmox console (WebSocket; no clipboard) or a computer's own
/// VNC server (plain TCP; `clip`, its clipboard).
async fn show_rfb<S: rfb::Source>(stream: &mut Box<dyn Stream>, mut vnc: rfb::Client<S>, out: Out,
                                  writer: tokio::task::JoinHandle<()>, clip: Option<Arc<super::clip::Clip>>,
                                  state_dir: PathBuf) -> Result<String> {
    let ext_keys = Arc::new(AtomicBool::new(false));
    let app_clipboard = clip.as_ref().map(|c| Box::new(super::clip::AppSide(Arc::clone(c))) as Box<dyn ironrdp_server::CliprdrServerFactory>);
    let Viewer { shared, picture, stop, pictures, mut server } = viewer(&state_dir, vnc.width, vnc.height, Box::new(ConsoleInject {
        out: out.clone(),
        ext_keys: Arc::clone(&ext_keys),
        buttons: 0,
        at: (0, 0),
        wheel: 0,
        shift: 0,
        caps: false,
        clip: clip.clone(),
    }), app_clipboard)?;
    if let Err(e) = say_opened(stream, serde_json::json!({"width": vnc.width, "height": vnc.height, "name": vnc.name})).await {
        stop.store(true, Ordering::SeqCst);
        let _ = pictures.join();
        return Ok(format!("the app went away: {e}"));
    }

    // The console's pieces into the picture, until it ends (the guest stopped, Proxmox closed it).
    let console = async {
        loop {
            let ops = match vnc.next().await {
                Ok(ops) => ops,
                Err(e) => break e,
            };
            ext_keys.store(vnc.ext_keys, Ordering::Relaxed);
            let mut updates = Vec::new();
            {
                let mut p = picture.0.lock().unwrap();
                for op in ops {
                    match op {
                        rfb::Op::Clipboard(text) => {
                            if let Some(c) = &clip {
                                c.computer_copied(text);
                            }
                        }
                        op => updates.extend(p.apply(op)),
                    }
                }
            }
            picture.1.notify_one();
            shared.send_updates(updates);
        }
    };
    let why = tokio::select! {
        r = server.run_connection(stream) => match r {
            Ok(()) => "the app closed it".to_owned(),
            Err(e) => format!("the app's connection ended: {e:#}"),
        },
        e = console => format!("{e:#}"),
    };
    stop.store(true, Ordering::SeqCst);
    picture.1.notify_one();
    out.close();
    if clip.is_some() {
        writer.abort(); // plain TCP: no close to wait for
    } else {
        let _ = tokio::time::timeout(Duration::from_secs(2), writer).await;
    }
    let _ = pictures.join();
    Ok(why)
}

/// What the computer's clipboard side wants sent, on its clipboard channel. The clipboard is a convenience: a
/// refusal there never ends the console.
async fn send_clipboard<W: ironrdp_async::FramedWrite>(stage: &mut ironrdp_session::ActiveStage, writer: &mut W,
                                                    message: ironrdp_cliprdr::backend::ClipboardMessage) -> Result<()> {
    use ironrdp_cliprdr::backend::ClipboardMessage;
    let Some(cliprdr) = stage.get_svc_processor_mut::<ironrdp_cliprdr::CliprdrClient>() else { return Ok(()) };
    let messages = match message {
        ClipboardMessage::SendInitiateCopy(formats) => cliprdr.initiate_copy(&formats),
        ClipboardMessage::SendFormatData(data) => cliprdr.submit_format_data(data),
        ClipboardMessage::SendInitiatePaste(format) => cliprdr.initiate_paste(format),
        ClipboardMessage::Error(e) => {
            eprintln!("[bridge] clipboard: {e}");
            return Ok(());
        }
        _ => return Ok(()), // files: not through the bridge
    };
    let messages = match messages {
        Ok(m) => m,
        Err(e) => {
            eprintln!("[bridge] clipboard: {e}");
            return Ok(());
        }
    };
    match stage.process_svc_processor_messages(messages) {
        Ok(bytes) => writer.write_all(&bytes).await?,
        Err(e) => eprintln!("[bridge] clipboard: {e}"),
    }
    Ok(())
}

/// A computer's own Remote Desktop, through the bridge: IronRDP decodes its pictures into `image`; each piece it
/// drew is copied into the console's picture and goes on as H.264. The app's input goes to it as RDP input; its
/// clipboard meets the app's in `clip`, its sound goes to the app's sound connection through a `sound::Hub`.
async fn run_remote(stream: &mut Box<dyn Stream>, r: &super::Remote, size: (u16, u16), state_dir: PathBuf) -> Result<String> {
    use ironrdp_async::FramedWrite as _;
    use ironrdp_graphics::image_processing::PixelFormat;
    use ironrdp_session::image::DecodedImage;
    use ironrdp_session::{ActiveStage, ActiveStageBuilder, ActiveStageOutput};

    let hub = super::sound::open(&r.id);
    let sound: Option<Box<dyn ironrdp_rdpsnd::client::RdpsndClientHandler>> = match super::sound::Handler::new(Arc::clone(&hub)) {
        Ok(h) => Some(Box::new(h)),
        Err(e) => {
            eprintln!("[bridge] no sound: {e:#}");
            hub.fail(format!("No sound from this computer: {e:#}"));
            None
        }
    };
    let (clip_tx, mut clip_rx) = tokio::sync::mpsc::unbounded_channel();
    let clip = super::clip::Clip::new(clip_tx);
    let channels = super::rdp::Channels { sound, clipboard: Some(super::clip::computer_side(&clip)) };
    let connected = super::rdp::connect(&r.address, &r.fingerprint, &r.username, &r.password, &r.domain, size.0, size.1, channels).await?;
    let result = connected.result;
    let (w, h) = (result.desktop_size.width, result.desktop_size.height);
    eprintln!("[bridge] Remote Desktop of {}: {w}x{h}", r.title());
    let (tx, mut input) = tokio::sync::mpsc::unbounded_channel();
    let inject = super::rdp::RdpInject { tx, at: (0, 0), clip: Arc::clone(&clip) };
    let Viewer { shared, picture, stop, pictures, mut server } =
        viewer(&state_dir, w, h, Box::new(inject), Some(Box::new(super::clip::AppSide(Arc::clone(&clip)))))?;
    if let Err(e) = say_opened(stream, serde_json::json!({"width": w, "height": h, "name": r.title()})).await {
        stop.store(true, Ordering::SeqCst);
        let _ = pictures.join();
        return Ok(format!("the app went away: {e}"));
    }

    let session = async {
        let mut image = DecodedImage::new(PixelFormat::BgrX32, w, h);
        let mut stage: ActiveStage = ActiveStageBuilder {
            static_channels: result.static_channels,
            user_channel_id: result.user_channel_id,
            io_channel_id: result.io_channel_id,
            message_channel_id: result.message_channel_id,
            share_id: result.share_id,
            compression_type: result.compression_type,
            enable_server_pointer: result.enable_server_pointer,
            pointer_software_rendering: result.pointer_software_rendering,
        }
        .build();
        let (mut reader, mut writer) = ironrdp_tokio::split_tokio_framed(connected.framed);
        loop {
            tokio::select! {
                read = reader.read_pdu() => {
                    let (action, payload) = read.context("the computer's connection ended")?;
                    for out in stage.process(&mut image, action, &payload)? {
                        match out {
                            ActiveStageOutput::ResponseFrame(f) => writer.write_all(&f).await?,
                            ActiveStageOutput::GraphicsUpdate(rect) => {
                                picture.0.lock().unwrap().paste(image.data(), w, rect.left, rect.top, rect.right, rect.bottom);
                                picture.1.notify_one();
                            }
                            ActiveStageOutput::PointerBitmap(p) => {
                                let update = pointer(p.hotspot_x, p.hotspot_y, p.width, p.height, &super::rdp::pointer_bgra(&p.bitmap_data));
                                picture.0.lock().unwrap().pointer = Some(update.clone());
                                shared.send_updates(vec![update]);
                            }
                            ActiveStageOutput::PointerHidden => shared.send_updates(vec![DisplayUpdate::HidePointer]),
                            ActiveStageOutput::PointerDefault => shared.send_updates(vec![DisplayUpdate::DefaultPointer]),
                            // Its own pointer moves, UDP offers, network checks: nothing for the app.
                            ActiveStageOutput::PointerPosition { .. } | ActiveStageOutput::MultitransportRequest(_)
                            | ActiveStageOutput::AutoDetect(_) => {}
                            ActiveStageOutput::Terminate(reason) => return Ok::<String, anyhow::Error>(format!("the computer ended it: {}", reason.description())),
                            ActiveStageOutput::DeactivateAll => return Ok("the computer restarted its screen (a new connection is needed)".to_owned()),
                        }
                    }
                }
                Some(message) = clip_rx.recv() => send_clipboard(&mut stage, &mut writer, message).await?,
                Some(event) = input.recv() => {
                    let mut events = vec![event];
                    while let Ok(e) = input.try_recv() {
                        events.push(e);
                    }
                    for out in stage.process_fastpath_input(&mut image, &events)? {
                        if let ActiveStageOutput::ResponseFrame(f) = out {
                            writer.write_all(&f).await?;
                        }
                    }
                }
            }
        }
    };
    let why = tokio::select! {
        r = server.run_connection(stream) => match r {
            Ok(()) => "the app closed it".to_owned(),
            Err(e) => format!("the app's connection ended: {e:#}"),
        },
        e = session => match e {
            Ok(why) => why,
            Err(e) => format!("{e:#}"),
        },
    };
    stop.store(true, Ordering::SeqCst);
    picture.1.notify_one();
    let _ = pictures.join();
    drop(hub); // the sound connection ends with the console
    Ok(why)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_computer_is_asked_for_the_apps_screen_within_limits() {
        assert_eq!(remote_size(None, None), REMOTE_SIZE);
        assert_eq!(remote_size(Some(0), Some(1080)), REMOTE_SIZE);
        // The S22 lying down, and a laptop: as they are (the width to a multiple of 4).
        assert_eq!(remote_size(Some(2340), Some(1080)), (2340, 1080));
        assert_eq!(remote_size(Some(1366), Some(768)), (1364, 768));
        // A 4K monitor: in proportion, within the largest.
        assert_eq!(remote_size(Some(3840), Some(2160)), (2560, 1440));
        // Too small: the smallest.
        assert_eq!(remote_size(Some(640), Some(480)), (800, 600));
    }

    #[test]
    fn remote_desktop_pieces_are_pasted_corners_included() {
        let mut p = Picture::new(4, 3);
        p.dirty = false;
        // IronRDP's image, 4×3, each pixel its own number.
        let src: Vec<u8> = (0..12u8).flat_map(|i| [i, i, i, 0]).collect();
        p.paste(&src, 4, 1, 1, 2, 2);
        assert!(p.dirty);
        let at = |p: &Picture, x: usize, y: usize| p.data[(y * 4 + x) * 4];
        assert_eq!((at(&p, 0, 1), at(&p, 1, 1), at(&p, 2, 1), at(&p, 3, 1)), (0, 5, 6, 0));
        assert_eq!((at(&p, 1, 2), at(&p, 2, 2), at(&p, 1, 0)), (9, 10, 0));
        // Past the picture's edge: cut to it, nothing written outside.
        p.paste(&src, 4, 3, 0, 9, 0);
        assert_eq!(at(&p, 3, 0), 3);
    }

    #[test]
    fn pieces_draw_into_the_picture() {
        let mut p = Picture::new(4, 2);
        p.dirty = false;
        p.apply(Op::Raw { x: 1, y: 0, w: 2, h: 1, data: vec![1, 1, 1, 0, 2, 2, 2, 0] });
        assert!(p.dirty);
        assert_eq!(&p.data[4..12], &[1, 1, 1, 0, 2, 2, 2, 0]);
        p.apply(Op::Copy { sx: 1, sy: 0, x: 2, y: 1, w: 2, h: 1 });
        assert_eq!(&p.data[16 + 8..16 + 16], &[1, 1, 1, 0, 2, 2, 2, 0]);
        // Outside the picture: left alone.
        p.apply(Op::Raw { x: 3, y: 0, w: 2, h: 1, data: vec![9; 8] });
        assert_eq!(&p.data[12..16], &[0; 4]);
        p.apply(Op::Size { w: 3, h: 3 });
        assert_eq!((p.width, p.height, p.data.len()), (3, 3, 36));
        // The encoder gets an even size.
        let f = p.frame();
        assert_eq!((f.width, f.height, f.stride, f.data.len()), (2, 2, 8, 16));
    }

    #[test]
    fn the_pointer_goes_bottom_up_and_none_hides_it() {
        let bgra = [1, 1, 1, 255, 2, 2, 2, 255];
        match pointer(0, 1, 1, 2, &bgra) {
            DisplayUpdate::RGBAPointer(p) => {
                assert_eq!((p.width, p.height, p.hot_x, p.hot_y), (1, 2, 0, 1));
                assert_eq!(p.data, [2, 2, 2, 255, 1, 1, 1, 255]);
            }
            other => panic!("{other:?}"),
        }
        assert!(matches!(pointer(0, 0, 0, 0, &[]), DisplayUpdate::HidePointer));
    }

    #[tokio::test]
    async fn the_wheel_adds_up_to_notches() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut i = ConsoleInject {
            out: Out::ws(tx), ext_keys: Arc::new(AtomicBool::new(true)), buttons: 0, at: (5, 6), wheel: 0, shift: 0, caps: false, clip: None,
        };
        i.wheel(60);
        assert!(rx.try_recv().is_err());
        i.wheel(60);
        // One notch up: pressed (bit 3) and let go, at the pointer's place (each a masked frame).
        let unmask = |f: Vec<u8>| -> Vec<u8> { f[6..].iter().enumerate().map(|(n, b)| b ^ f[2 + n % 4]).collect() };
        assert_eq!(unmask(rx.recv().await.unwrap()), rfb::pointer_event(8, 5, 6));
        assert_eq!(unmask(rx.recv().await.unwrap()), rfb::pointer_event(0, 5, 6));
    }

    /// Shift + O goes as the symbol «O» (QEMU would turn Caps Lock on for an «o» with Shift down); Caps Lock
    /// from the app turns letters the other way; a character that needs Shift gets one around it.
    #[tokio::test]
    async fn keys_go_as_what_they_type() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut i = ConsoleInject {
            out: Out::ws(tx), ext_keys: Arc::new(AtomicBool::new(true)), buttons: 0, at: (0, 0), wheel: 0, shift: 0, caps: false, clip: None,
        };
        let unmask = |f: Vec<u8>| -> Vec<u8> { f[6..].iter().enumerate().map(|(n, b)| b ^ f[2 + n % 4]).collect() };
        let mut next = || unmask(rx.try_recv().unwrap());
        let press = |i: &mut ConsoleInject, code| i.key(KeyboardEvent::Pressed { code, extended: false });
        let release = |i: &mut ConsoleInject, code| i.key(KeyboardEvent::Released { code, extended: false });
        press(&mut i, 0x2A);
        press(&mut i, 0x18);
        release(&mut i, 0x18);
        release(&mut i, 0x2A);
        press(&mut i, 0x18);
        press(&mut i, 0x02);
        assert_eq!(next(), rfb::ext_key_event(true, 0xFFE1, 0x2A));
        assert_eq!(next(), rfb::ext_key_event(true, u32::from(b'O'), 0x18));
        assert_eq!(next(), rfb::ext_key_event(false, u32::from(b'O'), 0x18));
        assert_eq!(next(), rfb::ext_key_event(false, 0xFFE1, 0x2A));
        assert_eq!(next(), rfb::ext_key_event(true, u32::from(b'o'), 0x18));
        assert_eq!(next(), rfb::ext_key_event(true, u32::from(b'1'), 0x02));

        // Caps Lock on in the app: a letter is uppercase, a digit stays.
        i.key(KeyboardEvent::Synchronize(caps_on()));
        press(&mut i, 0x18);
        press(&mut i, 0x02);
        assert_eq!(next(), rfb::ext_key_event(true, u32::from(b'O'), 0x18));
        assert_eq!(next(), rfb::ext_key_event(true, u32::from(b'1'), 0x02));

        // A character that needs Shift: Shift around it.
        i.key(KeyboardEvent::UnicodePressed(u16::from(b'?')));
        assert_eq!(next(), rfb::ext_key_event(true, 0xFFE1, 0x2A));
        assert_eq!(next(), rfb::key_event(true, u32::from(b'?')));
        assert_eq!(next(), rfb::ext_key_event(false, 0xFFE1, 0x2A));
        assert!(rx.try_recv().is_err());
    }

    fn caps_on() -> ironrdp_pdu::input::fast_path::SynchronizeFlags {
        ironrdp_pdu::input::fast_path::SynchronizeFlags::CAPS_LOCK
    }
}
