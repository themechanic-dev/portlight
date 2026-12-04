//! The shared clipboard (M4, 19/11/2026; text for now).
//!
//! The agent runs as root, outside the user's session, and on Wayland a program in the background may not
//! read or set the clipboard. GNOME has one way without asking anybody, the one gnome-remote-desktop uses:
//! Mutter's own remote-desktop D-Bus API (`org.gnome.Mutter.RemoteDesktop`, a session with
//! `EnableClipboard`). Measured 19/11 on GNOME 50.1: both ways work with no window; while the session
//! lives, GNOME shows its orange "remote" sign with a Stop button in the top bar (his choice: «Του Mutter,
//! με την ένδειξη»). It is a private API of GNOME: a new GNOME may need this adjusted.
//!
//! So, for each viewer, the agent starts a helper — itself again, `--clipboard-helper`, as the user whose
//! session is on the screen — which holds that session only while the viewer is connected (the sign shows
//! only then). Helper and agent speak JSON lines over the helper's stdin/stdout:
//!   helper → agent  {"ready":true} · {"copied":"text"} (something was copied on this computer) · {"error":"…"}
//!   agent → helper  {"offer":"text"} (the viewer copied it: this computer's clipboard now holds it)
//! Text goes over at once both ways, so a paste never waits on the network.
//!
//! Elsewhere (28/11/2026: KDE Plasma, Sway and other Wayland desktops with the data-control protocol, and X11
//! sessions) the helper takes the clipboard through arboard instead. Those desktops tell a program like this one
//! nothing when something is copied, so it looks twice a second. A desktop with neither: the helper says so and
//! the viewer gets no clipboard.

use std::io::{BufRead as _, BufReader, Write as _};
use std::os::unix::process::CommandExt as _;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex};

use anyhow::{Context as _, Result, bail};
use ironrdp_cliprdr::backend::{ClipboardMessage, CliprdrBackend, CliprdrBackendFactory};
use ironrdp_cliprdr::pdu::{
    ClipboardFormat, ClipboardFormatId, ClipboardGeneralCapabilityFlags, FileContentsRequest, FileContentsResponse,
    FormatDataRequest, FormatDataResponse, LockDataId, OwnedFormatDataResponse,
};
use ironrdp_server::{ServerEvent, ServerEventSender};
use serde_json::{Value, json};
use tokio::sync::mpsc::UnboundedSender;

/// More than this is not sent (a clipboard of text this big is a mistake, not a copy).
const MAX_TEXT: usize = 8 << 20;

// --- the agent's side ------------------------------------------------------------------------------------

#[derive(Default)]
struct Shared {
    sender: Option<UnboundedSender<ServerEvent>>,
    /// The viewer's clipboard channel is ready: copies are offered from then on (and what was copied before
    /// is offered at that moment).
    ready: bool,
    /// What this computer's clipboard holds (text), for the viewer's paste.
    local: Option<String>,
    helper_in: Option<ChildStdin>,
}

pub use crate::paste_gate::PASTE_GATE;
#[cfg(test)]
use crate::paste_gate::{PASTE_WAIT, PasteGate};

/// Builds one clipboard backend per viewer (the server is new for each connection, see `rdp::serve`).
pub struct Factory {
    shared: Arc<Mutex<Shared>>,
}

impl Factory {
    pub fn new() -> Self {
        Self { shared: Arc::new(Mutex::new(Shared::default())) }
    }
}

impl ServerEventSender for Factory {
    fn set_sender(&mut self, sender: UnboundedSender<ServerEvent>) {
        self.shared.lock().unwrap().sender = Some(sender);
    }
}

impl CliprdrBackendFactory for Factory {
    fn build_cliprdr_backend(&self) -> Box<dyn CliprdrBackend> {
        Box::new(Backend::start(Arc::clone(&self.shared)))
    }
}

impl ironrdp_server::CliprdrServerFactory for Factory {}

fn send(shared: &Arc<Mutex<Shared>>, message: ClipboardMessage) {
    if let Some(s) = shared.lock().unwrap().sender.as_ref() {
        let _ = s.send(ServerEvent::Clipboard(message));
    }
}

#[derive(Debug)]
struct Backend {
    #[allow(dead_code)] // kept for its Debug and Drop
    child: Option<ChildGuard>,
    shared: SharedHandle,
}

