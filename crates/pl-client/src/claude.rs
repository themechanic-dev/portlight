//! Claude in the app (M6, 19/11/2026): the app's end of the private socket `portlight-mcp` talks to.
//!
//! Each tool call becomes a request here, with a number. The app (Dart) takes the new ones
//! (`pl_claude_calls`), holds them against the user's switches for that computer, and asks the user when a
//! switch says "ask". Screen, mouse and keyboard tools it answers itself (`pl_claude_answer`), since it shows
//! them on the computer's open screen; commands and files it hands back to this core (`pl_claude_work`),
//! which does them on the agent's work port. A request not done within about 40 seconds is answered
//! "waiting" with its number, and Claude asks again with `wait_for_request`, as with Proxmox Controller.

use std::collections::BTreeMap;
use std::ffi::c_char;
use std::fmt::Write as _;
#[cfg(unix)]
use std::io::{BufRead as _, BufReader, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};
use serde_json::{Value, json};

use crate::mcp;

/// A request answered later than this comes back "waiting".
const ANSWER_WITHIN: Duration = Duration::from_secs(40);
/// An answer nobody came for is forgotten after this.
const FORGET_AFTER: Duration = Duration::from_secs(30 * 60);

/// Where the app listens: the user's runtime folder (only theirs), else a folder of theirs in /tmp; on
/// Windows a named pipe of this user's (`pipe`).
pub fn socket_path() -> PathBuf {
    #[cfg(windows)]
    return crate::pipe::name();
    #[cfg(not(windows))]
    if let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR").filter(|d| Path::new(d).is_dir()) {
        return Path::new(&dir).join("portlight/claude.sock");
    }
    #[cfg(unix)]
    // SAFETY: plain system call.
    let uid = unsafe { libc_getuid() };
    #[cfg(not(any(unix, windows)))]
    let uid = 0;
    #[cfg(not(windows))]
    std::env::temp_dir().join(format!("portlight-{uid}/claude.sock"))
}

#[cfg(unix)]
unsafe extern "C" {
    #[link_name = "getuid"]
    fn libc_getuid() -> u32;
}

enum State {
    /// Given to the app (or not yet taken): the switches, maybe the user's answer.
    New,
    /// The app said go: this core does it.
    Working,
    Done(Value, Instant),
}

pub struct Request {
    id: u64,
    tool: String,
    args: Value,
    computer: Mutex<String>,
    created: Instant,
    state: Mutex<State>,
    changed: Condvar,
    cancel: AtomicBool,
    /// How the work goes, for the "waiting" answers (the end of a build's output).
    progress: Mutex<String>,
}

impl Request {
    fn finish(&self, result: Value) {
        *self.state.lock().unwrap() = State::Done(result, Instant::now());
        self.changed.notify_all();
    }
}

/// The requests of one app.
pub struct Hub {
    requests: Mutex<BTreeMap<u64, Arc<Request>>>,
    fresh: Mutex<Vec<u64>>,
    next: AtomicU64,
    answer_within: Duration,
    tailnet: Box<dyn Fn() -> Option<Arc<pl_tailnet::Tailnet>> + Send + Sync>,
}

impl Hub {
    pub fn new(answer_within: Duration, tailnet: impl Fn() -> Option<Arc<pl_tailnet::Tailnet>> + Send + Sync + 'static) -> Arc<Self> {
        Arc::new(Self {
            requests: Mutex::new(BTreeMap::new()),
            fresh: Mutex::new(Vec::new()),
            next: AtomicU64::new(1),
            answer_within,
            tailnet: Box::new(tailnet),
        })
    }

