//! One connection to a remote computer (M3): through the tailnet (or plain TCP, for tests and for the
//! local network), RDP over TLS, the graphics channel with a decoder per screen (`gfx`), the pointer, and
//! the app's mouse and keyboard back.
//!
//! Each session runs on its own thread, in a small runtime of its own: reading from the network, the app's
//! input and the decoders' "done" all meet in one `select!`, so nothing waits on anything else. (IronRDP's
//! connection future is not `Send`, so it cannot move between the threads of a shared runtime.)

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{Context as _, Result};
use ironrdp_async::FramedWrite as _;
use ironrdp_connector::{ClientConnector, Credentials, DesktopSize, ServerName};
use ironrdp_dvc::{DrdynvcClient, DvcClientProcessor, DvcMessage, DvcProcessor};
use ironrdp_echo::client::EchoClient;
use ironrdp_graphics::image_processing::PixelFormat;
use ironrdp_graphics::pointer::DecodedPointer;
use ironrdp_pdu::gcc::KeyboardType;
use ironrdp_pdu::input::fast_path::FastPathInputEvent;
use ironrdp_pdu::rdp::capability_sets::MajorPlatformType;
use ironrdp_pdu::rdp::client_info::{PerformanceFlags, TimezoneInfo};
use ironrdp_session::image::DecodedImage;
use ironrdp_session::{ActiveStage, ActiveStageBuilder, ActiveStageOutput};
use ironrdp_tokio::{TokioFramed, split_tokio_framed};
use serde_json::json;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::mpsc;

use ironrdp_cliprdr::backend::ClipboardMessage;
use ironrdp_cliprdr::pdu::{ClipboardFormat, ClipboardFormatId};
use ironrdp_cliprdr::CliprdrClient;

use crate::audio::{Audio, AudioTo};
use crate::clipboard;
use crate::decode::{Decoders, Done, OnNeedKey, OnPicture};
use crate::events::Events;
use crate::gfx::{Core, Gfx};
use crate::record::{RecordSlot, Recorder, Saved};
use crate::screens::Screens;

/// The name the agent's certificate is made out to.
const SERVER_NAME: &str = "portlight-agent";

/// Where to connect.
#[derive(Debug, Clone)]
pub enum Target {
    /// "host:port" on the tailnet (the normal way).
    Tailnet(String),
    /// "address:port" over plain TCP: tests, and computers on the same network.
    Tcp(String),
    /// A screen the agent at `agent` (its tailnet address) bridges to (M11): a Proxmox guest's console, or a
    /// computer without the agent.
    Console { agent: String, target: pl_proto::ConsoleTarget },
}

/// What the app asks of a running session.
pub enum Command {
    Input(Vec<FastPathInputEvent>),
    /// The app's clipboard now holds this text: tell the remote computer.
    Clipboard(String),
    /// The app shows the screens (true) or not (false: the Android app in the background). Hidden, the
    /// computer sends no pictures; shown again, it sends whole ones (RDP Suppress Output, our agent).
    Display(bool),
    /// A decoder needs a whole picture (a key frame) to go on: the pictures are hidden for a moment and
    /// shown again, and the computer starts over.
    NeedKey,
    Close,
}

/// How long the pictures stay hidden when a whole one is asked for: the agent looks at the switch once per
/// frame (30 a second), so it sees it.
const KEY_PAUSE: std::time::Duration = std::time::Duration::from_millis(300);

/// The agent's sign of life comes every few seconds (the ECHO channel); this long without one, the connection is
/// gone (its agent restarted, the computer went away) and the app says so at once, not at the user's next move
/// (ΓΝΩΣΤΑ-BUG 23/11/2026). Armed by the first sign: an agent from before sends none.
const SILENCE: std::time::Duration = std::time::Duration::from_secs(12);

/// Answers the agent's ECHO requests, as IronRDP's own client does, and notes when the last one came.
struct Heartbeat {
    echo: EchoClient,
    heard: Arc<Mutex<Option<std::time::Instant>>>,
}

ironrdp_core::impl_as_any!(Heartbeat);

impl DvcProcessor for Heartbeat {
    fn channel_name(&self) -> &str {
        self.echo.channel_name()
    }

    fn start(&mut self, channel_id: u32) -> ironrdp_pdu::PduResult<Vec<DvcMessage>> {
        self.echo.start(channel_id)
    }

    fn process(&mut self, channel_id: u32, payload: &[u8]) -> ironrdp_pdu::PduResult<Vec<DvcMessage>> {
        *self.heard.lock().unwrap() = Some(std::time::Instant::now());
        self.echo.process(channel_id, payload)
    }
}

impl DvcClientProcessor for Heartbeat {}

