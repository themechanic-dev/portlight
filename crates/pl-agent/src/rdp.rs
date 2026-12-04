//! RDP server (ironrdp-server 0.13) that streams every screen as H.264 over
//! EGFX (one surface + one encoder per screen) and feeds input to uinput.
//!
//! Connections are accepted here, on 127.0.0.1 (and, for tests only, on a LAN
//! address); the tailnet forwarder in libpltsnet hands tailnet connections to
//! the local port. Nagle is turned off on every connection (phase 0, test 3).

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use ironrdp_server::{KeyboardEvent, MouseEvent, RdpServer};

use crate::capture::{Card, Cursor, Screen, desktop_size};
use crate::input::{Input, rdp_to_linux};
use crate::layout::{self, Layout, Mapper};
use crate::pointer::Tracker;
use crate::server::{Display, Factory, Inject, InputHandler, Pipeline, Place, Shared, info_monitors, shown_desktop, info_server, tls_identity};
use crate::vgpu;

/// How often the compositor is asked for its layout again (a screen moved in the settings, plugged in).
const LAYOUT_EVERY: Duration = Duration::from_secs(2);

pub struct Options {
    pub card: PathBuf,
    pub fps: u32,
    pub bitrate_mbps: u32,
    pub state_dir: PathBuf,
    /// Every screen through the graphics card (tests: the card's copy on buffers the processor could read).
    pub gpu_copy: bool,
}

/// Keys and the mouse through uinput. A key waits while a copy from the viewer is still on its way to this
/// computer's clipboard (the viewer sends its clipboard, then Ctrl+V: the paste must find the new text;
/// 19/11/2026, dictation by paste pasted the old text).
struct LinuxInject {
    input: Arc<Mutex<Option<Input>>>,
    /// The remote desktop's points to the compositor's coordinates, for the absolute pointer.
    mapper: Arc<Mutex<Mapper>>,
}

impl Inject for LinuxInject {
    fn key(&mut self, event: KeyboardEvent) {
        let waited = crate::clipboard::PASTE_GATE.wait();
        if waited > Duration::from_millis(1) {
            eprintln!("[input] a key waited {} ms for the viewer's copy", waited.as_millis());
        }
        let mut guard = self.input.lock().unwrap();
        let Some(input) = guard.as_mut() else { return };
        match event {
            KeyboardEvent::Pressed { code, extended } => {
                if let Some(k) = rdp_to_linux(code, extended) {
                    input.key(k, true);
                }
            }
            KeyboardEvent::Released { code, extended } => {
                if let Some(k) = rdp_to_linux(code, extended) {
                    input.key(k, false);
                }
            }
            other => eprintln!("[input] not handled yet: {other:?}"),
        }
    }

    fn mouse(&mut self, event: MouseEvent) {
        use evdev::KeyCode;
        let mut guard = self.input.lock().unwrap();
        let Some(input) = guard.as_mut() else { return };
        match event {
            MouseEvent::Move { x, y } => {
                let (px, py) = self.mapper.lock().unwrap().to_stage(i32::from(x), i32::from(y));
                input.move_to(px, py);
            }
            MouseEvent::LeftPressed => input.button(KeyCode::BTN_LEFT, true),
            MouseEvent::LeftReleased => input.button(KeyCode::BTN_LEFT, false),
            MouseEvent::RightPressed => input.button(KeyCode::BTN_RIGHT, true),
            MouseEvent::RightReleased => input.button(KeyCode::BTN_RIGHT, false),
            MouseEvent::MiddlePressed => input.button(KeyCode::BTN_MIDDLE, true),
            MouseEvent::MiddleReleased => input.button(KeyCode::BTN_MIDDLE, false),
            MouseEvent::Button4Pressed => input.button(KeyCode::BTN_SIDE, true),
            MouseEvent::Button4Released => input.button(KeyCode::BTN_SIDE, false),
            MouseEvent::Button5Pressed => input.button(KeyCode::BTN_EXTRA, true),
            MouseEvent::Button5Released => input.button(KeyCode::BTN_EXTRA, false),
            // RDP counts 120 a notch; small turns (touchpads, the phone) add up.
            MouseEvent::VerticalScroll { value } => input.wheel(i32::from(value), 0),
            MouseEvent::Scroll { x, y } => input.wheel(y.signum() * 120, x.signum() * 120),
            MouseEvent::RelMove { .. } => {}
        }
    }
}