    /// Listen on `path` (folder and socket this user's only), each connection on a thread of its own.
    pub fn listen(self: &Arc<Self>, path: &Path) -> Result<()> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            use std::os::unix::net::{UnixListener, UnixStream};
            let dir = path.parent().context("the socket's folder")?;
            std::fs::create_dir_all(dir)?;
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
            if path.exists() {
                if UnixStream::connect(path).is_ok() {
                    bail!("another Portlight answers Claude already ({})", path.display());
                }
                std::fs::remove_file(path)?; // left by an app that ended without tidying
            }
            let listener = UnixListener::bind(path).with_context(|| format!("listen on {}", path.display()))?;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
            let hub = Arc::clone(self);
            std::thread::Builder::new().name("claude".into()).spawn(move || {
                for conn in listener.incoming().flatten() {
                    let hub = Arc::clone(&hub);
                    let _ = std::thread::Builder::new().name("claude-request".into()).spawn(move || {
                        let Ok(read_half) = conn.try_clone() else { return };
                        let mut line = String::new();
                        if BufReader::new(read_half).read_line(&mut line).unwrap_or(0) == 0 {
                            return;
                        }
                        let result = match serde_json::from_str::<Value>(&line) {
                            Ok(v) => hub.handle(v["tool"].as_str().unwrap_or(""), &v["args"]),
                            Err(e) => mcp::error(format!("not a request: {e}")),
                        };
                        let mut conn = conn;
                        let _ = writeln!(conn, "{result}");
                    });
                }
            })?;
            Ok(())
        }
        #[cfg(windows)]
        {
            let hub = Arc::clone(self);
            crate::pipe::serve(
                path,
                Arc::new(move |line: &str| {
                    let result = match serde_json::from_str::<Value>(line) {
                        Ok(v) => hub.handle(v["tool"].as_str().unwrap_or(""), &v["args"]),
                        Err(e) => mcp::error(format!("not a request: {e}")),
                    };
                    result.to_string()
                }),
            )
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = path;
            bail!("Claude is not here on this system yet")
        }
    }

    /// One tool call from Claude: its result, or "waiting".
    pub fn handle(self: &Arc<Self>, tool: &str, args: &Value) -> Value {
        self.forget_old();
        if tool == "wait_for_request" {
            let Some(id) = args["id"].as_u64() else { return mcp::error("wait_for_request needs the id of a waiting answer") };
            let Some(r) = self.find(id) else {
                return mcp::error(format!("No request {id}: it was answered already, or Portlight was restarted."));
            };
            return self.wait_answer(&r);
        }
        let r = Arc::new(Request {
            id: self.next.fetch_add(1, Ordering::Relaxed),
            tool: tool.to_owned(),
            args: args.clone(),
            computer: Mutex::new(args["computer"].as_str().unwrap_or("").to_owned()),
            created: Instant::now(),
            state: Mutex::new(State::New),
            changed: Condvar::new(),
            cancel: AtomicBool::new(false),
            progress: Mutex::new(String::new()),
        });
        self.requests.lock().unwrap().insert(r.id, Arc::clone(&r));
        self.fresh.lock().unwrap().push(r.id);
        self.wait_answer(&r)
    }

    fn find(&self, id: u64) -> Option<Arc<Request>> {
        self.requests.lock().unwrap().get(&id).cloned()
    }

    fn forget_old(&self) {
        self.requests.lock().unwrap().retain(|_, r| !matches!(&*r.state.lock().unwrap(), State::Done(_, at) if at.elapsed() > FORGET_AFTER));
    }

    fn wait_answer(&self, r: &Arc<Request>) -> Value {
        let deadline = Instant::now() + self.answer_within;
        let mut st = r.state.lock().unwrap();
        loop {
            if let State::Done(v, _) = &*st {
                let v = v.clone();
                drop(st);
                self.requests.lock().unwrap().remove(&r.id);
                return v;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            st = r.changed.wait_timeout(st, left).unwrap().0;
        }
        let what = match &*st {
            State::New => "the user has not answered yet in Portlight".to_owned(),
            _ => {
                let progress = r.progress.lock().unwrap().clone();
                format!("still working ({} s so far){progress}", r.created.elapsed().as_secs())
            }
        };
        mcp::text(format!("waiting: {what}. This is request {id}: call wait_for_request with id {id} until it is done. \
                           Do not send the request again.", id = r.id))
    }

    /// The requests the app has not seen yet: `[{"id", "tool", "args"}]`.
    pub fn take_new(&self) -> Value {
        let ids = std::mem::take(&mut *self.fresh.lock().unwrap());
        let requests = self.requests.lock().unwrap();
        Value::Array(
            ids.iter()
                .filter_map(|id| requests.get(id))
                .map(|r| json!({"id": r.id, "tool": r.tool, "args": r.args}))
                .collect(),
        )
    }

    /// The app's answer to a request (screen tools, refusals).
    pub fn answer(&self, id: u64, result: Value) {
        if let Some(r) = self.find(id) {
            r.finish(result);
        }
    }

    /// The app says go: commands and files, done here. `plan`: {"computer", "address"} of the computer.
    pub fn work(self: &Arc<Self>, id: u64, plan: Value) {
        let Some(r) = self.find(id) else { return };
        if let Some(c) = plan["computer"].as_str() {
            *r.computer.lock().unwrap() = c.to_owned();
        }
        *r.state.lock().unwrap() = State::Working;
        let hub = Arc::clone(self);
        let spawned = std::thread::Builder::new().name("claude-work".into()).spawn(move || {
            let result = match (hub.tailnet)() {
                None => mcp::error("Portlight is not in the user's tailnet now."),
                Some(tn) => {
                    let address = plan["address"].as_str().unwrap_or("").to_owned();
                    do_work(&r, &tn, &address).unwrap_or_else(|e| mcp::error(format!("{e:#}")))
                }
            };
            r.finish(result);
        });
        if spawned.is_err()
            && let Some(r) = self.find(id)
        {
            r.finish(mcp::error("Portlight could not start the work"));
        }
    }

    /// The user pressed Stop on a computer: its commands end (with all they started).
    pub fn stop(&self, computer: &str) {
        for r in self.requests.lock().unwrap().values() {
            if *r.computer.lock().unwrap() == computer {
                r.cancel.store(true, Ordering::Relaxed);
            }
        }
    }

    /// The work going on now: `[{"id", "computer", "tool", "seconds"}]`.
    pub fn working(&self) -> Value {
        let requests = self.requests.lock().unwrap();
        Value::Array(
            requests
                .values()
                .filter(|r| matches!(&*r.state.lock().unwrap(), State::Working))
                .map(|r| json!({"id": r.id, "computer": *r.computer.lock().unwrap(), "tool": r.tool,
                               "seconds": r.created.elapsed().as_secs()}))
                .collect(),
        )
    }
}

