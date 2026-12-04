//! Portlight app core (M3): the connection to remote computers, called from Flutter through a C ABI.
//!
//! - `pl_tailnet_*`: this app joins the user's tailnet (libpltsnet, Go tsnet).
//! - `pl_session_*`: one connection per remote computer: RDP through the tailnet, one H.264 decoder per
//!   remote screen, the pointer, events as JSON.
//! - `pl_frame_acquire`: a screen's newest picture as YUV planes, for the app to put on the graphics card.
//! - `pl_mouse_*`, `pl_key*`: input back to the remote computer.
//! - `pl_session_snapshot`: a screenshot for Claude; `pl_claude_*`: Claude's requests (M6, `claude`).
//! - `pl_session_audio`: the computer's sound on or muted, this device's microphone to it on or off.
//! - `pl_session_record*`: a recording of the connection, an MP4 per screen (M14, `record`).
//!
//! Strings returned by the library are freed with `pl_string_free`. Sessions are numbers (0 = none).

/// The app's log file, and `log!`: first, so every module has the macro.
#[macro_use]
pub mod log;
pub mod audio;
pub mod bridge;
pub mod claude;
pub mod clipboard;
pub mod decode;
pub mod events;
pub mod files;
pub mod gfx;
pub mod input;
#[cfg(target_os = "android")]
pub mod android;
#[cfg(target_os = "android")]
pub mod mediacodec;
pub mod mcp;
#[cfg(windows)]
pub mod pipe;
pub mod record;
/// PNG pictures: in pl-proto now, for the agent's thumbnails too (M13).
pub use pl_proto::png as pngenc;
pub mod screens;
pub mod session;
pub mod snapshot;
pub mod sync;
pub mod update;
pub mod work;
pub mod yuv;

use std::collections::HashMap;
use std::ffi::{CStr, CString, c_char, c_void};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use serde_json::{Value, json};

use session::{Session, Target};

/// Version string of the core library (static, never freed).
#[unsafe(no_mangle)]
pub extern "C" fn pl_client_version() -> *const c_char {
    static VERSION: OnceLock<CString> = OnceLock::new();
    VERSION
        .get_or_init(|| CString::new(format!("portlight-client {}", pl_proto::VERSION)).expect("no NUL in version"))
        .as_ptr()
}

/// From now on the app's error output and standard output go into `dir`/portlight.log (`log`), and the tailnet
/// library, loaded after this, writes what it sees there too (not its verbose lines). Call it before the tailnet
/// library is loaded. Returns {"file": …} or {"error": …}; free it with `pl_string_free`.
///
/// # Safety
/// `dir` is a NUL-terminated string (or null).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pl_log_start(dir: *const c_char) -> *mut c_char {
    // SAFETY: the caller's promise above.
    let Some(dir) = (unsafe { arg(dir) }) else { return out(json!({"error": "no folder"})) };
    // SAFETY: before the tailnet library and the app's other threads that read the environment.
    unsafe { std::env::set_var("PORTLIGHT_TS_LOG", "1") }
    out(match log::start(Path::new(&dir)) {
        Ok(file) => json!({"file": file.to_string_lossy()}),
        Err(e) => json!({"error": format!("{}: {e}", dir)}),
    })
}

/// A line of the app's own (Dart) for the log. On Windows the app's error output was fixed before the log
/// started, so its lines go through here; written as the core's own (`log!`).
///
/// # Safety
/// `line` is a NUL-terminated string (or null).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pl_log_line(line: *const c_char) {
    // SAFETY: the caller's promise above.
    if let Some(line) = unsafe { arg(line) } {
        log!("{line}");
    }
}

fn tailnet() -> &'static Mutex<Option<Arc<pl_tailnet::Tailnet>>> {
    static TN: OnceLock<Mutex<Option<Arc<pl_tailnet::Tailnet>>>> = OnceLock::new();
    TN.get_or_init(|| Mutex::new(None))
}