/// `Shared` behind a Debug the backend trait asks for.
struct SharedHandle(Arc<Mutex<Shared>>);

impl std::fmt::Debug for SharedHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("clipboard")
    }
}

/// The helper process, stopped when the viewer goes.
#[derive(Debug)]
struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Backend {
    fn start(shared: Arc<Mutex<Shared>>) -> Self {
        {
            let mut s = shared.lock().unwrap();
            s.local = None;
            s.helper_in = None;
            s.ready = false;
        }
        let child = match spawn_helper() {
            Ok(mut child) => {
                let stdin = child.stdin.take();
                let stdout = child.stdout.take();
                shared.lock().unwrap().helper_in = stdin;
                if let Some(out) = stdout {
                    let shared = Arc::clone(&shared);
                    std::thread::Builder::new()
                        .name("clipboard".into())
                        .spawn(move || listen(shared, out))
                        .ok();
                }
                Some(ChildGuard(child))
            }
            Err(e) => {
                eprintln!("[clipboard] none for this viewer: {e:#}");
                None
            }
        };
        Self { child, shared: SharedHandle(shared) }
    }

    /// False when there is no helper to tell.
    fn tell_helper(&self, line: Value) -> bool {
        let mut s = self.shared.0.lock().unwrap();
        let Some(stdin) = s.helper_in.as_mut() else { return false };
        let mut text = line.to_string();
        text.push('\n');
        if stdin.write_all(text.as_bytes()).and_then(|()| stdin.flush()).is_err() {
            s.helper_in = None;
            return false;
        }
        true
    }
}

/// The helper's news: something was copied on this computer → offer it to the viewer.
fn listen(shared: Arc<Mutex<Shared>>, out: std::process::ChildStdout) {
    for line in BufReader::new(out).lines() {
        let Ok(line) = line else { break };
        let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
        if let Some(text) = v["copied"].as_str() {
            let ready = {
                let mut s = shared.lock().unwrap();
                s.local = Some(text.to_owned());
                s.ready
            };
            if ready {
                send(&shared, ClipboardMessage::SendInitiateCopy(vec![ClipboardFormat::new(ClipboardFormatId::CF_UNICODETEXT)]));
            }
        } else if v.get("offered").is_some() {
            PASTE_GATE.open(); // the viewer's copy is on this computer's clipboard (or could not be)
        } else if v["ready"] == true {
            eprintln!("[clipboard] shared with the viewer ({})", v["via"].as_str().unwrap_or("GNOME"));
        } else if let Some(e) = v["error"].as_str() {
            eprintln!("[clipboard] {e}");
        }
    }
}

impl CliprdrBackend for Backend {
    fn temporary_directory(&self) -> &str {
        "/tmp"
    }

    fn client_capabilities(&self) -> ClipboardGeneralCapabilityFlags {
        ClipboardGeneralCapabilityFlags::USE_LONG_FORMAT_NAMES
    }

    fn on_ready(&mut self) {
        let offer = {
            let mut s = self.shared.0.lock().unwrap();
            s.ready = true;
            s.local.is_some()
        };
        if offer {
            send(&self.shared.0, ClipboardMessage::SendInitiateCopy(vec![ClipboardFormat::new(ClipboardFormatId::CF_UNICODETEXT)]));
        }
    }

    fn on_request_format_list(&mut self) {
        if self.shared.0.lock().unwrap().local.is_some() {
            send(&self.shared.0, ClipboardMessage::SendInitiateCopy(vec![ClipboardFormat::new(ClipboardFormatId::CF_UNICODETEXT)]));
        }
    }

    fn on_process_negotiated_capabilities(&mut self, _capabilities: ClipboardGeneralCapabilityFlags) {}

    /// The viewer copied something: fetch its text at once, so a paste here never waits.
    fn on_remote_copy(&mut self, available_formats: &[ClipboardFormat]) {
        if available_formats.iter().any(|f| f.id == ClipboardFormatId::CF_UNICODETEXT) {
            PASTE_GATE.close();
            send(&self.shared.0, ClipboardMessage::SendInitiatePaste(ClipboardFormatId::CF_UNICODETEXT));
        }
    }