fn arg_str<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args[key].as_str().filter(|s| !s.is_empty())
}

fn size(n: u64) -> String {
    match n {
        n if n >= 1 << 30 => format!("{:.1} GB", n as f64 / f64::from(1u32 << 30)),
        n if n >= 1 << 20 => format!("{:.1} MB", n as f64 / f64::from(1u32 << 20)),
        n if n >= 1 << 10 => format!("{:.1} KB", n as f64 / 1024.0),
        n => format!("{n} bytes"),
    }
}

/// The last few lines of output, for a "waiting" answer.
fn last_lines(w: &pl_proto::WorkReply) -> String {
    let all = format!("{}{}", w.stdout.as_deref().unwrap_or(""), w.stderr.as_deref().unwrap_or(""));
    let lines: Vec<&str> = all.lines().filter(|l| !l.trim().is_empty()).collect();
    let tail = lines[lines.len().saturating_sub(5)..].join("\n");
    if tail.is_empty() { String::new() } else { format!(", last output:\n{}", tail.chars().rev().take(800).collect::<Vec<_>>().into_iter().rev().collect::<String>()) }
}

/// A command's end, as Claude reads it.
pub fn describe_run(w: &pl_proto::WorkReply, cancelled: bool, timeout_s: u64) -> String {
    let mut s = String::new();
    let how = match (w.exit_code, w.signal) {
        _ if cancelled => "stopped by the user in Portlight".to_owned(),
        _ if w.timed_out == Some(true) => format!("ended after its time-out of {timeout_s} s"),
        (Some(code), _) => format!("exit code {code}"),
        (None, Some(sig)) => format!("ended by signal {sig}"),
        _ => "ended".to_owned(),
    };
    let _ = write!(s, "{how} · {:.1} s · as {}", w.seconds.unwrap_or(0.0), w.user.as_deref().unwrap_or("?"));
    for (name, text, total) in [("stdout", &w.stdout, w.stdout_bytes), ("stderr", &w.stderr, w.stderr_bytes)] {
        let text = text.as_deref().unwrap_or("");
        let total = total.unwrap_or(0);
        if text.is_empty() {
            if name == "stdout" {
                s.push_str("\n(no output)");
            }
            continue;
        }
        if total > text.len() as u64 {
            let _ = write!(s, "\n--- {name} (the last {} of {}) ---\n", size(text.len() as u64), size(total));
        } else {
            let _ = write!(s, "\n--- {name} ---\n");
        }
        s.push_str(text.trim_end_matches('\n'));
    }
    s
}