/// Whether the agent has gone silent: it gave a sign once, and none for longer than `limit`.
fn gone_silent(heard: Option<std::time::Instant>, limit: std::time::Duration) -> bool {
    heard.is_some_and(|at| at.elapsed() > limit)
}

/// The remote pointer: its picture (RGBA, straight alpha) and whether it shows. The app draws it over the
/// screens at the mouse position; a new picture gets a new `seq`.
#[derive(Default)]
pub struct Pointer {
    pub seq: u64,
    pub image: Option<Arc<DecodedPointer>>,
    pub visible: bool,
}

#[derive(Default, Clone, Copy)]
struct SurfaceStats {
    pictures: u64,
    failed: u64,
    ms: f64,
    worst_ms: f64,
}

#[derive(Default)]
struct Stats {
    bytes_in: u64,
    by_surface: std::collections::BTreeMap<u16, SurfaceStats>,
}

/// Told whenever a screen has a new picture (from the decoders' threads).
pub type PictureFn = Box<dyn Fn(u16) + Send + Sync>;

/// What the session shares with the app.
pub struct Shared {
    pub screens: Arc<Screens>,
    pub events: Arc<Events>,
    pub pointer: Mutex<Pointer>,
    /// The computer's sound and this device's microphone, once connected through the tailnet.
    pub audio: Mutex<Option<Arc<Audio>>>,
    /// The recording, while there is one (M14), and after it ended until the app asks what it left.
    pub record: RecordSlot,
    /// Set: the pictures are not decoded (a tab behind that is being recorded).
    pub decode_off: Arc<AtomicBool>,
    on_picture: Mutex<Option<PictureFn>>,
    stats: Mutex<Stats>,
}

impl Shared {
    fn new() -> Self {
        Self {
            screens: Arc::new(Screens::default()),
            events: Arc::new(Events::default()),
            pointer: Mutex::new(Pointer::default()),
            audio: Mutex::new(None),
            record: Arc::new(Mutex::new(None)),
            decode_off: Arc::new(AtomicBool::new(false)),
            on_picture: Mutex::new(None),
            stats: Mutex::new(Stats::default()),
        }
    }

    /// Called (from a decoder's thread) whenever a screen has a new picture: the app's texture.
    pub fn set_on_picture(&self, f: Option<PictureFn>) {
        *self.on_picture.lock().unwrap() = f;
    }

    fn picture_ready(&self, surface: u16) {
        if let Some(f) = self.on_picture.lock().unwrap().as_ref() {
            f(surface);
        }
    }

    fn count(&self, done: &Done) {
        let mut s = self.stats.lock().unwrap();
        let e = s.by_surface.entry(done.surface).or_default();
        if done.ok {
            e.pictures += 1;
        } else {
            e.failed += 1;
        }
        e.ms += done.ms;
        e.worst_ms = e.worst_ms.max(done.ms);
    }

    /// Counters since the last call (they start again from zero): bytes in, and for each screen the
    /// pictures decoded, the failed ones, and decode times.
    pub fn take_stats(&self) -> serde_json::Value {
        let s = std::mem::take(&mut *self.stats.lock().unwrap());
        let screens: Vec<_> = s
            .by_surface
            .iter()
            .map(|(id, v)| {
                let avg = if v.pictures + v.failed > 0 { v.ms / (v.pictures + v.failed) as f64 } else { 0.0 };
                json!({"surface": id, "pictures": v.pictures, "failed": v.failed, "decode_ms": avg, "worst_ms": v.worst_ms})
            })
            .collect();
        let audio = self.audio.lock().unwrap().as_ref().map(|a| a.stats());
        json!({"bytes_in": s.bytes_in, "screens": screens, "audio": audio})
    }
}

/// A session: it connects in the background and reports through `events`.
pub struct Session {
    shared: Arc<Shared>,
    commands: mpsc::UnboundedSender<Command>,
    thread: std::thread::JoinHandle<()>,
    /// The computer's agent, through the tailnet (its address): told while a recording goes (M14).
    agent: Option<(String, Arc<pl_tailnet::Tailnet>)>,
}

/// Choices for a session.
#[derive(Debug, Clone)]
pub struct Options {
    /// Asked for at connection; the agent sends its own screens whatever this says.
    pub width: u16,
    pub height: u16,
    /// Reaching the computer, RDP and TLS together take at most this, then the tab says so (03/12/2026: no
    /// limit after the tailnet's own 15 s, and a tab could say "Connecting…" forever).
    pub connect_limit: std::time::Duration,
}

/// The tailnet gives up reaching a computer after 15 s; RDP and TLS take a second or two, more over a relay.
pub const CONNECT_LIMIT: std::time::Duration = std::time::Duration::from_secs(30);