    fn on_format_data_request(&mut self, request: FormatDataRequest) {
        let text = self.shared.0.lock().unwrap().local.clone();
        let response = match text {
            Some(t) if request.format == ClipboardFormatId::CF_UNICODETEXT => OwnedFormatDataResponse::new_unicode_string(&t),
            _ => OwnedFormatDataResponse::new_error(),
        };
        send(&self.shared.0, ClipboardMessage::SendFormatData(response));
    }

    fn on_format_data_response(&mut self, response: FormatDataResponse<'_>) {
        if response.is_error() || response.data().len() > MAX_TEXT * 2 {
            PASTE_GATE.open();
            return;
        }
        match response.to_unicode_string() {
            // The helper answers {"offered": …} once the clipboard holds it; that opens the gate.
            Ok(text) if self.tell_helper(json!({ "offer": text })) => {}
            _ => PASTE_GATE.open(),
        }
    }

    fn on_file_contents_request(&mut self, _request: FileContentsRequest) {}

    fn on_file_contents_response(&mut self, _response: FileContentsResponse<'_>) {}

    fn on_lock(&mut self, _data_id: LockDataId) {}

    fn on_unlock(&mut self, _data_id: LockDataId) {}
}

ironrdp_core::impl_as_any!(Backend);

/// The helper as the user whose session is on the screen, with that session's bus.
fn spawn_helper() -> Result<Child> {
    let (uid, gid) = crate::layout::screen_user().context("no user session on the screen")?;
    let bus = format!("/run/user/{uid}");
    let child = Command::new(crate::linux_main::OWN_PROGRAM)
        .arg0("portlight-agent")
        .arg("--clipboard-helper")
        .env_clear()
        .env("DBUS_SESSION_BUS_ADDRESS", format!("unix:path={bus}/bus"))
        .env("XDG_RUNTIME_DIR", &bus)
        .env("PATH", "/usr/bin:/bin")
        // Where the session draws, for the desktops without Mutter's API: its Wayland socket, its X display.
        .envs(session_display(uid, std::path::Path::new(&bus), std::path::Path::new("/proc")))
        .envs(std::env::var_os("PL_CLIPBOARD_DEBUG").map(|v| ("PL_CLIPBOARD_DEBUG", v)))
        .uid(uid)
        .gid(gid)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .context("start the clipboard helper")?;
    Ok(child)
}

/// The session's Wayland socket (in its runtime folder) and its X display with the key to it (from a program of
/// the user's that has them: the X server's own key file is not in a fixed place).
fn session_display(uid: u32, runtime: &std::path::Path, proc: &std::path::Path) -> Vec<(String, String)> {
    use std::os::unix::fs::MetadataExt as _;
    let mut out = Vec::new();
    if let Some(socket) = std::fs::read_dir(runtime)
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("wayland-") && !n.ends_with(".lock"))
        .min()
    {
        out.push(("WAYLAND_DISPLAY".to_owned(), socket));
    }
    for entry in std::fs::read_dir(proc).ok().into_iter().flatten().flatten() {
        if !entry.file_name().to_string_lossy().bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        if entry.metadata().map(|m| m.uid()).ok() != Some(uid) {
            continue;
        }
        let Ok(environ) = std::fs::read(entry.path().join("environ")) else { continue };
        let vars: Vec<(String, String)> = environ
            .split(|&b| b == 0)
            .filter_map(|kv| std::str::from_utf8(kv).ok()?.split_once('=').map(|(k, v)| (k.to_owned(), v.to_owned())))
            .filter(|(k, _)| k == "DISPLAY" || k == "XAUTHORITY")
            .collect();
        if vars.iter().any(|(k, v)| k == "DISPLAY" && !v.is_empty()) {
            out.extend(vars);
            break;
        }
    }
    out
}

// --- the helper's side (as the user) ---------------------------------------------------------------------

const MUTTER: &str = "org.gnome.Mutter.RemoteDesktop";
const MUTTER_SESSION: &str = "org.gnome.Mutter.RemoteDesktop.Session";
const TEXT_MIMES: [&str; 5] = ["text/plain;charset=utf-8", "text/plain", "UTF8_STRING", "STRING", "TEXT"];

fn say(v: Value) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{v}");
    let _ = out.flush();
}

/// `portlight-agent --clipboard-helper`: runs until the agent closes its stdin (the viewer left).
pub fn helper_main() -> Result<()> {
    match helper() {
        Ok(()) => Ok(()),
        Err(e) => {
            say(json!({ "error": format!("no shared clipboard on this desktop: {e:#}") }));
            Ok(())
        }
    }
}