/// The tailnet this app is in, once it started.
pub(crate) fn tailnet_handle() -> Option<Arc<pl_tailnet::Tailnet>> {
    tailnet().lock().unwrap().clone()
}

fn sessions() -> &'static Mutex<HashMap<u64, Arc<Session>>> {
    static S: OnceLock<Mutex<HashMap<u64, Arc<Session>>>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(HashMap::new()))
}

fn session(id: u64) -> Option<Arc<Session>> {
    sessions().lock().unwrap().get(&id).cloned()
}

/// Open a session (Rust callers: the test tool, and later the MCP server). Its number for the C ABI.
pub fn open(target: Target, options: session::Options) -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let tn = tailnet().lock().unwrap().clone();
    let s = Arc::new(Session::open(target, tn, options));
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    sessions().lock().unwrap().insert(id, s);
    id
}

/// Join the tailnet with an already loaded library (Rust callers).
pub fn set_tailnet(tn: Arc<pl_tailnet::Tailnet>) {
    *tailnet().lock().unwrap() = Some(tn);
}

pub(crate) fn out(v: Value) -> *mut c_char {
    CString::new(v.to_string()).map(CString::into_raw).unwrap_or(std::ptr::null_mut())
}

/// # Safety
/// `p` is null or a NUL-terminated string.
pub(crate) unsafe fn arg(p: *const c_char) -> Option<String> {
    if p.is_null() {
        return None;
    }
    // SAFETY: the caller's promise above.
    unsafe { CStr::from_ptr(p) }.to_str().ok().map(str::to_owned)
}

/// The app's clipboard now holds `text` (UTF-8): the remote computer can paste it.
///
/// # Safety
/// `text` is a NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pl_clipboard_offer(id: u64, text: *const c_char) {
    // SAFETY: the caller's promise above.
    if let (Some(s), Some(t)) = (session(id), unsafe { arg(text) }) {
        s.offer_clipboard(t);
    }
}

// --- the computers of the tailnet ------------------------------------------------------------------------

fn agents_found() -> &'static Mutex<(Value, bool)> {
    static A: OnceLock<Mutex<(Value, bool)>> = OnceLock::new();
    A.get_or_init(|| Mutex::new((Value::Array(Vec::new()), false)))
}

/// Ask a device "who are you" (the agent's info port); its answer, or why not.
pub(crate) fn ask_agent(tn: &pl_tailnet::Tailnet, address: &str) -> Result<pl_proto::AgentInfo, String> {
    use std::io::BufRead as _;
    // A device without the agent may drop the question instead of refusing it: 3 seconds, not 15.
    let remote = format!("{address}:{}", pl_proto::AGENT_INFO_PORT);
    #[cfg(unix)]
    let stream = {
        let fd = tn.dial_within(&remote, std::time::Duration::from_secs(3)).map_err(|e| format!("{e:#}"))?;
        std::os::unix::net::UnixStream::from(fd)
    };
    // Windows (M8): handed over through a one-time local port of the tailnet library.
    #[cfg(not(unix))]
    let stream = tn.dial_within(&remote, std::time::Duration::from_secs(3)).map_err(|e| format!("{e:#}"))?;
    stream.set_read_timeout(Some(std::time::Duration::from_secs(3))).map_err(|e| e.to_string())?;
    let mut line = String::new();
    std::io::BufReader::new(stream).read_line(&mut line).map_err(|e| e.to_string())?;
    serde_json::from_str(&line).map_err(|e| format!("not an agent: {e}"))
}

/// Whether a device of the tailnet is on, as far as the tailnet's own status tells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reach {
    /// Online, or answering this app now (a handshake in the last 3 minutes).
    On,
    /// Said to be off, but seen in the last 15 minutes (or never said when), or this app sending to it now: asked
    /// too, and off when it does not answer.
    Maybe,
    Off,
}