impl Default for Options {
    fn default() -> Self {
        Self { width: 1920, height: 1080, connect_limit: CONNECT_LIMIT }
    }
}

/// What a panic said, for the tab.
fn panic_text(p: &(dyn std::any::Any + Send)) -> String {
    p.downcast_ref::<&str>().map(|s| (*s).to_owned()).or_else(|| p.downcast_ref::<String>().cloned()).unwrap_or_else(|| "a panic".to_owned())
}

/// Whether the agent at `host` has a viewer that came after this connection began (`on` ago): the agent closes
/// the older viewer at once, without a word, when a newer one connects (25/11/2026).
fn replaced_by_another(tn: &pl_tailnet::Tailnet, host: &str, on: std::time::Duration) -> bool {
    let newer = |age: u64| age < on.as_millis() as u64;
    match crate::ask_agent(tn, host) {
        Ok(info) => info.viewer_age_ms.is_some_and(newer),
        Err(_) => false,
    }
}

impl Session {
    /// Start connecting to `target`. `tailnet` is needed for `Target::Tailnet`.
    pub fn open(target: Target, tailnet: Option<Arc<pl_tailnet::Tailnet>>, options: Options) -> Self {
        let shared = Arc::new(Shared::new());
        let helper = match (&target, &tailnet) {
            (Target::Tailnet(addr), Some(tn)) => addr.rsplit_once(':').map(|(h, _)| (h.to_owned(), Arc::clone(tn))),
            _ => None,
        };
        let (tx, rx) = mpsc::unbounded_channel();
        let s = Arc::clone(&shared);
        let thread = std::thread::Builder::new()
            .name("pl-session".to_owned())
            .spawn({
                let tx = tx.clone();
                move || {
                s.events.push(json!({"event": "connecting"}));
                // For a connection that ends without a word: did another device take this computer's screen?
                let agent = match (&target, &tailnet) {
                    (Target::Tailnet(addr), Some(tn)) => addr.rsplit_once(':').map(|(h, _)| (h.to_owned(), Arc::clone(tn))),
                    _ => None,
                };
                let began = std::time::Instant::now();
                let need_key: OnNeedKey = Arc::new(move || {
                    let _ = tx.send(Command::NeedKey);
                });
                // A panic in the connection must not leave the tab saying "Connecting…" forever (03/12/2026: a
                // failed line on a dead output did): it ends as an error the tab shows.
                let ended = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .map_err(anyhow::Error::from)
                        .and_then(|rt| {
                            let ended = rt.block_on(run(&s, target, tailnet, options, rx, need_key));
                            // Not waiting for a dial that outlived the connection's time limit: the tailnet's own
                            // call can take a minute and more for a device that is off (03/12/2026, Windows: 75 s
                            // after a 30 s limit). It ends by itself in the background.
                            rt.shutdown_background();
                            ended
                        })
                }))
                .unwrap_or_else(|p| Err(anyhow::anyhow!("the connection stopped on an internal error: {}", panic_text(&*p))));
                if let Some(audio) = s.audio.lock().unwrap_or_else(|e| e.into_inner()).take() {
                    audio.close();
                }
                // A recording ends with the connection, whole (the app asks what it left).
                if let Some(r) = s.record.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                    r.stop();
                }
                s.events.push(match ended {
                    Ok(reason) => json!({"event": "closed", "reason": reason}),
                    Err(e) => {
                        let replaced = agent.as_ref().is_some_and(|(host, tn)| replaced_by_another(tn, host, began.elapsed()));
                        json!({"event": "closed", "error": format!("{e:#}"), "replaced": replaced})
                    }
                });
            }})
            .expect("a thread for the session");
        Self { shared, commands: tx, thread, agent: helper }
    }

    pub fn shared(&self) -> &Arc<Shared> {
        &self.shared
    }

    pub fn input(&self, events: Vec<FastPathInputEvent>) {
        let _ = self.commands.send(Command::Input(events));
    }

    /// The app's clipboard text, for the remote computer.
    pub fn offer_clipboard(&self, text: String) {
        let _ = self.commands.send(Command::Clipboard(text));
    }

    /// The app shows the screens now, or not (see `Command::Display`).
    pub fn display(&self, on: bool) {
        let _ = self.commands.send(Command::Display(on));
    }

    /// Whole pictures from the computer now (a key frame on every screen).
    pub fn need_key(&self) {
        let _ = self.commands.send(Command::NeedKey);
    }

    /// Start recording into `dir` (M14): a file per screen, named after `name`. It begins at the whole pictures
    /// asked for now.
    pub fn record(&self, dir: &std::path::Path, name: &str) -> Result<()> {
        let mut slot = self.shared.record.lock().unwrap();
        if let Some(r) = slot.as_ref()
            && r.recording()
        {
            anyhow::bail!("already recording");
        }
        let sound = self.shared.audio.lock().unwrap().is_some();
        let recorder = Recorder::start(dir, name, Arc::clone(&self.shared.screens), Arc::clone(&self.shared.events), sound)?;
        *slot = Some(Arc::clone(&recorder));
        drop(slot);
        self.need_key();
        // The agent helps (M14: whole pictures regularly, the pointer drawn in), told again every 10 s while it
        // goes, and "off" at the end. An agent from before says no, and the recording goes on without its help.
        if let Some((host, tn)) = self.agent.clone() {
            let _ = std::thread::Builder::new().name("pl-record-agent".into()).spawn(move || {
                let tell = |on: bool| crate::work::ask(&*tn, &host, &pl_proto::WorkRequest::Recording { on });
                while recorder.recording() {
                    if let Err(e) = tell(true) {
                        log!("[record] the agent does not help: {e:#}");
                        return;
                    }
                    for _ in 0..100 {
                        if !recorder.recording() {
                            break;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(100));
                    }
                }
                let _ = tell(false);
            });
        }
        Ok(())
    }

    /// End the recording: what it left (none when there was none).
    pub fn stop_recording(&self) -> Option<Saved> {
        let r = self.shared.record.lock().unwrap().take()?;
        Some(r.stop())
    }

    /// Decode the pictures (true), or only let the recording have them (false, a tab behind). Decoding again
    /// starts from whole pictures, asked for now.
    pub fn set_decode(&self, on: bool) {
        let was_off = self.shared.decode_off.swap(!on, Ordering::Relaxed);
        if on && was_off {
            self.need_key();
        }
    }

    /// Whether the computer's sound plays here (false: it still comes, for the recording).
    pub fn set_play(&self, on: bool) {
        if let Some(a) = self.shared.audio.lock().unwrap().as_ref() {
            a.set_play(on);
        }
    }

    /// Say goodbye to the server and end; the "closed" event follows.
    pub fn close(&self) {
        let _ = self.commands.send(Command::Close);
    }

    pub fn is_finished(&self) -> bool {
        self.thread.is_finished()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.commands.send(Command::Close);
    }
}