fn helper() -> Result<()> {
    match mutter_helper() {
        Ok(()) => Ok(()),
        Err(mutter) => {
            if debug() {
                eprintln!("[clipboard-helper] not Mutter's ({mutter:#}): data-control or X11 then");
            }
            other_helper().with_context(|| format!("not GNOME's ({mutter:#}), and"))
        }
    }
}

/// KDE Plasma, Sway and the other Wayland desktops with data-control, and X11 (through arboard).
fn other_helper() -> Result<()> {
    use std::sync::mpsc::RecvTimeoutError;
    let mut clip = arboard::Clipboard::new().context("the desktop's clipboard (Wayland data-control or X11)")?;
    // What is there already is not news: only what is copied from now on goes to the viewer, as on GNOME.
    let mut last = clip.get_text().ok();
    let via = if std::env::var_os("WAYLAND_DISPLAY").is_some() { "Wayland data-control" } else { "X11" };
    say(json!({ "ready": true, "via": via }));
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
            if let Some(text) = v["offer"].as_str()
                && tx.send(text.to_owned()).is_err()
            {
                break;
            }
        }
        // stdin closed (the viewer left): the sender goes, and the loop below ends.
    });
    loop {
        match rx.recv_timeout(std::time::Duration::from_millis(500)) {
            Ok(text) => match clip.set_text(text.clone()) {
                Ok(()) => {
                    last = Some(text);
                    say(json!({ "offered": true }));
                }
                Err(e) => {
                    say(json!({ "error": format!("set the clipboard: {e}") }));
                    say(json!({ "offered": false }));
                }
            },
            Err(RecvTimeoutError::Timeout) => {
                if let Some(now) = changed(&mut last, clip.get_text().ok()) {
                    say(json!({ "copied": now }));
                }
            }
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
        }
    }
}

/// A new copy: text, not empty, not the one seen (or set) last.
fn changed(last: &mut Option<String>, now: Option<String>) -> Option<String> {
    let now = now.filter(|t| !t.is_empty())?;
    if last.as_deref() == Some(now.as_str()) {
        return None;
    }
    *last = Some(now.clone());
    Some(now)
}

/// GNOME: Mutter's remote-desktop session, with its clipboard.
fn mutter_helper() -> Result<()> {
    use zbus::blocking::{Connection, Proxy};
    use zbus::zvariant::{OwnedFd, OwnedObjectPath, Value as Zv};

    let conn = Connection::session().context("the session's bus")?;
    let rd = Proxy::new(&conn, MUTTER, "/org/gnome/Mutter/RemoteDesktop", MUTTER).context("Mutter")?;
    let path: OwnedObjectPath = rd.call("CreateSession", &()).context("Mutter's remote-desktop API (GNOME only)")?;
    let session = Proxy::new(&conn, MUTTER, path.clone(), MUTTER_SESSION)?;
    let transfers = session.receive_signal("SelectionTransfer")?;
    let owners = session.receive_signal("SelectionOwnerChanged")?;
    session.call_method("Start", &())?;
    let none: std::collections::HashMap<&str, Zv<'_>> = std::collections::HashMap::new();
    session.call_method("EnableClipboard", &(none,))?;
    say(json!({ "ready": true, "via": "GNOME" }));

    // What the viewer copied, for this computer's pastes.
    let offered: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));

    // This computer pastes what the viewer offered.
    {
        let session = session.clone();
        let offered = Arc::clone(&offered);
        std::thread::spawn(move || {
            for msg in transfers {
                let Ok((_mime, serial)) = msg.body().deserialize::<(String, u32)>() else { continue };
                let text = offered.lock().unwrap().clone().unwrap_or_default();
                let wrote = session
                    .call::<_, _, OwnedFd>("SelectionWrite", &(serial,))
                    .map(|fd| {
                        let mut f = std::fs::File::from(std::os::fd::OwnedFd::from(fd));
                        f.write_all(text.as_bytes()).is_ok()
                    })
                    .unwrap_or(false);
                let _ = session.call_method("SelectionWriteDone", &(serial, wrote));
            }
        });
    }

    // Something copied on this computer: read its text and tell the agent.
    {
        let session = session.clone();
        std::thread::spawn(move || {
            for msg in owners {
                let body = msg.body();
                let opts = match body.deserialize::<(std::collections::HashMap<String, zbus::zvariant::OwnedValue>,)>() {
                    Ok((opts,)) => opts,
                    Err(e) => {
                        say(json!({ "error": format!("clipboard news not understood: {e}") }));
                        continue;
                    }
                };
                let ours = opts.get("session-is-owner").map(|v| plain(v).and_then(|v| bool::try_from(v).ok()).unwrap_or(false));
                if debug() {
                    eprintln!("[clipboard-helper] owner changed: {opts:?}");
                }
                if ours == Some(true) {
                    continue;
                }
                let mimes: Vec<String> = opts.get("mime-types").and_then(plain).map(|v| strings(&v)).unwrap_or_default();
                let Some(mime) = TEXT_MIMES.iter().find(|m| mimes.iter().any(|x| x == *m)) else {
                    if debug() {
                        eprintln!("[clipboard-helper] no text among {mimes:?}");
                    }
                    continue;
                };
                match read_selection(&session, mime) {
                    Ok(text) if !text.is_empty() => say(json!({ "copied": text })),
                    Ok(_) => {}
                    Err(e) => say(json!({ "error": format!("read the clipboard: {e:#}") })),
                }
            }
        });
    }

    // Offers from the agent, until it closes stdin.
    for line in std::io::stdin().lock().lines() {
        let line = line?;
        let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
        if let Some(text) = v["offer"].as_str() {
            *offered.lock().unwrap() = Some(text.to_owned());
            let mut opts: std::collections::HashMap<&str, Zv<'_>> = std::collections::HashMap::new();
            opts.insert("mime-types", Zv::from(TEXT_MIMES.to_vec()));
            match session.call_method("SetSelection", &(opts,)) {
                Ok(_) => say(json!({ "offered": true })),
                Err(e) => {
                    say(json!({ "error": format!("set the clipboard: {e}") }));
                    say(json!({ "offered": false }));
                }
            }
        }
    }
    let _ = session.call_method("Stop", &());
    Ok(())
}