// ---------------------------------------------------------------------------
// The capture -> encode -> EGFX loop (its own thread)

/// The card the pictures come from (its path, and the tests' switch for the graphics card's copy): the work port's
/// thumbnails read the screens through a card of their own.
static CARD: OnceLock<(PathBuf, bool)> = OnceLock::new();

/// The connection's shared state, for the work port (M14: the app says it records).
static SHARED: OnceLock<Arc<Shared>> = OnceLock::new();

/// The app records the screens, or no longer (M14): see `Shared::set_recording`.
pub fn set_recording(on: bool) {
    if let Some(s) = SHARED.get() {
        s.set_recording(on);
        eprintln!("[rdp] the viewer {} recording", if on { "is" } else { "stopped" });
    }
}

/// A small picture of all the screens as they are now (M13), for the work port: read once, through a card of its
/// own, apart from the picture connection (whose viewer keeps the screen).
pub fn thumbnail(max_w: u32, max_h: u32) -> Result<pl_proto::WorkReply> {
    let (path, gpu_copy) = CARD.get().context("the screens are not open yet")?;
    let card = Card::open(path, *gpu_copy)?;
    let (screens, _) = placed_screens(&card, &mut (layout::current(), Instant::now()))?;
    let mut shots = Vec::new();
    for s in &screens {
        if let Some(f) = card.grab(s)? {
            // A screen the compositor shows turned, upright, as the viewer gets it.
            let f = if s.transform != 0 { crate::turn::upright(&f, s.transform) } else { f };
            shots.push((place_of(s), f));
        }
    }
    crate::thumbnail::reply(&shots, max_w, max_h)
}

fn place_of(s: &Screen) -> Place {
    Place { x: s.x, y: s.y, width: s.width, height: s.height, primary: s.primary }
}

/// The screens now, placed where the compositor has them (`layout` refreshed every LAYOUT_EVERY), and
/// whether the compositor's layout placed them.
fn placed_screens(card: &Card, layout: &mut (Option<Layout>, Instant)) -> Result<(Vec<Screen>, bool)> {
    let mut screens = card.screens()?;
    if layout.1.elapsed() >= LAYOUT_EVERY {
        *layout = (layout::current(), Instant::now());
    }
    let used = layout::place(&mut screens, layout.0.as_ref());
    Ok((screens, used))
}

pub(crate) fn describe(screens: &[Screen], from_compositor: bool) -> String {
    let each: Vec<String> = screens
        .iter()
        .map(|s| {
            format!("{} {}x{} at {},{} (scale {}){}{}", s.output.map(|o| o.name()).unwrap_or_else(|| "?".into()),
                    s.width, s.height, s.x, s.y, s.stage.scale,
                    if s.transform != 0 { format!(", turned ({})", s.transform) } else { String::new() },
                    if s.primary { " primary" } else { "" })
        })
        .collect();
    format!("{} [{}]", if from_compositor { "compositor's layout" } else { "no compositor layout" }, each.join("; "))
}

/// How long a screen stays unchanged, with no key or mouse from the viewer, before it is looked at less often.
const STILL_AFTER: Duration = Duration::from_secs(2);
/// How often a still screen is looked at.
const STILL_PERIOD: Duration = Duration::from_millis(200);