/// A connection the session can run on.
trait Stream: AsyncRead + AsyncWrite + Unpin + Send + Sync {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send + Sync> Stream for T {}

async fn connect(target: Target, tailnet: Option<Arc<pl_tailnet::Tailnet>>) -> Result<Box<dyn Stream>> {
    match target {
        Target::Console { agent, target } => {
            let address = format!("{agent}:{}", pl_proto::AGENT_CONSOLE_PORT);
            let mut stream = Box::pin(connect(Target::Tailnet(address), tailnet)).await?;
            open_console(&mut stream, &target).await?;
            Ok(stream)
        }
        Target::Tcp(addr) => {
            let s = tokio::net::TcpStream::connect(&addr).await.with_context(|| format!("connect to {addr}"))?;
            s.set_nodelay(true)?;
            Ok(Box::new(s))
        }
        #[cfg(unix)]
        Target::Tailnet(addr) => {
            let tn = tailnet.context("not in the tailnet yet")?;
            let what = addr.clone();
            let fd = tokio::task::spawn_blocking(move || tn.dial(&addr)).await?.with_context(|| format!("reach {what}"))?;
            let s = std::os::unix::net::UnixStream::from(fd);
            s.set_nonblocking(true)?;
            Ok(Box::new(tokio::net::UnixStream::from_std(s)?))
        }
        #[cfg(not(unix))]
        Target::Tailnet(addr) => {
            let tn = tailnet.context("not in the tailnet yet")?;
            let what = addr.clone();
            let s = tokio::task::spawn_blocking(move || tn.dial(&addr)).await?.with_context(|| format!("reach {what}"))?;
            s.set_nonblocking(true)?;
            Ok(Box::new(tokio::net::TcpStream::from_std(s)?))
        }
    }
}

/// Ask the bridge for the console, before RDP: the target as a JSON line, its answer a JSON line.
async fn open_console(stream: &mut Box<dyn Stream>, target: &pl_proto::ConsoleTarget) -> Result<()> {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    let mut line = serde_json::to_vec(target)?;
    line.push(b'\n');
    stream.write_all(&line).await?;
    stream.flush().await?;
    // Byte by byte: what follows the answer is RDP's.
    let mut answer = Vec::new();
    loop {
        let b = stream.read_u8().await.context("the bridge closed the connection (an agent from before consoles?)")?;
        if b == b'\n' {
            break;
        }
        answer.push(b);
        if answer.len() > 64 * 1024 {
            anyhow::bail!("the bridge's answer is too long");
        }
    }
    let reply: pl_proto::WorkReply = serde_json::from_slice(&answer).context("the bridge's answer")?;
    if !reply.ok {
        anyhow::bail!("{}", reply.error.unwrap_or_else(|| "the console did not open".to_owned()));
    }
    Ok(())
}

async fn run(shared: &Arc<Shared>, target: Target, tailnet: Option<Arc<pl_tailnet::Tailnet>>, options: Options,
             mut commands: mpsc::UnboundedReceiver<Command>, need_key: OnNeedKey) -> Result<String> {
    // How long each step takes, in the log and in the "connected" event (19/11/2026: one connect was slow).
    let started = std::time::Instant::now();
    // The sound has a connection of its own, to the same computer (only through the tailnet).
    let audio_to = match (&target, &tailnet) {
        (Target::Tailnet(addr), Some(tn)) => addr.rsplit_once(':').map(|(host, _)| AudioTo::Tailnet(host.to_owned(), Arc::clone(tn))),
        // A computer without the agent: from the bridge, on a connection of its own too (a Proxmox console has none,
        // nor has a computer's VNC server).
        (Target::Console { agent, target: pl_proto::ConsoleTarget::Remote { computer, sound, .. } }, Some(tn)) if *sound != Some(false) =>
            Some(AudioTo::Bridge(agent.clone(), Arc::clone(tn), computer.clone())),
        // Tests: an agent with `--lan-test` has the sound at its RDP port + 3.
        (Target::Tcp(addr), _) => addr
            .rsplit_once(':')
            .and_then(|(host, port)| port.parse::<u16>().ok().map(|p| AudioTo::Tcp(format!("{host}:{}", p.wrapping_add(3))))),
        _ => None,
    };
    let (done_tx, mut done_rx) = mpsc::unbounded_channel();
    let on_picture: OnPicture = {
        let s = Arc::clone(shared);
        Arc::new(move |surface| s.picture_ready(surface))
    };
    let mut core = Core::new(Decoders::new(done_tx, on_picture, need_key).skipping(Arc::clone(&shared.decode_off)),
                             Arc::clone(&shared.screens), Arc::clone(&shared.events));
    core.record = Arc::clone(&shared.record);
    let core = Arc::new(Mutex::new(core));
    let heard = Arc::new(Mutex::new(None));
    let drdynvc = DrdynvcClient::new()
        .with_dynamic_channel(Gfx::new(Arc::clone(&core)))
        .with_dynamic_channel(Heartbeat { echo: EchoClient::new(), heard: Arc::clone(&heard) });
    let (clip_tx, mut clip_rx) = mpsc::unbounded_channel::<ClipboardMessage>();
    let local = Arc::new(Mutex::new(clipboard::Local::default()));
    let cliprdr = CliprdrClient::new(Box::new(clipboard::Backend::new(Arc::clone(&local), Arc::clone(&shared.events), clip_tx)));

    let limit = options.connect_limit;
    let (framed, result, reached_ms) = tokio::time::timeout(limit, async {
        let stream = connect(target, tailnet).await?;
        let reached_ms = started.elapsed().as_millis() as u64;
        let mut framed = TokioFramed::new(stream);
        // The client's own address goes into the Client Info PDU only; through the tailnet there is none to give.
        let mut connector = ClientConnector::new(config(&options), "0.0.0.0:0".parse()?)
            .with_static_channel(drdynvc)
            .with_static_channel(cliprdr);
        let should_upgrade = ironrdp_async::connect_begin(&mut framed, &mut connector).await.context("RDP negotiation")?;
        let tls = tls_upgrade(framed.into_inner_no_leftover()).await?;
        let upgraded = ironrdp_async::mark_as_upgraded(should_upgrade, &mut connector);
        let mut framed = TokioFramed::new(tls);
        // No NLA with our agent (the tailnet decides who may connect), so no server key for CredSSP.
        let result = ironrdp_async::connect_finalize(upgraded, connector, &mut framed, &mut NoNetwork,
                                                     ServerName::new(SERVER_NAME), Vec::new(), None)
            .await
            .context("RDP connection")?;
        anyhow::Ok((framed, result, reached_ms))
    })
    .await
    .map_err(|_| anyhow::anyhow!("connecting timed out: no answer from the computer in {} s", limit.as_secs()))??;
    let (w, h) = (result.desktop_size.width, result.desktop_size.height);
    let total_ms = started.elapsed().as_millis() as u64;
    log!("[session] connected in {total_ms} ms: reached the computer in {reached_ms} ms, RDP and TLS {} ms",
              total_ms - reached_ms);
    shared.events.push(json!({"event": "connected", "width": w, "height": h, "ms": total_ms, "reach_ms": reached_ms}));
    if let Some(to) = audio_to {
        *shared.audio.lock().unwrap() = Some(Audio::start(to, Arc::clone(&shared.events), Arc::clone(&shared.record)));
    }

    // Legacy bitmap updates would land here; our agent sends only the graphics channel. The memory is only
    // reserved, not touched, until something is drawn into it.
    let mut image = DecodedImage::new(PixelFormat::RgbA32, w, h);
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
    let (mut reader, mut writer) = split_tokio_framed(framed);
    // Whether the app shows the screens, and when pictures hidden for a whole one are shown again.
    let mut shown = true;
    let mut key_pause: Option<tokio::time::Instant> = None;
    let mut tick = tokio::time::interval(std::time::Duration::from_secs(1));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        tokio::select! {
            _ = tick.tick() => {
                if gone_silent(*heard.lock().unwrap(), SILENCE) {
                    anyhow::bail!("no sign from the computer for {} s: the connection is gone", SILENCE.as_secs());
                }
            }
            read = reader.read_pdu() => {
                let (action, payload) = read.context("read")?;
                shared.stats.lock().unwrap().bytes_in += payload.len() as u64;
                for out in stage.process(&mut image, action, &payload)? {
                    match out {
                        ActiveStageOutput::ResponseFrame(f) => writer.write_all(&f).await?,
                        ActiveStageOutput::Terminate(reason) => return Ok(reason.description()),
                        ActiveStageOutput::PointerBitmap(p) => {
                            let mut ptr = shared.pointer.lock().unwrap();
                            ptr.seq += 1;
                            ptr.image = Some(p);
                            ptr.visible = true;
                            shared.events.push(json!({"event": "pointer", "seq": ptr.seq}));
                        }
                        ActiveStageOutput::PointerHidden => {
                            shared.pointer.lock().unwrap().visible = false;
                            shared.events.push(json!({"event": "pointer_hidden"}));
                        }
                        ActiveStageOutput::PointerDefault => {
                            let mut ptr = shared.pointer.lock().unwrap();
                            ptr.seq += 1;
                            ptr.image = None;
                            ptr.visible = true;
                            shared.events.push(json!({"event": "pointer_default"}));
                        }
                        ActiveStageOutput::PointerPosition { x, y } => {
                            shared.events.push(json!({"event": "pointer_position", "x": x, "y": y}));
                        }
                        _ => {}
                    }
                }
            }
            command = commands.recv() => match command {
                Some(Command::Input(events)) => {
                    // In order; a relative mouse event (middle, back, forward) as our own frame (`input::rel_frame`).
                    let mut run = Vec::new();
                    for e in events {
                        if let FastPathInputEvent::MouseEventRel(pdu) = e {
                            send_input(&mut stage, &mut image, &mut writer, &run).await?;
                            run.clear();
                            writer.write_all(&crate::input::rel_frame(&pdu)).await?;
                        } else {
                            run.push(e);
                        }
                    }
                    send_input(&mut stage, &mut image, &mut writer, &run).await?;
                }
                Some(Command::Clipboard(text)) => {
                    local.lock().unwrap().text = Some(text);
                    let formats = vec![ClipboardFormat::new(ClipboardFormatId::CF_UNICODETEXT)];
                    send_clipboard(&mut stage, &mut writer, ClipboardMessage::SendInitiateCopy(formats)).await?;
                }
                Some(Command::Display(on)) => {
                    shown = on;
                    key_pause = None;
                    send_display(&stage, &mut writer, on.then_some((w, h))).await?;
                }
                Some(Command::NeedKey) => {
                    if shown && key_pause.is_none() {
                        send_display(&stage, &mut writer, None).await?;
                        key_pause = Some(tokio::time::Instant::now() + KEY_PAUSE);
                    }
                }
                Some(Command::Close) | None => {
                    for out in stage.graceful_shutdown()? {
                        if let ActiveStageOutput::ResponseFrame(f) = out {
                            writer.write_all(&f).await?;
                        }
                    }
                    return Ok("closed by the app".to_owned());
                }
            },
            Some(message) = clip_rx.recv() => {
                send_clipboard(&mut stage, &mut writer, message).await?;
            }
            () = async { tokio::time::sleep_until(key_pause.unwrap()).await }, if key_pause.is_some() => {
                key_pause = None;
                if shown {
                    send_display(&stage, &mut writer, Some((w, h))).await?;
                }
            }
            Some(done) = done_rx.recv() => {
                shared.count(&done);
                let (ack, channel) = {
                    let mut c = core.lock().unwrap();
                    (c.decoded(done), c.channel_id)
                };
                if let (Some(ack), Some(channel)) = (ack, channel) {
                    let messages = ironrdp_dvc::encode_dvc_messages(channel, vec![ack], ironrdp_svc::ChannelFlags::empty())?;
                    let bytes = stage.encode_dvc_messages(messages)?;
                    writer.write_all(&bytes).await?;
                }
            }
        }
    }
}