fn reach(p: &Value, now: i64) -> Reach {
    let at = |k: &str| p[k].as_i64().unwrap_or(0);
    if p["online"] == true || (at("handshake") > 0 && now - at("handshake") < 180) {
        Reach::On
    } else if p["active"] == true || at("last_seen") == 0 || now - at("last_seen") < 15 * 60 {
        // "Active" is traffic from this app, answered or not: a tab trying to reach a computer that is off made
        // it "on", and its grey card with Wake became a plain other device (29/11/2026, VM 300 → 304 off).
        Reach::Maybe
    } else {
        Reach::Off
    }
}

/// Look for the agents of the tailnet now, in the background: every device online is asked "who are you";
/// those that answer run the Portlight agent. `pl_agents` gives the result. Returns 0, or -1 when this app
/// is not in the tailnet yet.
#[unsafe(no_mangle)]
pub extern "C" fn pl_agents_scan() -> i32 {
    let Some(tn) = tailnet().lock().unwrap().clone() else { return -1 };
    {
        let mut found = agents_found().lock().unwrap();
        if found.1 {
            return 0; // a scan is on its way
        }
        found.1 = true;
    }
    std::thread::Builder::new()
        .name("pl-agents".into())
        .spawn(move || {
            let status = tn.status().unwrap_or(Value::Null);
            let peers: Vec<Value> = status["peers"].as_array().cloned().unwrap_or_default();
            let address_of = |p: &Value| -> String {
                // Its first address (v4 when it has one): no name resolution needed.
                let ips: Vec<String> =
                    p["ips"].as_array().into_iter().flatten().filter_map(|v| v.as_str().map(str::to_owned)).collect();
                ips.iter().find(|ip| !ip.contains(':')).or(ips.first()).cloned().unwrap_or_default()
            };
            // The devices that are off are not asked; the app knows those that ran the agent (to wake them, M11).
            // The tailnet's "online" can lag behind (23/11/2026: a computer answering on its ports was "off" for
            // ~3 minutes on the phone): one seen lately is asked as well, and is on if it answers.
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
            let offline_entry = |p: &Value| json!({"name": p["name"], "dns": p["dns_name"], "os": p["os"], "address": address_of(p), "online": false});
            let mut offline: Vec<Value> = Vec::new();
            let mut to_ask: Vec<(Value, Reach)> = Vec::new();
            for p in peers {
                match reach(&p, now) {
                    Reach::Off => offline.push(offline_entry(&p)),
                    r => to_ask.push((p, r)),
                }
            }
            let asks: Vec<_> = to_ask
                .into_iter()
                .map(|(p, r)| {
                    let tn = Arc::clone(&tn);
                    let address = address_of(&p);
                    let offline = offline_entry(&p);
                    std::thread::spawn(move || {
                        let info = ask_agent(&tn, &address);
                        if r == Reach::Maybe {
                            if info.is_err() {
                                return offline;
                            }
                            log!("[agents] {} answered while the tailnet said it was off", p["name"]);
                        }
                        json!({
                            "name": p["name"], "dns": p["dns_name"], "os": p["os"], "address": address,
                            "direct": p["direct"], "relay": p["relay"], "online": true,
                            "agent": info.as_ref().ok(), "error": info.as_ref().err(),
                        })
                    })
                })
                .collect();
            let mut all: Vec<Value> = asks.into_iter().filter_map(|t| t.join().ok()).collect();
            all.extend(offline);
            *agents_found().lock().unwrap() = (Value::Array(all), false);
        })
        .ok();
    0
}

/// The devices of the last `pl_agents_scan` (JSON array): name, address, system, whether the connection is
/// direct, and "agent" (its answer: name, system, screens) for those that run the Portlight agent.
#[unsafe(no_mangle)]
pub extern "C" fn pl_agents() -> *mut c_char {
    let found = agents_found().lock().unwrap();
    out(json!({ "devices": found.0, "scanning": found.1 }))
}