fn frame_loop(shared: Arc<Shared>, input: Arc<Mutex<Option<Input>>>, mapper: Arc<Mutex<Mapper>>, opts: &Options)
              -> Result<()> {
    let card = Card::open(&opts.card, opts.gpu_copy)?;
    let period = Duration::from_secs_f64(1.0 / f64::from(opts.fps.max(1)));
    let mut layout = (layout::current(), Instant::now());
    let mut placed: (Vec<Screen>, bool) = (Vec::new(), false);
    // A virtual card with one shared memory for all screens (QXL): warn before they outgrow it.
    let draw_area = vgpu::qxl_draw_area(&opts.card);
    if let Some(area) = draw_area {
        eprintln!("[vgpu] QXL card: {:.1} MB shared by all screens", area as f64 / 1_048_576.0);
    }
    let mut warned: Vec<(u32, u32)> = Vec::new();
    let debug_pointer = std::env::var_os("PL_DEBUG_POINTER").is_some();
    let mut debug_at = Instant::now();
    let mut pipeline = Pipeline::new(opts.fps, opts.bitrate_mbps);
    let mut pointer = Tracker::default();
    let mut cursor: Option<Cursor> = None;
    let mut next = Instant::now();
    // A still screen with nobody at it: looked at 5 times a second, not at the full rate. Each look copies and
    // compares every screen's pixels: 15-20% of a VM's CPU with nothing changing (measured 26/11/2026). A change
    // on the screen or the viewer's key or mouse brings the full rate back at once.
    let mut changed_at = Instant::now();

    loop {
        let touched = shared.touched.lock().unwrap().is_some_and(|t| t.elapsed() < STILL_AFTER);
        next += if changed_at.elapsed() >= STILL_AFTER && !touched { period.max(STILL_PERIOD) } else { period };
        let now = Instant::now();
        if next > now {
            std::thread::sleep(next - now);
        } else {
            next = now;
        }

        let (screens, from_compositor) = match placed_screens(&card, &mut layout) {
            Ok((s, used)) if !s.is_empty() => (s, used),
            Ok(_) => {
                // Display asleep: wake it only while someone is watching.
                if shared.ready.load(Ordering::SeqCst)
                    && let Some(i) = input.lock().unwrap().as_mut() {
                        i.wake();
                    }
                std::thread::sleep(Duration::from_millis(300));
                continue;
            }
            Err(e) => {
                eprintln!("[capture] {e:#}");
                std::thread::sleep(Duration::from_secs(1));
                continue;
            }
        };

        // Logged when the screens change, or where their places come from (at boot: no session yet, then the
        // login screen's compositor, then the user's).
        if placed.0 != screens || placed.1 != from_compositor {
            let desk = desktop_size(&screens);
            eprintln!("[capture] desktop {}x{}: {}", desk.0, desk.1, describe(&screens, from_compositor));
            *mapper.lock().unwrap() = Mapper::new(&screens);
            placed = (screens.clone(), from_compositor);
            *shared.monitors.lock().unwrap() = info_monitors(&screens.iter().map(place_of).collect::<Vec<_>>());
            let sizes: Vec<(u32, u32)> = screens.iter().map(|s| s.scan).collect(); // as the card keeps them
            if let Some(area) = draw_area
                && sizes != warned
                && let Some((title, words)) = vgpu::warning(&sizes, &card.modes(), area)
            {
                warned = sizes;
                eprintln!("[vgpu] {title}: {words}");
                // On the screen of the VM, for whoever is there (and in the picture the viewer gets).
                std::thread::spawn(move || {
                    if !layout::notify(&title, &words) {
                        eprintln!("[vgpu] the warning could not be shown on the screen (no notification service)");
                    }
                });
            }
        }

        let places: Vec<Place> = screens.iter().map(place_of).collect();
        if !pipeline.sync(&shared, &places, || pointer.reset())? {
            continue;
        }

        for (i, s) in screens.iter().enumerate() {
            if pipeline.backpressure(&shared) {
                break;
            }
            let raw = match card.grab(s) {
                Ok(Some(f)) => f,
                Ok(None) => continue,
                Err(e) => {
                    eprintln!("[capture] {e:#}");
                    continue;
                }
            };
            // A screen the compositor shows turned is turned back upright (see `turn`).
            let transform = s.transform;
            if pipeline.send(&shared, i, raw, |f| (transform != 0).then(|| crate::turn::upright(f, transform)))? {
                changed_at = Instant::now();
            }
        }

        // The pointer: read its plane on every screen until one shows it.
        let mut found = None;
        for s in &screens {
            match card.cursor(s, cursor.as_ref()) {
                Ok(Some(c)) => {
                    found = Some(c);
                    break;
                }
                Ok(None) => {}
                Err(e) => {
                    eprintln!("[pointer] {e:#}");
                    break;
                }
            }
        }
        cursor = found;
        // A recording draws the pointer into the pictures (M14): its plane's picture where it is now.
        if shared.recording() {
            shared.set_cursor(cursor.as_ref().map(|c| {
                let (w, h) = (c.image.width, c.image.height);
                let mut bgra = Vec::with_capacity((w * h * 4) as usize);
                for y in 0..h as usize {
                    bgra.extend_from_slice(&c.image.data[y * c.image.stride..y * c.image.stride + w as usize * 4]);
                }
                (c.x, c.y, w, h, bgra, true)
            }));
        }
        let last_input = *shared.last_input.lock().unwrap();
        if debug_pointer && debug_at.elapsed() >= Duration::from_secs(1) {
            debug_at = Instant::now();
            let at = cursor.as_ref().map(|c| (c.x + c.hotspot.map_or(0, |h| h.0), c.y + c.hotspot.map_or(0, |h| h.1)));
            eprintln!("[pointer] viewer's last move {:?}, the pointer's tip at {at:?}", last_input.map(|l| l.0));
        }
        let updates = pointer.update(cursor.as_ref(), last_input, Instant::now());
        if !updates.is_empty() {
            changed_at = Instant::now(); // the pointer moved (its own plane: not in the screen's pixels)
        }
        shared.send_updates(updates);
        pipeline.log_stats();
    }
}