/// Input events through IronRDP's own encoding (nothing for none).
async fn send_input<W: ironrdp_async::FramedWrite>(stage: &mut ActiveStage, image: &mut DecodedImage, writer: &mut W,
                                                   events: &[FastPathInputEvent]) -> Result<()> {
    for out in stage.process_fastpath_input(image, events)? {
        if let ActiveStageOutput::ResponseFrame(f) = out {
            writer.write_all(&f).await?;
        }
    }
    Ok(())
}

/// Suppress Output: the pictures of the whole desktop (`w`×`h`) are wanted again, or (`None`) not for now.
async fn send_display<W: ironrdp_async::FramedWrite>(stage: &ActiveStage, writer: &mut W, desktop: Option<(u16, u16)>)
                                                     -> Result<()> {
    use ironrdp_pdu::geometry::InclusiveRectangle;
    use ironrdp_pdu::rdp::headers::ShareDataPdu;
    use ironrdp_pdu::rdp::suppress_output::SuppressOutputPdu;
    let desktop_rect = desktop.map(|(w, h)| InclusiveRectangle {
        left: 0,
        top: 0,
        right: w.saturating_sub(1),
        bottom: h.saturating_sub(1),
    });
    let mut buf = ironrdp_core::WriteBuf::new();
    stage.encode_static(&mut buf, ShareDataPdu::SuppressOutput(SuppressOutputPdu { desktop_rect }))?;
    writer.write_all(buf.filled()).await?;
    Ok(())
}