/// Free a string this library returned.
///
/// # Safety
/// `p` is null or came from this library and is freed once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pl_string_free(p: *mut c_char) {
    if !p.is_null() {
        // SAFETY: made by CString::into_raw in `out`.
        drop(unsafe { CString::from_raw(p) });
    }
}

/// Load libpltsnet (`lib_path`) and join the tailnet as `hostname`, its state kept in `state_dir`. The
/// answer is the tailnet's status (JSON); with "NeedsLogin" it carries the sign-in link for the user.
///
/// # Safety
/// The arguments are NUL-terminated strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pl_tailnet_start(lib_path: *const c_char, state_dir: *const c_char,
                                          hostname: *const c_char) -> *mut c_char {
    // SAFETY: the caller's promise above.
    let (Some(lib), Some(dir), Some(name)) = (unsafe { arg(lib_path) }, unsafe { arg(state_dir) }, unsafe { arg(hostname) })
    else {
        return out(json!({"ok": false, "error": "missing argument"}));
    };
    let result = (|| -> anyhow::Result<Value> {
        let mut slot = tailnet().lock().unwrap();
        let tn = match slot.as_ref() {
            Some(tn) => Arc::clone(tn),
            None => Arc::new(pl_tailnet::Tailnet::load(Path::new(&lib))?),
        };
        std::fs::create_dir_all(&dir)?;
        let started = tn.start(&name, Path::new(&dir), false)?;
        if started["ok"] == false {
            anyhow::bail!("{}", started["error"]);
        }
        *slot = Some(Arc::clone(&tn));
        tn.status()
    })();
    out(result.unwrap_or_else(|e| json!({"ok": false, "error": format!("{e:#}")})))
}

/// The tailnet's status (JSON): state, this node's addresses, the sign-in link while one is needed.
#[unsafe(no_mangle)]
pub extern "C" fn pl_tailnet_status() -> *mut c_char {
    let tn = tailnet().lock().unwrap().clone();
    out(match tn {
        Some(tn) => tn.status().unwrap_or_else(|e| json!({"ok": false, "error": format!("{e:#}")})),
        None => json!({"ok": false, "error": "not started"}),
    })
}

/// Take this device out of the tailnet now (Settings → Sign out). The library stays loaded: a new
/// `pl_tailnet_start` begins a new sign-in.
#[unsafe(no_mangle)]
pub extern "C" fn pl_tailnet_logout() -> *mut c_char {
    let tn = tailnet().lock().unwrap().clone();
    out(match tn {
        Some(tn) => tn.logout().unwrap_or_else(|e| json!({"ok": false, "error": format!("{e:#}")})),
        None => json!({"ok": true}),
    })
}

/// Start connecting. `target` is "tailnet:HOST:PORT" or "tcp:ADDRESS:PORT". Returns the session's number,
/// or 0 for a target it cannot read. Events tell how it goes.
///
/// # Safety
/// `target` is a NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pl_session_open(target: *const c_char) -> u64 {
    // SAFETY: the caller's promise above.
    let Some(t) = (unsafe { arg(target) }) else { return 0 };
    let target = if let Some(rest) = t.strip_prefix("tailnet:") {
        Target::Tailnet(with_agent_port(rest))
    } else if let Some(rest) = t.strip_prefix("tcp:") {
        Target::Tcp(rest.to_owned())
    } else if let Some(rest) = t.strip_prefix("console:") {
        // {"agent": its tailnet address, "target": pl_proto::ConsoleTarget} (M11)
        let Ok(v) = serde_json::from_str::<Value>(rest) else { return 0 };
        let (Some(agent), Ok(target)) = (v["agent"].as_str(), serde_json::from_value(v["target"].clone())) else { return 0 };
        Target::Console { agent: agent.to_owned(), target }
    } else {
        return 0;
    };
    open(target, session::Options::default())
}