/// `PL_CLIPBOARD_DEBUG=1`: the helper tells what it sees (on its stderr, the agent's log).
fn debug() -> bool {
    std::env::var_os("PL_CLIPBOARD_DEBUG").is_some()
}

/// The value itself: a{sv} values can arrive still wrapped in a variant.
fn plain(v: &zbus::zvariant::OwnedValue) -> Option<zbus::zvariant::Value<'static>> {
    let mut value: zbus::zvariant::Value<'static> = v.try_clone().ok()?.into();
    while let zbus::zvariant::Value::Value(inner) = value {
        value = *inner;
    }
    Some(value)
}

/// Every string inside a value. Mutter sends "mime-types" as a structure holding the list, `(as)`, not the
/// list itself (19/11/2026, GNOME 50.1: the helper saw the changes and found "no text").
fn strings(v: &zbus::zvariant::Value<'_>) -> Vec<String> {
    use zbus::zvariant::Value;
    match v {
        Value::Str(s) => vec![s.to_string()],
        Value::Array(a) => a.iter().flat_map(strings).collect(),
        Value::Structure(st) => st.fields().iter().flat_map(strings).collect(),
        Value::Value(inner) => strings(inner),
        _ => Vec::new(),
    }
}

fn read_selection(session: &zbus::blocking::Proxy<'_>, mime: &str) -> Result<String> {
    use std::io::Read as _;
    let fd: zbus::zvariant::OwnedFd = session.call("SelectionRead", &(mime,))?;
    let fd = std::os::fd::OwnedFd::from(fd);
    // A program that never answers must not hold the helper: give up after 3 seconds of silence.
    let mut data = Vec::new();
    let mut file = std::fs::File::from(fd);
    let mut buf = [0u8; 65536];
    loop {
        if !wait_readable(&file, 3000) {
            bail!("no answer for 3 s");
        }
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        data.extend_from_slice(&buf[..n]);
        if data.len() > MAX_TEXT {
            bail!("more than {} MB of text", MAX_TEXT >> 20);
        }
    }
    Ok(String::from_utf8_lossy(&data).into_owned())
}

#[repr(C)]
struct PollFd {
    fd: i32,
    events: i16,
    revents: i16,
}

unsafe extern "C" {
    fn poll(fds: *mut PollFd, nfds: u64, timeout: i32) -> i32;
}