/// What the clipboard wants sent, on the clipboard channel.
async fn send_clipboard<W: ironrdp_async::FramedWrite>(stage: &mut ActiveStage, writer: &mut W, message: ClipboardMessage)
                                                    -> Result<()> {
    let Some(cliprdr) = stage.get_svc_processor_mut::<CliprdrClient>() else { return Ok(()) };
    let messages = match message {
        ClipboardMessage::SendInitiateCopy(formats) => cliprdr.initiate_copy(&formats),
        ClipboardMessage::SendFormatData(data) => cliprdr.submit_format_data(data),
        ClipboardMessage::SendInitiatePaste(format) => cliprdr.initiate_paste(format),
        ClipboardMessage::Error(e) => {
            log!("[clipboard] {e}");
            return Ok(());
        }
        _ => return Ok(()), // files: later
    }
    ;
    // The clipboard is a convenience: a refusal there must never end the session.
    let messages = match messages {
        Ok(m) => m,
        Err(e) => {
            log!("[clipboard] {e}");
            return Ok(());
        }
    };
    let bytes = match stage.process_svc_processor_messages(messages) {
        Ok(b) => b,
        Err(e) => {
            log!("[clipboard] {e}");
            return Ok(());
        }
    };
    writer.write_all(&bytes).await?;
    Ok(())
}