/// A tailnet name or address without a port means the agent's, as the cards use: "office-pc" alone ended in Go's
/// "missing port in address" (29/11/2026, Note 8, Connect by address).
fn with_agent_port(host: &str) -> String {
    let port = pl_proto::AGENT_RDP_PORT;
    if let Some(v6) = host.strip_prefix('[') {
        // "[fd7a::1]:3389" as it is; "[fd7a::1]" gets the port.
        return if v6.ends_with(']') { format!("{host}:{port}") } else { host.to_owned() };
    }
    match host.matches(':').count() {
        0 => format!("{host}:{port}"),
        1 => host.to_owned(),
        // An IPv6 address with no brackets.
        _ => format!("[{host}]:{port}"),
    }
}

/// Every event since the last call, as a JSON array (empty for an unknown session).
#[unsafe(no_mangle)]
pub extern "C" fn pl_session_events(id: u64) -> *mut c_char {
    out(Value::Array(session(id).map(|s| s.shared().events.take()).unwrap_or_default()))
}

/// Counters since the last call (JSON): bytes in, pictures decoded per screen, decode times.
#[unsafe(no_mangle)]
pub extern "C" fn pl_session_stats(id: u64) -> *mut c_char {
    out(session(id).map(|s| s.shared().take_stats()).unwrap_or(Value::Null))
}

/// Where each remote screen sits and the desktop's size (JSON).
#[unsafe(no_mangle)]
pub extern "C" fn pl_session_screens(id: u64) -> *mut c_char {
    out(session(id)
        .map(|s| {
            let screens = &s.shared().screens;
            let (w, h) = screens.desktop_size();
            let places: Vec<_> = screens
                .places()
                .iter()
                .map(|p| json!({"surface": p.surface, "x": p.x, "y": p.y, "width": p.width, "height": p.height}))
                .collect();
            json!({"screens": places, "width": w, "height": h})
        })
        .unwrap_or(Value::Null))
}

type PictureCallback = extern "C" fn(user: *mut c_void, session: u64, surface: u16);

struct CallbackUser(*mut c_void);
// SAFETY: the C ABI's promise: the callback and its `user` may be used from any thread.
unsafe impl Send for CallbackUser {}
unsafe impl Sync for CallbackUser {}

/// Call `callback(user, session, surface)` whenever a remote screen has a new picture (from the decoders'
/// threads: it must be quick and thread-safe, e.g. mark the texture as having a new frame). Null removes it.
#[unsafe(no_mangle)]
pub extern "C" fn pl_session_on_picture(id: u64, callback: Option<PictureCallback>, user: *mut c_void) {
    let Some(s) = session(id) else { return };
    let f = callback.map(|cb| {
        let user = CallbackUser(user);
        Box::new(move |surface: u16| {
            let u = &user;
            cb(u.0, id, surface)
        }) as session::PictureFn
    });
    s.shared().set_on_picture(f);
}

/// A remote screen's picture as the decoder gives it: Y full size, U and V half size each way.
#[repr(C)]
pub struct PlFrame {
    pub width: u32,
    pub height: u32,
    pub y: *const u8,
    pub u: *const u8,
    pub v: *const u8,
    pub y_stride: u32,
    pub uv_stride: u32,
    pub seq: u64,
}

/// The newest picture of a screen into `frame`: 1 when it is new since the last call, 0 when it is the same
/// one, -1 when there is none (yet). The planes stay valid until the next call for this screen, or until the
/// session is closed. Call from one thread per screen (the app's raster or GL thread).
///
/// # Safety
/// `frame` points to a `PlFrame`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pl_frame_acquire(id: u64, surface: u16, frame: *mut PlFrame) -> i32 {
    let Some(screen) = session(id).and_then(|s| s.shared().screens.get(surface)) else { return -1 };
    let Some((p, seq, fresh)) = screen.acquire_raw() else { return -1 };
    // SAFETY: the picture lives in `screen.shown` until the next acquire (see `Screen::acquire_raw`); the
    // screen itself is kept by the session.
    let p = unsafe { &*p };
    // SAFETY: the caller's promise above.
    unsafe {
        *frame = PlFrame {
            width: p.width,
            height: p.height,
            y: p.y.as_ptr(),
            u: p.u.as_ptr(),
            v: p.v.as_ptr(),
            y_stride: p.y_stride as u32,
            uv_stride: p.uv_stride as u32,
            seq,
        };
    }
    i32::from(fresh)
}