fn do_work(r: &Arc<Request>, tn: &pl_tailnet::Tailnet, address: &str) -> Result<Value> {
    use crate::work;
    if address.is_empty() {
        bail!("Portlight does not know this computer's address");
    }
    let args = &r.args;
    let admin = args["admin"].as_bool().unwrap_or(false);
    match r.tool.as_str() {
        "run_command" => {
            let command = arg_str(args, "command").context("run_command needs a command")?;
            let timeout_s = args["timeout_s"].as_u64().unwrap_or(3600).clamp(1, 86_400);
            let done = work::run_command(tn, address, command, arg_str(args, "cwd"), admin, timeout_s, &r.cancel, |w| {
                *r.progress.lock().unwrap() = last_lines(w);
            })?;
            Ok(mcp::text(describe_run(&done, r.cancel.load(Ordering::Relaxed), timeout_s)))
        }
        "list_files" => {
            let w = work::list(tn, address, arg_str(args, "path").unwrap_or("~"), admin)?;
            let mut s = format!("{} (as {})", w.path.as_deref().unwrap_or("?"), w.user.as_deref().unwrap_or("?"));
            let entries = w.entries.unwrap_or_default();
            if entries.is_empty() {
                s.push_str("\n(empty)");
            }
            for e in &entries {
                let _ = match e.kind.as_str() {
                    "dir" => write!(s, "\n{}/", e.name),
                    "file" => write!(s, "\n{}  {}", e.name, size(e.size)),
                    "link" => write!(s, "\n{}  (link)", e.name),
                    _ => write!(s, "\n{}  ({})", e.name, e.kind),
                };
            }
            if w.more == Some(true) {
                let _ = write!(s, "\n… and more (the first {} shown)", entries.len());
            }
            Ok(mcp::text(s))
        }
        "send_files" => {
            let to = arg_str(args, "to").context("send_files needs the folder to send them to")?;
            let mut lines = Vec::new();
            let mut failed = 0;
            for local in args["files"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                match work::files_to_send(Path::new(local), to) {
                    Err(e) => {
                        failed += 1;
                        lines.push(format!("✗ {local}: {e:#}"));
                    }
                    Ok(files) => {
                        for (path, remote) in files {
                            if r.cancel.load(Ordering::Relaxed) {
                                bail!("stopped by the user in Portlight ({} sent)", lines.len());
                            }
                            match work::send_file(tn, address, &path, &remote, admin) {
                                Ok(w) => lines.push(format!("✓ {} → {} ({})", path.display(),
                                                            w.path.as_deref().unwrap_or(&remote), size(w.size.unwrap_or(0)))),
                                Err(e) => {
                                    failed += 1;
                                    lines.push(format!("✗ {}: {e:#}", path.display()));
                                }
                            }
                        }
                    }
                }
            }
            let sent = lines.len() - failed;
            let head = if failed == 0 { format!("{sent} sent") } else { format!("{sent} sent, {failed} not") };
            let text = format!("{head}\n{}", lines.join("\n"));
            Ok(if failed == 0 { mcp::text(text) } else { mcp::error(text) })
        }
        "receive_files" => {
            let to = arg_str(args, "to").context("receive_files needs the folder on this computer")?;
            let mut lines = Vec::new();
            let mut failed = 0;
            for remote in args["files"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                if r.cancel.load(Ordering::Relaxed) {
                    bail!("stopped by the user in Portlight");
                }
                match work::receive_file(tn, address, remote, Path::new(to), admin) {
                    Ok((path, n)) => lines.push(format!("✓ {remote} → {} ({})", path.display(), size(n))),
                    Err(e) => {
                        failed += 1;
                        lines.push(format!("✗ {remote}: {e:#}"));
                    }
                }
            }
            let got = lines.len() - failed;
            let head = if failed == 0 { format!("{got} received") } else { format!("{got} received, {failed} not") };
            let text = format!("{head}\n{}", lines.join("\n"));
            Ok(if failed == 0 { mcp::text(text) } else { mcp::error(text) })
        }
        other => bail!("{other} is not done by commands and files"),
    }
}