fn config(options: &Options) -> ironrdp_connector::Config {
    ironrdp_connector::Config {
        desktop_size: DesktopSize { width: options.width, height: options.height },
        desktop_scale_factor: 0,
        enable_tls: true,
        enable_credssp: false,
        // Our agent asks for no password: the tailnet says who may connect.
        credentials: Credentials::UsernamePassword { username: "portlight".to_owned(), password: String::new() },
        domain: None,
        client_build: 0,
        client_name: "portlight".to_owned(),
        keyboard_type: KeyboardType::IbmEnhanced,
        keyboard_subtype: 0,
        keyboard_functional_keys_count: 12,
        keyboard_layout: 0,
        ime_file_name: String::new(),
        bitmap: None,
        dig_product_id: String::new(),
        client_dir: String::new(),
        alternate_shell: String::new(),
        work_dir: String::new(),
        platform: MajorPlatformType::UNIX,
        hardware_id: None,
        request_data: None,
        autologon: false,
        enable_audio_playback: false,
        performance_flags: PerformanceFlags::default(),
        license_cache: None,
        timezone_info: TimezoneInfo::default(),
        compression_type: None,
        // The pointer comes as its own picture and the app draws it over the screens.
        enable_server_pointer: true,
        pointer_software_rendering: false,
        multitransport_flags: None,
    }
}

async fn tls_upgrade(stream: Box<dyn Stream>) -> Result<tokio_rustls::client::TlsStream<Box<dyn Stream>>> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut cfg = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(trust::TailnetPeer))
        .with_no_client_auth();
    cfg.resumption = rustls::client::Resumption::disabled();
    let name = rustls::pki_types::ServerName::try_from(SERVER_NAME)?;
    tokio_rustls::TlsConnector::from(Arc::new(cfg)).connect(name, stream).await.context("TLS")
}