/// Who opened a connection to our port `local_port` on 127.0.0.1 from `peer`: the owner of that socket, as
/// /proc/net/tcp gives it. Only root may come in: the tailnet forwarder is this agent itself, and any other
/// account of the computer could open 127.0.0.1 as well, and see and use the screen (found 19/11/2026, M6).
fn owner_uid(peer: SocketAddr, local_port: u16) -> Option<u32> {
    let SocketAddr::V4(p) = peer else { return None };
    let theirs = format!("{:08X}:{:04X}", u32::from_le_bytes(p.ip().octets()), p.port());
    let ours = format!(":{local_port:04X}");
    std::fs::read_to_string("/proc/net/tcp").ok()?.lines().skip(1).find_map(|l| {
        let f: Vec<&str> = l.split_whitespace().collect();
        (f.len() > 7 && f[1] == theirs && f[2].ends_with(&ours)).then(|| f[7].parse().ok()).flatten()
    })
}

/// Runs the agent's RDP side until the process ends. Gives the local ports it listens on through
/// `on_listening` (RDP, then "who are you"), for the tailnet forwarder.
pub async fn serve(opts: Options, lan: Option<SocketAddr>, on_listening: impl FnOnce(u16, u16)) -> Result<()> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    std::fs::create_dir_all(&opts.state_dir)?;
    let acceptor = tls_identity(&opts.state_dir)?.make_acceptor()?;

    let shared = Arc::new(Shared::default());
    let _ = CARD.set((opts.card.clone(), opts.gpu_copy));
    let _ = SHARED.set(Arc::clone(&shared));
    let card = Card::open(&opts.card, false)?; // the screens' geometry only
    let mut screens = card.screens()?;
    layout::place(&mut screens, layout::current().as_ref());
    let desk = if screens.is_empty() { (1920, 1080) } else { shown_desktop(&screens.iter().map(place_of).collect::<Vec<_>>()) };
    *shared.desktop.lock().unwrap() = desk;
    let mapper = Arc::new(Mutex::new(Mapper::new(&screens)));
    let input = Arc::new(Mutex::new(Input::new().map_err(|e| eprintln!("[input] {e:#}")).ok()));
    let inject: Arc<Mutex<Box<dyn Inject>>> =
        Arc::new(Mutex::new(Box::new(LinuxInject { input: Arc::clone(&input), mapper: Arc::clone(&mapper) })));

    let local = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let local_port = local.local_addr()?.port();
    let info = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let info_port = info.local_addr()?.port();
    let info_shared = Arc::clone(&shared);
    crate::server::viewer_file_in(&opts.state_dir);
    let viewer_dir = opts.state_dir.clone();
    tokio::spawn(info_server(info, move || pl_proto::AgentInfo {
        hostname: crate::machine_hostname(),
        os: crate::os_name(),
        version: pl_proto::VERSION.to_owned(),
        monitors: info_shared.monitors.lock().unwrap().clone(),
        features: {
            let mut f = Vec::new();
            if crate::work::ready() {
                f.extend([pl_proto::FEATURE_WORK.to_owned(), pl_proto::FEATURE_FILES.to_owned(), pl_proto::FEATURE_THUMBNAIL.to_owned(),
                          pl_proto::FEATURE_RECORDING.to_owned()]);
            }
            if crate::audio::ready() {
                f.extend([pl_proto::FEATURE_SOUND.to_owned(), pl_proto::FEATURE_MIC.to_owned()]);
            }
            if crate::sync::ready() {
                f.push(pl_proto::FEATURE_SYNC.to_owned());
            }
            if crate::bridge::ready() {
                f.push(pl_proto::FEATURE_BRIDGE.to_owned());
            }
            f
        },
        update: crate::update::pending(),
        nics: crate::bridge::nics(),
        viewer_age_ms: crate::server::viewer_age_ms(&viewer_dir),
    }));
    on_listening(local_port, info_port);
    let lan_listener = match lan {
        Some(addr) => {
            eprintln!("[rdp] TEST MODE: also accepting plain LAN connections on {addr}");
            Some(tokio::net::TcpListener::bind(addr).await?)
        }
        None => None,
    };

    let loop_shared = Arc::clone(&shared);
    let loop_input = Arc::clone(&input);
    std::thread::Builder::new().name("capture".into()).spawn(move || {
        if let Err(e) = frame_loop(loop_shared, loop_input, mapper, &opts) {
            eprintln!("[capture] stopped: {e:#}");
            std::process::exit(1);
        }
    })?;

    eprintln!("[rdp] listening on 127.0.0.1:{local_port}, desktop {}x{}", desk.0, desk.1);
    let accept = || async {
        loop {
            let (stream, peer, lan) = match &lan_listener {
                Some(l) => tokio::select! {
                    r = local.accept() => { let (s, p) = r?; (s, p, false) },
                    r = l.accept() => { let (s, p) = r?; (s, p, true) },
                },
                None => {
                    let (s, p) = local.accept().await?;
                    (s, p, false)
                }
            };
            if !lan && owner_uid(peer, local_port) != Some(0) {
                eprintln!("[rdp] refused {peer}: not this agent's tailnet forwarder (another account of this computer)");
                continue;
            }
            stream.set_nodelay(true)?;
            eprintln!("[rdp] connection from {peer}");
            return anyhow::Ok(stream);
        }
    };
    let server = || {
        RdpServer::builder()
            .with_addr(([127, 0, 0, 1], local_port))
            .with_tls(acceptor.clone())
            .with_input_handler(InputHandler::start(Arc::clone(&inject), Arc::clone(&shared)))
            .with_display_handler(Display { shared: Arc::clone(&shared) })
            .with_display_suppressed_handle(Arc::clone(&shared.suppressed))
            .with_gfx_factory(Some(Box::new(Factory { shared: Arc::clone(&shared) })))
            .with_cliprdr_factory(Some(Box::new(crate::clipboard::Factory::new())))
            .build()
    };
    crate::server::serve_connections(Arc::clone(&shared), accept, server).await
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_local_connection_is_known_by_its_owner() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let _client = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        let (_server, peer) = listener.accept().unwrap();
        // SAFETY: plain system call.
        assert_eq!(super::owner_uid(peer, port), Some(unsafe { libc::geteuid() }));
        assert_eq!(super::owner_uid(peer, port.wrapping_add(1)), None);
    }
}