// --- the C ABI, for the app -----------------------------------------------------------------------------

fn hub() -> &'static Arc<Hub> {
    static H: OnceLock<Arc<Hub>> = OnceLock::new();
    H.get_or_init(|| Hub::new(ANSWER_WITHIN, crate::tailnet_handle))
}

/// Where Claude's bridge finds the app (this user's runtime folder).
#[unsafe(no_mangle)]
pub extern "C" fn pl_claude_socket_path() -> *mut c_char {
    crate::out(json!(socket_path().display().to_string()))
}

/// Start answering Claude on `path` (null: the default place). `{"ok": true, "path"}`, or why not.
///
/// # Safety
/// `path` is null or a NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pl_claude_start(path: *const c_char) -> *mut c_char {
    // SAFETY: the caller's promise above.
    let path = unsafe { crate::arg(path) }.map(PathBuf::from).unwrap_or_else(socket_path);
    crate::out(match hub().listen(&path) {
        Ok(()) => json!({"ok": true, "path": path.display().to_string()}),
        Err(e) => json!({"ok": false, "error": format!("{e:#}")}),
    })
}

/// Claude's new requests (JSON array of {"id", "tool", "args"}).
#[unsafe(no_mangle)]
pub extern "C" fn pl_claude_calls() -> *mut c_char {
    crate::out(hub().take_new())
}

/// The app's answer to request `id`: an MCP tool result (JSON).
///
/// # Safety
/// `result` is a NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pl_claude_answer(id: u64, result: *const c_char) {
    // SAFETY: the caller's promise above.
    let result = unsafe { crate::arg(result) }
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_else(|| mcp::error("Portlight gave no answer"));
    hub().answer(id, result);
}

/// Request `id` (commands, files) may go ahead on the computer in `plan` ({"computer", "address"}).
///
/// # Safety
/// `plan` is a NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pl_claude_work(id: u64, plan: *const c_char) {
    // SAFETY: the caller's promise above.
    let plan = unsafe { crate::arg(plan) }.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(Value::Null);
    hub().work(id, plan);
}

/// The user stopped Claude on `computer`: its commands and transfers end.
///
/// # Safety
/// `computer` is a NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pl_claude_stop(computer: *const c_char) {
    // SAFETY: the caller's promise above.
    if let Some(c) = unsafe { crate::arg(computer) } {
        hub().stop(&c);
    }
}