mod trust {
    use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
    use rustls::{DigitallySignedStruct, Error, SignatureScheme, pki_types};

    /// The agent's certificate is its own (self-made, no authority). Who is at the other end is already
    /// settled by the tailnet: WireGuard keys, and the agent lets in only its owner's devices. TLS here only
    /// carries RDP; signatures are still checked, so the connection is with the holder of that key.
    #[derive(Debug)]
    pub struct TailnetPeer;

    impl ServerCertVerifier for TailnetPeer {
        fn verify_server_cert(&self, _: &pki_types::CertificateDer<'_>, _: &[pki_types::CertificateDer<'_>],
                              _: &pki_types::ServerName<'_>, _: &[u8], _: pki_types::UnixTime)
                              -> Result<ServerCertVerified, Error> {
            Ok(ServerCertVerified::assertion())
        }

        fn verify_tls12_signature(&self, message: &[u8], cert: &pki_types::CertificateDer<'_>,
                                  dss: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, Error> {
            rustls::crypto::verify_tls12_signature(message, cert, dss,
                                                   &rustls::crypto::ring::default_provider().signature_verification_algorithms)
        }

        fn verify_tls13_signature(&self, message: &[u8], cert: &pki_types::CertificateDer<'_>,
                                  dss: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, Error> {
            rustls::crypto::verify_tls13_signature(message, cert, dss,
                                                   &rustls::crypto::ring::default_provider().signature_verification_algorithms)
        }

        fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
            rustls::crypto::ring::default_provider().signature_verification_algorithms.supported_schemes()
        }
    }
}

/// No Kerberos: our agent needs no authentication server.
struct NoNetwork;

impl ironrdp_async::NetworkClient for NoNetwork {
    async fn send(&mut self, _request: &ironrdp_connector::sspi::generator::NetworkRequest)
                  -> ironrdp_connector::ConnectorResult<Vec<u8>> {
        Err(ironrdp_connector::general_err!("no Kerberos: Portlight's agent needs none"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 03/12/2026: the desktop's tab said "Connecting…" forever. A computer that takes the connection and never
    /// answers now ends it, with words the tab turns into "The computer did not answer.".
    #[test]
    fn a_computer_that_never_answers_ends_the_attempt() {
        let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = silent.local_addr().unwrap().to_string();
        let held = std::thread::spawn(move || silent.accept().map(|(s, _)| s));
        let limit = std::time::Duration::from_millis(1500);
        let started = std::time::Instant::now();
        let session = Session::open(Target::Tcp(addr), None, Options { connect_limit: limit, ..Options::default() });
        let mut closed = None;
        while closed.is_none() && started.elapsed() < std::time::Duration::from_secs(10) {
            closed = session.shared().events.take().into_iter().find(|e| e["event"] == "closed");
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let closed = closed.expect("the attempt ended");
        let error = closed["error"].as_str().unwrap_or_default();
        assert!(error.contains("timed out"), "{closed}");
        assert!(started.elapsed() >= limit && started.elapsed() < limit + std::time::Duration::from_secs(3));
        drop(held.join().unwrap());
    }

    #[test]
    fn a_panic_is_told_in_words() {
        let p = std::panic::catch_unwind(|| panic!("failed printing to stderr: Broken pipe (os error 32)")).unwrap_err();
        assert_eq!(panic_text(&*p), "failed printing to stderr: Broken pipe (os error 32)");
        let p = std::panic::catch_unwind(|| std::panic::panic_any(7_u8)).unwrap_err();
        assert_eq!(panic_text(&*p), "a panic");
    }

    #[test]
    fn silence_counts_only_after_a_first_sign() {
        let limit = std::time::Duration::from_millis(50);
        // An agent from before sends no sign: never "gone".
        assert!(!gone_silent(None, limit));
        assert!(!gone_silent(Some(std::time::Instant::now()), limit));
        assert!(gone_silent(Some(std::time::Instant::now() - std::time::Duration::from_millis(80)), limit));
    }

    #[test]
    fn the_agents_echo_is_answered_and_noted() {
        let heard = Arc::new(Mutex::new(None));
        let mut beat = Heartbeat { echo: EchoClient::new(), heard: Arc::clone(&heard) };
        assert_eq!(beat.channel_name(), "ECHO");
        let request = ironrdp_core::encode_vec(&ironrdp_echo::pdu::EchoRequestPdu::new(vec![b'p', 7])).unwrap();
        let out = beat.process(1, &request).unwrap();
        assert_eq!(out.len(), 1, "one answer");
        assert!(heard.lock().unwrap().is_some());
    }
}