/// A screenshot for Claude: the box (`x`, `y`, `w`, `h`) of the remote desktop, fitted within
/// `max_w`×`max_h`, as `{"ok": true, "width", "height", "png": base64}` (or `{"ok": false, "error"}`).
#[unsafe(no_mangle)]
pub extern "C" fn pl_session_snapshot(id: u64, x: i32, y: i32, w: u32, h: u32, max_w: u32, max_h: u32) -> *mut c_char {
    use base64::Engine as _;
    let Some(s) = session(id) else { return out(json!({"ok": false, "error": "no such session"})) };
    out(match snapshot::shot(&s.shared().screens, i64::from(x), i64::from(y), w, h, max_w, max_h) {
        Ok(shot) => json!({"ok": true, "width": shot.width, "height": shot.height, "pictures": shot.pictures,
                           "png": base64::engine::general_purpose::STANDARD.encode(&shot.png)}),
        Err(e) => json!({"ok": false, "error": format!("{e:#}")}),
    })
}

/// The remote pointer: its picture (RGBA, straight alpha) with the hotspot, or no picture for the system's
/// default arrow.
#[repr(C)]
pub struct PlPointer {
    pub width: u16,
    pub height: u16,
    pub hotspot_x: u16,
    pub hotspot_y: u16,
    pub rgba: *const u8,
    pub visible: i32,
    pub seq: u64,
}

fn held_pointers() -> &'static Mutex<HashMap<u64, Arc<ironrdp_graphics::pointer::DecodedPointer>>> {
    static H: OnceLock<Mutex<HashMap<u64, Arc<ironrdp_graphics::pointer::DecodedPointer>>>> = OnceLock::new();
    H.get_or_init(|| Mutex::new(HashMap::new()))
}

/// The pointer into `pointer`; its picture stays valid until the next call for this session. Returns 0, or
/// -1 for an unknown session.
///
/// # Safety
/// `pointer` points to a `PlPointer`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pl_pointer_get(id: u64, pointer: *mut PlPointer) -> i32 {
    let Some(s) = session(id) else { return -1 };
    let p = s.shared().pointer.lock().unwrap();
    let image = p.image.clone();
    let value = match &image {
        Some(img) => PlPointer {
            width: img.width,
            height: img.height,
            hotspot_x: img.hotspot_x,
            hotspot_y: img.hotspot_y,
            rgba: img.bitmap_data.as_ptr(),
            visible: i32::from(p.visible),
            seq: p.seq,
        },
        None => PlPointer { width: 0, height: 0, hotspot_x: 0, hotspot_y: 0, rgba: std::ptr::null(), visible: i32::from(p.visible), seq: p.seq },
    };
    let mut held = held_pointers().lock().unwrap();
    match image {
        Some(img) => {
            held.insert(id, img);
        }
        None => {
            held.remove(&id);
        }
    }
    // SAFETY: the caller's promise above.
    unsafe { *pointer = value };
    0
}

/// Move the mouse to (x, y) of the remote desktop.
#[unsafe(no_mangle)]
pub extern "C" fn pl_mouse_move(id: u64, x: u16, y: u16) {
    if let Some(s) = session(id) {
        s.input(vec![input::mouse_move(x, y)]);
    }
}

/// A button (1 left, 2 right, 3 middle, 4 back, 5 forward) down or up at (x, y).
#[unsafe(no_mangle)]
pub extern "C" fn pl_mouse_button(id: u64, button: i32, down: i32, x: u16, y: u16) {
    if let (Some(s), Some(b)) = (session(id), input::Button::from_number(button)) {
        s.input(vec![input::mouse_button(b, down != 0, x, y)]);
    }
}