/// The work going on (JSON array of {"id", "computer", "tool", "seconds"}).
#[unsafe(no_mangle)]
pub extern "C" fn pl_claude_working() -> *mut c_char {
    crate::out(hub().working())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_socket(name: &str) -> PathBuf {
        #[cfg(windows)]
        return PathBuf::from(format!(r"\\.\pipe\pl-claude-{name}-{}", std::process::id()));
        #[cfg(not(windows))]
        std::env::temp_dir().join(format!("pl-claude-{name}-{}", std::process::id())).join("claude.sock")
    }

    /// The app's side, in a test: answers each new request with `f`.
    fn app(hub: &Arc<Hub>, f: impl Fn(&Value) -> Option<Value> + Send + 'static) {
        let hub = Arc::clone(hub);
        std::thread::spawn(move || {
            for _ in 0..400 {
                for r in hub.take_new().as_array().unwrap() {
                    if let Some(v) = f(r) {
                        hub.answer(r["id"].as_u64().unwrap(), v);
                    }
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        });
    }

    #[test]
    fn a_call_through_the_socket_gets_the_apps_answer() {
        let hub = Hub::new(Duration::from_secs(5), || None);
        let path = temp_socket("answer");
        hub.listen(&path).unwrap();
        app(&hub, |r| Some(mcp::text(format!("{} for {}", r["tool"].as_str().unwrap(), r["args"]["computer"]))));
        let got = mcp::forward(&path, "screenshot", &json!({"computer": "box"}));
        assert_eq!(got["content"][0]["text"], r#"screenshot for "box""#);
        // A second app on the same socket is refused: the first keeps Claude.
        let other = Hub::new(Duration::from_secs(5), || None);
        assert!(other.listen(&path).is_err());
    }

    #[test]
    fn a_slow_answer_comes_back_waiting_and_then_by_its_number() {
        let hub = Hub::new(Duration::from_millis(150), || None);
        let first = hub.handle("click", &json!({"computer": "box"}));
        let text = first["content"][0]["text"].as_str().unwrap().to_owned();
        assert!(text.starts_with("waiting: the user has not answered yet"), "{text}");
        let id: u64 = text.split("request ").nth(1).unwrap().split(':').next().unwrap().parse().unwrap();
        let new = hub.take_new();
        assert_eq!(new[0]["id"], id);
        hub.answer(id, mcp::text("clicked"));
        assert_eq!(hub.handle("wait_for_request", &json!({"id": id}))["content"][0]["text"], "clicked");
        // Given once: a second ask finds nothing.
        assert_eq!(hub.handle("wait_for_request", &json!({"id": id}))["isError"], true);
    }

    #[test]
    fn work_without_the_tailnet_says_so_and_stop_marks_the_computers_requests() {
        let hub = Hub::new(Duration::from_secs(5), || None);
        let h = Arc::clone(&hub);
        let asker = std::thread::spawn(move || h.handle("run_command", &json!({"computer": "box", "command": "make"})));
        let id = loop {
            if let Some(r) = hub.take_new().as_array().unwrap().first() {
                break r["id"].as_u64().unwrap();
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        hub.stop("box");
        assert!(hub.find(id).unwrap().cancel.load(Ordering::Relaxed));
        hub.work(id, json!({"computer": "box", "address": "100.64.0.1"}));
        let got = asker.join().unwrap();
        assert_eq!(got["isError"], true);
        assert!(got["content"][0]["text"].as_str().unwrap().contains("tailnet"));
    }

    #[test]
    fn a_commands_end_reads_well() {
        let w = pl_proto::WorkReply {
            ok: true,
            exit_code: Some(0),
            seconds: Some(12.34),
            user: Some("alice".into()),
            stdout: Some("built\n".into()),
            stdout_bytes: Some(200_000),
            stderr: Some(String::new()),
            ..Default::default()
        };
        let s = describe_run(&w, false, 3600);
        assert!(s.starts_with("exit code 0 · 12.3 s · as alice"), "{s}");
        assert!(s.contains("--- stdout (the last 6 bytes of 195.3 KB) ---\nbuilt"), "{s}");
        assert!(!s.contains("stderr"));
        let stopped = describe_run(&pl_proto::WorkReply { signal: Some(15), ..w }, true, 3600);
        assert!(stopped.starts_with("stopped by the user"));
    }
}