/// Whether `file` has something to read (or has ended) within `timeout_ms`.
fn wait_readable(file: &std::fs::File, timeout_ms: i32) -> bool {
    use std::os::fd::AsRawFd as _;
    const POLLIN: i16 = 1;
    let mut fd = PollFd { fd: file.as_raw_fd(), events: POLLIN, revents: 0 };
    // SAFETY: one valid pollfd, for the length of the call.
    unsafe { poll(&mut fd, 1, timeout_ms) > 0 }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_key_waits_for_the_viewers_copy_and_never_longer_than_the_deadline() {
        use super::{PASTE_WAIT, PasteGate};
        use std::time::Duration;
        let gate = std::sync::Arc::new(PasteGate::new());
        assert!(gate.wait() < Duration::from_millis(5), "open: no wait");
        gate.close();
        let g = std::sync::Arc::clone(&gate);
        let opener = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(60));
            g.open();
        });
        let waited = gate.wait();
        opener.join().unwrap();
        assert!(waited >= Duration::from_millis(50) && waited < Duration::from_millis(400), "{waited:?}");
        gate.close(); // nobody opens it: the deadline does
        let waited = gate.wait();
        assert!(waited >= PASTE_WAIT - Duration::from_millis(5) && waited < PASTE_WAIT + Duration::from_millis(300), "{waited:?}");
        assert!(gate.wait() < Duration::from_millis(5), "open again after the deadline");
    }

    use zbus::zvariant::{StructureBuilder, Value};

    #[test]
    fn mime_types_are_found_inside_mutters_structure() {
        // As GNOME 50.1 sends them: ("text/plain", "text/plain;charset=utf-8") inside a one-field structure.
        let list = Value::from(vec!["text/plain", "text/plain;charset=utf-8"]);
        let wrapped = Value::from(StructureBuilder::new().append_field(list.clone()).build().unwrap());
        assert_eq!(super::strings(&wrapped), ["text/plain", "text/plain;charset=utf-8"]);
        assert_eq!(super::strings(&list), ["text/plain", "text/plain;charset=utf-8"]);
        assert_eq!(super::strings(&Value::Value(Box::new(wrapped))).len(), 2);
    }

    #[test]
    fn a_copy_is_news_once() {
        let mut last = Some("old".to_owned());
        assert_eq!(super::changed(&mut last, Some("old".into())), None);
        assert_eq!(super::changed(&mut last, Some("new".into())).as_deref(), Some("new"));
        assert_eq!(super::changed(&mut last, Some("new".into())), None);
        assert_eq!(super::changed(&mut last, Some(String::new())), None, "empty is not a copy");
        assert_eq!(super::changed(&mut last, None), None);
        assert_eq!(last.as_deref(), Some("new"));
    }

    #[test]
    fn the_sessions_display_is_found() {
        use std::os::unix::fs::MetadataExt as _;
        let root = std::env::temp_dir().join(format!("pl-clip-{}", std::process::id()));
        let (runtime, proc) = (root.join("run"), root.join("proc"));
        std::fs::create_dir_all(&runtime).unwrap();
        std::fs::write(runtime.join("wayland-1"), "").unwrap();
        std::fs::write(runtime.join("wayland-0.lock"), "").unwrap();
        std::fs::write(runtime.join("wayland-0"), "").unwrap();
        for (pid, environ) in [("12", "HOME=/h\0LANG=C\0"), ("34", "DISPLAY=:1\0XAUTHORITY=/run/user/7/gdm/Xauthority\0A=b\0"), ("self", "DISPLAY=:9\0")] {
            std::fs::create_dir_all(proc.join(pid)).unwrap();
            std::fs::write(proc.join(pid).join("environ"), environ.replace("\\0", "\0")).unwrap();
        }
        let me = std::fs::metadata(&root).unwrap().uid();
        let mut got = super::session_display(me, &runtime, &proc);
        got.sort();
        assert_eq!(got, [("DISPLAY".to_owned(), ":1".to_owned()), ("WAYLAND_DISPLAY".to_owned(), "wayland-0".to_owned()),
                         ("XAUTHORITY".to_owned(), "/run/user/7/gdm/Xauthority".to_owned())]);
        // Another user's programs are not looked at.
        assert!(super::session_display(me + 1, &proc, &proc).is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }
}