/// The wheel: 120 units a notch, positive up (or right with `horizontal`).
#[unsafe(no_mangle)]
pub extern "C" fn pl_mouse_wheel(id: u64, units: i32, horizontal: i32, x: u16, y: u16) {
    if let Some(s) = session(id) {
        s.input(input::wheel(units, horizontal != 0, x, y));
    }
}

/// A key by its USB HID usage (Flutter's `PhysicalKeyboardKey.usbHidUsage`), down or up. Returns 0, or -1
/// for a key with no PC scancode (it is not sent).
#[unsafe(no_mangle)]
pub extern "C" fn pl_key(id: u64, usage: u32, down: i32) -> i32 {
    match (session(id), input::key(usage, down != 0)) {
        (Some(s), Some(ev)) => {
            s.input(vec![ev]);
            0
        }
        _ => -1,
    }
}

/// A typed character, one UTF-16 unit, down or up.
#[unsafe(no_mangle)]
pub extern "C" fn pl_key_unicode(id: u64, unit: u16, down: i32) {
    if let Some(s) = session(id) {
        s.input(vec![input::unicode(unit, down != 0)]);
    }
}

/// The computer's sound on (1) or muted (0), and this device's microphone to it on (1) or off (0). The
/// "audio" events say how it went.
#[unsafe(no_mangle)]
pub extern "C" fn pl_session_audio(id: u64, sound: i32, mic: i32) {
    let audio = session(id).and_then(|s| s.shared().audio.lock().unwrap().clone());
    if let Some(a) = audio {
        a.set(sound != 0, mic != 0);
    }
}

/// Whether the app shows the computer's screens now (1) or not (0: the Android app in the background).
/// Hidden, the computer sends no pictures (the phone's battery and data); shown again, it sends whole ones.
#[unsafe(no_mangle)]
pub extern "C" fn pl_session_display(id: u64, on: i32) {
    if let Some(s) = session(id) {
        s.display(on != 0);
    }
}

/// Start recording a session (M14): `args` is JSON {"dir": folder, "name": the files' name without ".mp4"}.
/// Returns {"ok": true} or {"ok": false, "error"}. It begins at the whole pictures it asks the computer for.
///
/// # Safety
/// `args` is a NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pl_session_record(id: u64, args: *const c_char) -> *mut c_char {
    // SAFETY: the caller's promise above.
    let Some(a) = (unsafe { arg(args) }).and_then(|a| serde_json::from_str::<Value>(&a).ok()) else {
        return out(json!({"ok": false, "error": "no arguments"}));
    };
    let (Some(dir), Some(name)) = (a["dir"].as_str(), a["name"].as_str()) else {
        return out(json!({"ok": false, "error": "dir and name are needed"}));
    };
    let Some(s) = session(id) else { return out(json!({"ok": false, "error": "no such session"})) };
    out(match s.record(Path::new(dir), name) {
        Ok(()) => json!({"ok": true}),
        Err(e) => json!({"ok": false, "error": format!("{e:#}")}),
    })
}

/// End a session's recording: {"ok", "files": [paths with pictures], "seconds", "bytes", "error"}; null when
/// it had none.
#[unsafe(no_mangle)]
pub extern "C" fn pl_session_record_stop(id: u64) -> *mut c_char {
    out(session(id).and_then(|s| s.stop_recording()).map(|saved| saved.json()).unwrap_or(Value::Null))
}

/// Decode the pictures (1), or let only the recording have them (0: a tab behind that is being recorded).
#[unsafe(no_mangle)]
pub extern "C" fn pl_session_decode(id: u64, on: i32) {
    if let Some(s) = session(id) {
        s.set_decode(on != 0);
    }
}

/// The computer's sound plays here (1), or comes unheard, for the recording (0).
#[unsafe(no_mangle)]
pub extern "C" fn pl_session_play(id: u64, on: i32) {
    if let Some(s) = session(id) {
        s.set_play(on != 0);
    }
}

/// End a session: the server is told goodbye and the number is forgotten. Nothing it gave out (pictures,
/// pointer) may be used after this.
#[unsafe(no_mangle)]
pub extern "C" fn pl_session_close(id: u64) {
    if let Some(s) = sessions().lock().unwrap().remove(&id) {
        s.shared().set_on_picture(None);
        s.close();
    }
    held_pointers().lock().unwrap().remove(&id);
}

#[cfg(test)]
mod tests {
    #[test]
    fn version_matches_workspace() {
        let v = unsafe { std::ffi::CStr::from_ptr(super::pl_client_version()) };
        assert!(v.to_str().unwrap().ends_with(pl_proto::VERSION));
    }

    #[test]
    fn a_device_off_in_the_tailnet_but_seen_lately_is_asked() {
        use super::{Reach, reach};
        use serde_json::json;
        let now = 1_000_000;
        assert_eq!(reach(&json!({"online": true}), now), Reach::On);
        // Sending to it is not its answer: a tab trying to reach a computer that is off (29/11/2026).
        assert_eq!(reach(&json!({"online": false, "active": true, "last_seen": now - 3 * 86400}), now), Reach::Maybe);
        assert_eq!(reach(&json!({"online": false, "handshake": now - 60, "last_seen": now - 9999}), now), Reach::On);
        // "Off", with no time said (the phone, 23/11/2026), or gone a minute ago: asked.
        assert_eq!(reach(&json!({"online": false, "last_seen": 0}), now), Reach::Maybe);
        assert_eq!(reach(&json!({"online": false, "last_seen": now - 60, "handshake": now - 600}), now), Reach::Maybe);
        // Gone for days: not asked.
        assert_eq!(reach(&json!({"online": false, "last_seen": now - 3 * 86400}), now), Reach::Off);
    }

    #[test]
    fn a_tailnet_name_without_a_port_gets_the_agents() {
        use super::with_agent_port as p;
        assert_eq!(p("office-pc"), "office-pc:3389");
        assert_eq!(p("office-pc:3390"), "office-pc:3390");
        assert_eq!(p("100.64.0.7"), "100.64.0.7:3389");
        assert_eq!(p("fd7a:115c:a1e0::7"), "[fd7a:115c:a1e0::7]:3389");
        assert_eq!(p("[fd7a:115c:a1e0::7]"), "[fd7a:115c:a1e0::7]:3389");
        assert_eq!(p("[fd7a:115c:a1e0::7]:3390"), "[fd7a:115c:a1e0::7]:3390");
    }

    #[test]
    fn bad_targets_get_no_session() {
        let t = std::ffi::CString::new("ftp:example").unwrap();
        assert_eq!(unsafe { super::pl_session_open(t.as_ptr()) }, 0);
        assert_eq!(unsafe { super::pl_session_open(std::ptr::null()) }, 0);
    }

    /// Nothing listens: the session reports "closed" with the reason, and nothing hangs.
    #[test]
    fn a_failed_connection_says_why() {
        let t = std::ffi::CString::new("tcp:127.0.0.1:9").unwrap();
        let id = unsafe { super::pl_session_open(t.as_ptr()) };
        assert_ne!(id, 0);
        let mut seen = Vec::new();
        // Up to 5 s: Windows gives up on a refused connection only after about 2 s (it tries again).
        for _ in 0..250 {
            let p = super::pl_session_events(id);
            let s = unsafe { std::ffi::CStr::from_ptr(p) }.to_str().unwrap().to_owned();
            unsafe { super::pl_string_free(p) };
            let v: serde_json::Value = serde_json::from_str(&s).unwrap();
            seen.extend(v.as_array().unwrap().iter().cloned());
            if seen.iter().any(|e| e["event"] == "closed") {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let closed = seen.iter().find(|e| e["event"] == "closed").expect("a closed event");
        assert!(closed["error"].as_str().unwrap().contains("connect"), "{closed}");
        super::pl_session_close(id);
    }
}
