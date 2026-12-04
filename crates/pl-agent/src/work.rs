//! Claude's work on this computer (M6, 19/11/2026): commands and files, asked for by the user's own app.
//!
//! The tailnet's work port (`pl_proto::AGENT_WORK_PORT`, the owner's devices only) is forwarded to a Unix
//! socket in a folder only root may open, so no other account of this computer can reach it. Everything runs
//! as the computer's user (his decision, 19/11/2026: «Ως ο χρήστης»): the user on the screen, else the first
//! ordinary account. `admin` runs it as root. Which of these Claude may ask for is up to the app's switches.
//!
//! A command runs in the user's login shell (`-l -c`), so their own PATH and tools apply, in a session of
//! its own (a stop or a time-out ends all it started). Its output is kept, the newest 64 KB of each stream:
//! the end of a build is what tells. Jobs outlive the connection that started them; the app asks again.

use std::collections::{BTreeMap, VecDeque};
use std::ffi::{CStr, CString, c_char};
use std::io::{BufRead as _, BufReader, Read, Write};
use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::{CommandExt as _, ExitStatusExt as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant, UNIX_EPOCH};

use anyhow::{Context as _, Result, anyhow, bail};
use pl_proto::{FileEntry, WorkReply, WorkRequest};

/// The work socket: its folder is root's alone (0700).
pub const SOCKET: &str = "/run/portlight-agent/work.sock";
/// The newest output kept of each stream.
const KEEP: usize = 64 * 1024;
/// Ended jobs kept for the app to read.
const KEEP_JOBS: usize = 32;
const MAX_LINE: u64 = 1 << 20;
const MAX_ENTRIES: usize = 2000;
/// The longest one `Job` request waits (the app asks again).
const LONGEST_WAIT: Duration = Duration::from_secs(60);
/// After a stop or a time-out, how long the command has to end before it is killed.
const GRACE: Duration = Duration::from_secs(5);

static READY: AtomicBool = AtomicBool::new(false);

/// Whether the work socket listens (the agent then says "work" in its info).
pub fn ready() -> bool {
    READY.load(Ordering::Relaxed)
}

/// Listen on `path` (made only root's) and serve each request on a thread of its own.
pub fn start(path: &Path) -> Result<()> {
    let dir = path.parent().context("the socket's folder")?;
    std::fs::create_dir_all(dir)?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    let _ = std::fs::remove_file(path);
    let listener = UnixListener::bind(path).with_context(|| format!("listen on {}", path.display()))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    std::thread::Builder::new().name("work".into()).spawn(move || {
        for conn in listener.incoming() {
            match conn {
                Ok(c) => {
                    let _ = std::thread::Builder::new().name("work-request".into()).spawn(move || serve(c));
                }
                Err(e) => {
                    eprintln!("[work] {e}");
                    std::thread::sleep(Duration::from_millis(200));
                }
            }
        }
    })?;
    READY.store(true, Ordering::Relaxed);
    eprintln!("[work] commands and files on {}", path.display());
    Ok(())
}

fn serve(conn: UnixStream) {
    let _ = conn.set_read_timeout(Some(Duration::from_secs(300)));
    let Ok(read_half) = conn.try_clone() else { return };
    let mut reader = BufReader::new(read_half);
    let mut writer = conn;
    let mut line = String::new();
    let request = match (&mut reader).take(MAX_LINE).read_line(&mut line) {
        Ok(0) => return,
        Ok(_) => serde_json::from_str::<WorkRequest>(&line).map_err(|e| anyhow!("not a work request: {e}")),
        Err(e) => Err(anyhow!("read: {e}")),
    };
    // Claude at work: no new version goes in meanwhile (`update`); the app's looks at its list do not count.
    let _busy = request.as_ref().is_ok_and(WorkRequest::is_use).then(crate::busy::Busy::start);
    let result = request.and_then(|r| handle(r, &mut reader, &mut writer));
    if let Err(e) = result {
        let _ = answer(&mut writer, &WorkReply::fail(format!("{e:#}")));
    }
}

fn answer(w: &mut impl Write, reply: &WorkReply) -> Result<()> {
    let mut line = serde_json::to_vec(reply)?;
    line.push(b'\n');
    w.write_all(&line)?;
    Ok(())
}

/// One request. The answer is written here (a read's bytes follow it); an error is answered by the caller.
fn handle(request: WorkRequest, reader: &mut BufReader<UnixStream>, writer: &mut UnixStream) -> Result<()> {
    match request {
        WorkRequest::Run { command, cwd, admin, timeout_s } => {
            let user = who(admin)?;
            eprintln!("[work] run as {}: {}", user.name, one_line(&command));
            let job = run(&command, cwd.as_deref(), &user, Duration::from_secs(timeout_s.max(1)))?;
            answer(writer, &job.reply())
        }
        WorkRequest::Job { job, wait_ms } => {
            let job = find(job)?;
            job.wait(Duration::from_millis(wait_ms).min(LONGEST_WAIT));
            answer(writer, &job.reply())
        }
        WorkRequest::Stop { job } => {
            let job = find(job)?;
            job.stop();
            job.wait(GRACE + Duration::from_secs(1));
            answer(writer, &job.reply())
        }
        WorkRequest::List { path, admin } => {
            let user = who(admin)?;
            answer(writer, &list(&user, &path)?)
        }
        WorkRequest::Read { path, admin } => {
            let user = who(admin)?;
            let (file, reply) = open_to_read(&user, &path)?;
            answer(writer, &reply)?;
            let size = reply.size.unwrap_or(0);
            let sent = pl_proto::copy_big(&mut file.take(size), writer)?;
            if sent != size {
                bail!("{path}: the file shrank while it was read ({sent} of {size} bytes)");
            }
            Ok(())
        }
        WorkRequest::Write { path, size, mode, admin, unique } => {
            let user = who(admin)?;
            let reply = write(&user, &path, size, mode, unique, reader)?;
            answer(writer, &reply)
        }
        WorkRequest::Places => {
            let user = the_user()?;
            answer(writer, &places(&user)?)
        }
        WorkRequest::Thumbnail { max_w, max_h } => answer(writer, &crate::rdp::thumbnail(max_w, max_h)?),
        WorkRequest::Recording { on } => {
            crate::rdp::set_recording(on);
            answer(writer, &WorkReply { ok: true, ..WorkReply::default() })
        }
        WorkRequest::Update => {
            crate::update::now()?;
            eprintln!("[work] update now, asked from the app");
            answer(writer, &WorkReply { ok: true, ..WorkReply::default() })
        }
        r if crate::bridge::is_bridge(&r) => answer(writer, &crate::bridge::request(r)?),
        r => bail!("not a work request this agent knows: {r:?}"),
    }
}

fn one_line(s: &str) -> String {
    let first = s.lines().next().unwrap_or("");
    let mut out: String = first.chars().take(120).collect();
    if out.len() < s.len() {
        out.push('…');
    }
    out
}

// --- whose rights ---------------------------------------------------------------------------------------

/// An account of this computer.
#[derive(Debug, Clone, PartialEq)]
pub struct User {
    pub name: String,
    pub uid: u32,
    pub gid: u32,
    pub home: PathBuf,
    pub shell: PathBuf,
    /// Every group it is in (its own included).
    pub groups: Vec<libc::gid_t>,
}

/// The account with this number, as the system knows it (local files, or a directory service).
pub fn by_uid(uid: u32) -> Option<User> {
    // SAFETY: getpwuid_r fills `pwd` with pointers into `buf`, both alive while they are read here.
    unsafe {
        let mut pwd: libc::passwd = std::mem::zeroed();
        let mut buf = vec![0 as c_char; 16 * 1024];
        let mut found: *mut libc::passwd = std::ptr::null_mut();
        if libc::getpwuid_r(uid, &mut pwd, buf.as_mut_ptr(), buf.len(), &mut found) != 0 || found.is_null() {
            return None;
        }
        let text = |p: *const c_char| if p.is_null() { String::new() } else { CStr::from_ptr(p).to_string_lossy().into_owned() };
        let name = text(pwd.pw_name);
        let shell = text(pwd.pw_shell);
        Some(User {
            groups: groups_of(&name, pwd.pw_gid),
            name,
            uid,
            gid: pwd.pw_gid,
            home: PathBuf::from(text(pwd.pw_dir)),
            shell: PathBuf::from(if shell.is_empty() { "/bin/sh".to_owned() } else { shell }),
        })
    }
}

fn groups_of(name: &str, gid: libc::gid_t) -> Vec<libc::gid_t> {
    let Ok(c) = CString::new(name) else { return vec![gid] };
    let mut n: libc::c_int = 64;
    loop {
        let mut groups = vec![0 as libc::gid_t; n as usize];
        let wanted = n;
        // SAFETY: `groups` holds `n` entries; getgrouplist writes at most that many and sets `n`.
        let r = unsafe { libc::getgrouplist(c.as_ptr(), gid, groups.as_mut_ptr(), &mut n) };
        if r >= 0 {
            groups.truncate(n as usize);
            return groups;
        }
        if n <= wanted {
            n = wanted * 2; // older glibc does not say how many
        }
        if n > 65536 {
            return vec![gid];
        }
    }
}

/// An account people sign in to: a number from 1000 (Debian, Ubuntu, Fedora…) and a real shell.
fn ordinary(u: &User) -> bool {
    let shell = u.shell.to_string_lossy();
    (1000..60000).contains(&u.uid) && !shell.ends_with("nologin") && !shell.ends_with("false")
}

/// The computer's user: whoever is on the screen; on a computer without one (a server, the login screen),
/// the first ordinary account.
pub fn the_user() -> Result<User> {
    if let Some((uid, _)) = crate::layout::screen_user()
        && let Some(u) = by_uid(uid)
        && ordinary(&u)
    {
        return Ok(u);
    }
    let passwd = std::fs::read_to_string("/etc/passwd").unwrap_or_default();
    passwd
        .lines()
        .filter_map(|l| l.split(':').nth(2)?.parse::<u32>().ok())
        .filter_map(by_uid)
        .filter(ordinary)
        .min_by_key(|u| u.uid)
        .context("this computer has no user account to work as")
}

fn who(admin: bool) -> Result<User> {
    if admin { by_uid(0).context("no root account") } else { the_user() }
}

/// `~`, `~/…` and relative paths are in the user's home.
pub fn resolve(user: &User, path: &str) -> PathBuf {
    if path == "~" || path.is_empty() {
        user.home.clone()
    } else if let Some(rest) = path.strip_prefix("~/") {
        user.home.join(rest)
    } else if Path::new(path).is_absolute() {
        PathBuf::from(path)
    } else {
        user.home.join(path)
    }
}

/// Run `f` with `user`'s rights over files: on a thread of its own, whose file identity (and groups) are the
/// user's (system calls of that thread only: glibc's own calls would change every thread of the agent). Root
/// loses its power over files with it. The thread ends after, so nothing else runs with that identity.
fn as_user<R: Send + 'static>(user: &User, f: impl FnOnce() -> R + Send + 'static) -> Result<R> {
    let (uid, gid, groups) = (user.uid, user.gid, user.groups.clone());
    // SAFETY: plain system calls.
    let me = unsafe { libc::geteuid() };
    std::thread::Builder::new()
        .name("work-files".into())
        .spawn(move || -> Result<R> {
            if uid != me {
                // SAFETY: system calls on this thread's own credentials; `groups` outlives the call.
                unsafe {
                    if libc::syscall(libc::SYS_setgroups, groups.len(), groups.as_ptr()) != 0 {
                        bail!("take the user's groups: {}", std::io::Error::last_os_error());
                    }
                    libc::syscall(libc::SYS_setfsgid, gid);
                    libc::syscall(libc::SYS_setfsuid, uid);
                    // setfsuid answers with the identity before; asked for an impossible one, with the current.
                    if libc::syscall(libc::SYS_setfsuid, u32::MAX) as u32 != uid
                        || libc::syscall(libc::SYS_setfsgid, u32::MAX) as u32 != gid
                    {
                        bail!("could not take the user's file rights");
                    }
                }
            }
            Ok(f())
        })?
        .join()
        .map_err(|_| anyhow!("the file thread failed"))?
}

// --- commands -------------------------------------------------------------------------------------------

/// The newest bytes of a stream, and how many there were.
#[derive(Default)]
struct Tail {
    bytes: VecDeque<u8>,
    total: u64,
}

impl Tail {
    fn push(&mut self, data: &[u8]) {
        self.total += data.len() as u64;
        self.bytes.extend(data);
        let over = self.bytes.len().saturating_sub(KEEP);
        self.bytes.drain(..over);
    }

    fn text(&self) -> String {
        let (a, b) = self.bytes.as_slices();
        let mut v = Vec::with_capacity(a.len() + b.len());
        v.extend_from_slice(a);
        v.extend_from_slice(b);
        String::from_utf8_lossy(&v).into_owned()
    }
}

struct Ended {
    exit_code: Option<i32>,
    signal: Option<i32>,
    timed_out: bool,
    seconds: f64,
}

#[derive(Default)]
struct Out {
    stdout: Tail,
    stderr: Tail,
    ended: Option<Ended>,
    timed_out: bool,
}

pub struct Job {
    id: u64,
    user: String,
    pid: i32,
    started: Instant,
    out: Mutex<Out>,
    changed: Condvar,
}

impl Job {
    fn wait(&self, at_most: Duration) {
        let deadline = Instant::now() + at_most;
        let mut out = self.out.lock().unwrap();
        while out.ended.is_none() {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            out = self.changed.wait_timeout(out, left).unwrap().0;
        }
    }

    fn running(&self) -> bool {
        self.out.lock().unwrap().ended.is_none()
    }

    /// End its whole session: TERM, and KILL after the grace time.
    fn stop(self: &Arc<Self>) {
        if !self.running() {
            return;
        }
        signal_group(self.pid, libc::SIGTERM);
        let job = Arc::clone(self);
        std::thread::spawn(move || {
            job.wait(GRACE);
            if job.running() {
                signal_group(job.pid, libc::SIGKILL);
            }
        });
    }

    fn reply(&self) -> WorkReply {
        let out = self.out.lock().unwrap();
        let ended = out.ended.as_ref();
        WorkReply {
            ok: true,
            job: Some(self.id),
            user: Some(self.user.clone()),
            running: Some(ended.is_none()),
            exit_code: ended.and_then(|e| e.exit_code),
            signal: ended.and_then(|e| e.signal),
            timed_out: Some(ended.map(|e| e.timed_out).unwrap_or(out.timed_out)),
            seconds: Some(ended.map(|e| e.seconds).unwrap_or_else(|| self.started.elapsed().as_secs_f64())),
            stdout: Some(out.stdout.text()),
            stderr: Some(out.stderr.text()),
            stdout_bytes: Some(out.stdout.total),
            stderr_bytes: Some(out.stderr.total),
            ..WorkReply::default()
        }
    }
}

fn signal_group(pid: i32, signal: i32) {
    // SAFETY: a plain system call; the job's process leads its own group (setsid).
    unsafe {
        libc::kill(-pid, signal);
    }
}

fn jobs() -> &'static Mutex<BTreeMap<u64, Arc<Job>>> {
    static J: OnceLock<Mutex<BTreeMap<u64, Arc<Job>>>> = OnceLock::new();
    J.get_or_init(|| Mutex::new(BTreeMap::new()))
}

fn find(id: u64) -> Result<Arc<Job>> {
    jobs().lock().unwrap().get(&id).cloned().with_context(|| format!("no job {id} (the agent restarted, or it ended long ago)"))
}

/// The system's language, for the command's messages.
fn lang() -> String {
    std::fs::read_to_string("/etc/default/locale")
        .ok()
        .and_then(|t| t.lines().find_map(|l| l.strip_prefix("LANG=").map(|v| v.trim_matches('"').to_owned())))
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "C.UTF-8".to_owned())
}

/// Start `command` as `user`, in `cwd` (else their home), ended after `timeout`.
pub fn run(command: &str, cwd: Option<&str>, user: &User, timeout: Duration) -> Result<Arc<Job>> {
    let dir = cwd.map(|c| resolve(user, c)).unwrap_or_else(|| user.home.clone());
    let mut cmd = Command::new(&user.shell);
    cmd.arg("-l")
        .arg("-c")
        .arg(command)
        .current_dir(&dir)
        .env_clear()
        .env("HOME", &user.home)
        .env("USER", &user.name)
        .env("LOGNAME", &user.name)
        .env("SHELL", &user.shell)
        .env("PATH", "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin")
        .env("LANG", lang())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let runtime = format!("/run/user/{}", user.uid);
    if Path::new(&runtime).is_dir() {
        cmd.env("XDG_RUNTIME_DIR", &runtime).env("DBUS_SESSION_BUS_ADDRESS", format!("unix:path={runtime}/bus"));
    }
    // SAFETY: plain system call.
    let me = unsafe { libc::geteuid() };
    let drop_to = (user.uid != me).then(|| (user.uid, user.gid, user.groups.clone()));
    // SAFETY: between fork and exec only system calls, on memory made before the fork.
    unsafe {
        cmd.pre_exec(move || {
            if libc::setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            if let Some((uid, gid, groups)) = &drop_to
                && (libc::setgroups(groups.len(), groups.as_ptr()) != 0 || libc::setgid(*gid) != 0 || libc::setuid(*uid) != 0)
            {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = cmd.spawn().with_context(|| {
        if dir.is_dir() { format!("start {}", user.shell.display()) } else { format!("no folder {}", dir.display()) }
    })?;
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let job = Arc::new(Job {
        id: NEXT.fetch_add(1, Ordering::Relaxed),
        user: user.name.clone(),
        pid: child.id() as i32,
        started: Instant::now(),
        out: Mutex::new(Out::default()),
        changed: Condvar::new(),
    });
    let mut readers = Vec::new();
    for (pipe, is_err) in [(child.stdout.take().map(|p| Box::new(p) as Box<dyn Read + Send>), false),
                           (child.stderr.take().map(|p| Box::new(p) as Box<dyn Read + Send>), true)] {
        let Some(mut pipe) = pipe else { continue };
        let job = Arc::clone(&job);
        readers.push(std::thread::spawn(move || {
            let mut buf = [0u8; 16 * 1024];
            while let Ok(n) = pipe.read(&mut buf) {
                if n == 0 {
                    break;
                }
                let mut out = job.out.lock().unwrap();
                if is_err { out.stderr.push(&buf[..n]) } else { out.stdout.push(&buf[..n]) }
            }
        }));
    }
    let waiter = Arc::clone(&job);
    std::thread::Builder::new().name("work-job".into()).spawn(move || {
        let _busy = crate::busy::Busy::start(); // a command still running
        let job = waiter;
        let mut term_at: Option<Instant> = None;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break Some(status),
                Ok(None) => {}
                Err(e) => {
                    eprintln!("[work] job {}: {e}", job.id);
                    break None;
                }
            }
            if term_at.is_none() && job.started.elapsed() > timeout {
                job.out.lock().unwrap().timed_out = true;
                signal_group(job.pid, libc::SIGTERM);
                term_at = Some(Instant::now());
            }
            if let Some(t) = term_at
                && t.elapsed() > GRACE
            {
                signal_group(job.pid, libc::SIGKILL);
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        // The output that is still on its way; a program it started and left running may keep the pipes open,
        // so not for long.
        let until = Instant::now() + Duration::from_secs(2);
        for r in readers {
            while !r.is_finished() && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        let mut out = job.out.lock().unwrap();
        let timed_out = out.timed_out;
        out.ended = Some(Ended {
            exit_code: status.and_then(|s| s.code()),
            signal: status.and_then(|s| s.signal()),
            timed_out,
            seconds: job.started.elapsed().as_secs_f64(),
        });
        drop(out);
        job.changed.notify_all();
    })?;
    let mut all = jobs().lock().unwrap();
    all.insert(job.id, Arc::clone(&job));
    // Forget the oldest ended jobs.
    let ended: Vec<u64> = all.iter().filter(|(_, j)| !j.running()).map(|(id, _)| *id).collect();
    for id in ended.iter().take(ended.len().saturating_sub(KEEP_JOBS)) {
        all.remove(id);
    }
    Ok(job)
}

// --- files ----------------------------------------------------------------------------------------------

fn seconds(t: std::io::Result<std::time::SystemTime>) -> u64 {
    t.ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs()).unwrap_or(0)
}

/// A folder's entries, folders first, then by name.
pub fn list(user: &User, path: &str) -> Result<WorkReply> {
    let dir = resolve(user, path);
    let shown = dir.clone();
    let (mut entries, more) = as_user(user, move || -> Result<(Vec<FileEntry>, bool)> {
        let mut entries = Vec::new();
        let mut more = false;
        for e in std::fs::read_dir(&dir).with_context(|| format!("{}", dir.display()))? {
            let e = e?;
            if entries.len() >= MAX_ENTRIES {
                more = true;
                break;
            }
            let meta = e.path().symlink_metadata();
            let (kind, size, modified) = match &meta {
                Ok(m) if m.is_dir() => ("dir", 0, seconds(m.modified())),
                Ok(m) if m.is_file() => ("file", m.len(), seconds(m.modified())),
                Ok(m) if m.file_type().is_symlink() => ("link", 0, seconds(m.modified())),
                Ok(m) => ("other", 0, seconds(m.modified())),
                Err(_) => ("other", 0, 0),
            };
            let name = e.file_name().to_string_lossy().into_owned();
            let hidden = name.starts_with('.');
            entries.push(FileEntry { name, kind: kind.to_owned(), size, modified, hidden });
        }
        Ok((entries, more))
    })??;
    entries.sort_by(|a, b| (a.kind != "dir", &a.name).cmp(&(b.kind != "dir", &b.name)));
    Ok(WorkReply {
        ok: true,
        user: Some(user.name.clone()),
        path: Some(shown.display().to_string()),
        entries: Some(entries),
        more: Some(more),
        ..WorkReply::default()
    })
}

/// Open a file to send it: the file, and the answer that goes before its bytes.
pub fn open_to_read(user: &User, path: &str) -> Result<(std::fs::File, WorkReply)> {
    let file = resolve(user, path);
    let shown = file.clone();
    let (f, meta) = as_user(user, move || -> Result<(std::fs::File, std::fs::Metadata)> {
        let f = std::fs::File::open(&file).with_context(|| format!("{}", file.display()))?;
        let meta = f.metadata()?;
        if meta.is_dir() {
            bail!("{} is a folder", file.display());
        }
        Ok((f, meta))
    })??;
    let reply = WorkReply {
        ok: true,
        user: Some(user.name.clone()),
        path: Some(shown.display().to_string()),
        size: Some(meta.len()),
        mode: Some(meta.permissions().mode() & 0o7777),
        ..WorkReply::default()
    };
    Ok((f, reply))
}

/// The user's own folders (M12), by the XDG rules: `~/.config/user-dirs.dirs` names them, in the user's
/// language («Λήψεις»); without it, the English names. Only the ones there.
pub fn places(user: &User) -> Result<WorkReply> {
    let home = user.home.clone();
    let found = as_user(user, move || {
        let dirs = std::fs::read_to_string(home.join(".config/user-dirs.dirs")).unwrap_or_default();
        let mut out = serde_json::Map::new();
        out.insert("home".into(), home.display().to_string().into());
        for (key, xdg, english) in [("desktop", "DESKTOP", "Desktop"), ("downloads", "DOWNLOAD", "Downloads"),
                                    ("documents", "DOCUMENTS", "Documents")] {
            let dir = user_dir(&dirs, xdg, &home).unwrap_or_else(|| home.join(english));
            // XDG: a folder set to the home itself is turned off.
            if dir != home && dir.is_dir() {
                out.insert(key.into(), dir.display().to_string().into());
            }
        }
        out
    })?;
    Ok(WorkReply { ok: true, user: Some(user.name.clone()), data: Some(found.into()), ..WorkReply::default() })
}

/// `XDG_<name>_DIR="$HOME/…"` (or an absolute path) in a user-dirs.dirs file.
fn user_dir(dirs: &str, name: &str, home: &Path) -> Option<PathBuf> {
    let key = format!("XDG_{name}_DIR=");
    let line = dirs.lines().map(str::trim).find(|l| l.starts_with(&key))?;
    let value = line[key.len()..].trim().trim_matches('"');
    if let Some(rest) = value.strip_prefix("$HOME") {
        Some(home.join(rest.trim_start_matches('/')))
    } else if value.starts_with('/') {
        Some(PathBuf::from(value))
    } else {
        None
    }
}

/// Move `from` to `to` only if nothing is at `to` (false: something is). One step, so two files sent at once
/// never take the same name. A file system without it (some network ones) gets a look first.
fn move_if_free(from: &Path, to: &Path) -> std::io::Result<bool> {
    let (Ok(f), Ok(t)) = (CString::new(from.as_os_str().as_encoded_bytes()), CString::new(to.as_os_str().as_encoded_bytes())) else {
        return Err(std::io::Error::other("a NUL in a file name"));
    };
    // SAFETY: two NUL-terminated paths, alive during the call.
    let r = unsafe { libc::renameat2(libc::AT_FDCWD, f.as_ptr(), libc::AT_FDCWD, t.as_ptr(), libc::RENAME_NOREPLACE) };
    if r == 0 {
        return Ok(true);
    }
    let e = std::io::Error::last_os_error();
    match e.raw_os_error() {
        Some(libc::EEXIST) => Ok(false),
        Some(libc::EINVAL | libc::ENOSYS) => {
            if to.symlink_metadata().is_ok() {
                return Ok(false);
            }
            std::fs::rename(from, to).map(|_| true)
        }
        _ => Err(e),
    }
}

/// Take `size` bytes from `from` into a new file at `path`, made by the user (so it is theirs). Written next
/// to it first and moved in place at the end, so a cut connection leaves no half file. `unique` (the owner's
/// files): never over one there, the first free «name (1).ext» instead.
pub fn write(user: &User, path: &str, size: u64, mode: Option<u32>, unique: bool, from: &mut impl Read) -> Result<WorkReply> {
    let target = resolve(user, path);
    let name = target.file_name().context("no file name")?.to_string_lossy().into_owned();
    // A name of its own: two files of one name may come at once (the owner's, side by side).
    static PART: AtomicU64 = AtomicU64::new(0);
    let part = target.with_file_name(format!(".{name}.{}.portlight-part", PART.fetch_add(1, Ordering::Relaxed)));
    let mode = mode.unwrap_or(0o644) & 0o7777;
    let (t, p) = (target.clone(), part.clone());
    let mut file = as_user(user, move || -> Result<std::fs::File> {
        if let Some(dir) = t.parent() {
            std::fs::create_dir_all(dir).with_context(|| format!("make {}", dir.display()))?;
        }
        if t.is_dir() {
            bail!("{} is a folder", t.display());
        }
        std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(mode).open(&p)
            .with_context(|| format!("{}", t.display()))
    })??;
    let copied = pl_proto::copy_big(&mut from.take(size), &mut file);
    let done = match copied {
        Ok(n) if n == size => file
            .set_permissions(std::fs::Permissions::from_mode(mode))
            .and_then(|_| file.sync_all())
            .map_err(anyhow::Error::from),
        Ok(n) => Err(anyhow!("the connection ended after {n} of {size} bytes")),
        Err(e) => Err(e.into()),
    };
    drop(file);
    let (t, p) = (target.clone(), part.clone());
    let ok = done.is_ok();
    let placed = as_user(user, move || -> Result<PathBuf> {
        if !ok {
            let _ = std::fs::remove_file(&p);
            return Ok(t);
        }
        if !unique {
            std::fs::rename(&p, &t).with_context(|| format!("{}", t.display()))?;
            return Ok(t);
        }
        for n in 0..10_000 {
            let candidate = t.with_file_name(pl_proto::numbered(&name, n));
            match move_if_free(&p, &candidate) {
                Ok(true) => return Ok(candidate),
                Ok(false) => continue,
                Err(e) => {
                    let _ = std::fs::remove_file(&p);
                    return Err(anyhow!("{}: {e}", candidate.display()));
                }
            }
        }
        let _ = std::fs::remove_file(&p);
        bail!("{}: no free name for it", t.display())
    })??;
    done?;
    Ok(WorkReply {
        ok: true,
        user: Some(user.name.clone()),
        path: Some(placed.display().to_string()),
        size: Some(size),
        mode: Some(mode),
        ..WorkReply::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn me() -> User {
        // SAFETY: plain system call.
        by_uid(unsafe { libc::geteuid() }).expect("the test's own account")
    }

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("pl-work-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn a_command_gives_its_exit_code_and_both_outputs() {
        let job = run("echo out; echo err >&2; exit 3", None, &me(), Duration::from_secs(20)).unwrap();
        job.wait(Duration::from_secs(20));
        let r = job.reply();
        assert_eq!((r.running, r.exit_code, r.timed_out), (Some(false), Some(3), Some(false)), "{r:?}");
        assert_eq!(r.stdout.as_deref(), Some("out\n"));
        assert_eq!(r.stderr.as_deref(), Some("err\n"));
        assert_eq!(r.user, Some(me().name));
    }

    #[test]
    fn a_command_runs_in_the_folder_asked_for() {
        let d = temp("cwd");
        let job = run("pwd", Some(d.to_str().unwrap()), &me(), Duration::from_secs(20)).unwrap();
        job.wait(Duration::from_secs(20));
        assert_eq!(job.reply().stdout.unwrap().trim(), d.to_str().unwrap());
        let missing = run("true", Some("/no/such/folder/here"), &me(), Duration::from_secs(5));
        assert!(format!("{:#}", missing.err().unwrap()).contains("no folder"));
    }

    #[test]
    fn a_command_past_its_time_is_ended_with_all_it_started() {
        let job = run("sleep 30 & sleep 30; echo never", None, &me(), Duration::from_millis(300)).unwrap();
        job.wait(Duration::from_secs(20));
        let r = job.reply();
        assert_eq!((r.running, r.timed_out), (Some(false), Some(true)), "{r:?}");
        assert_eq!(r.signal, Some(libc::SIGTERM));
        assert!(!r.stdout.unwrap().contains("never"));
    }

    #[test]
    fn a_stopped_command_ends() {
        let job = run("sleep 30", None, &me(), Duration::from_secs(60)).unwrap();
        std::thread::sleep(Duration::from_millis(100));
        job.stop();
        job.wait(Duration::from_secs(10));
        assert_eq!(job.reply().running, Some(false));
    }

    #[test]
    fn only_the_newest_output_is_kept() {
        let mut t = Tail::default();
        t.push(&vec![b'a'; KEEP]);
        t.push(b"end");
        assert_eq!(t.total, KEEP as u64 + 3);
        assert_eq!(t.bytes.len(), KEEP);
        assert!(t.text().ends_with("aend"));
    }

    #[test]
    fn paths_are_in_the_users_home() {
        let u = User { home: "/home/a".into(), ..me() };
        assert_eq!(resolve(&u, "~"), PathBuf::from("/home/a"));
        assert_eq!(resolve(&u, "~/x/y"), PathBuf::from("/home/a/x/y"));
        assert_eq!(resolve(&u, "src"), PathBuf::from("/home/a/src"));
        assert_eq!(resolve(&u, "/etc/hosts"), PathBuf::from("/etc/hosts"));
    }

    #[test]
    fn files_go_both_ways_and_folders_list() {
        let d = temp("files");
        let user = me();
        let path = d.join("new/dir/hello.sh");
        let body = b"#!/bin/sh\necho hi\n".to_vec();
        let r = write(&user, path.to_str().unwrap(), body.len() as u64, Some(0o755), false, &mut &body[..]).unwrap();
        assert_eq!(r.size, Some(body.len() as u64));
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o755);
        let (mut f, reply) = open_to_read(&user, path.to_str().unwrap()).unwrap();
        let mut back = Vec::new();
        f.read_to_end(&mut back).unwrap();
        assert_eq!((back, reply.size), (body.clone(), Some(body.len() as u64)));
        let l = list(&user, d.join("new").to_str().unwrap()).unwrap();
        let entries = l.entries.unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!((entries[0].name.as_str(), entries[0].kind.as_str()), ("dir", "dir"));
        // A short body leaves nothing behind.
        let cut = write(&user, d.join("cut.bin").to_str().unwrap(), 100, None, false, &mut &b"only ten.."[..]);
        assert!(cut.is_err());
        assert!(std::fs::read_dir(&d).unwrap().flatten().all(|e| !e.file_name().to_string_lossy().starts_with(".cut.bin")));
        assert!(!d.join("cut.bin").exists());
    }

    #[test]
    fn the_owners_files_never_go_over_one_there() {
        let d = temp("unique");
        let user = me();
        let at = d.join("photo.jpg");
        let at = at.to_str().unwrap();
        let first = write(&user, at, 3, None, true, &mut &b"one"[..]).unwrap();
        let second = write(&user, at, 3, None, true, &mut &b"two"[..]).unwrap();
        let third = write(&user, at, 5, None, true, &mut &b"three"[..]).unwrap();
        assert_eq!(first.path.as_deref(), Some(at));
        assert_eq!(second.path, Some(d.join("photo (1).jpg").display().to_string()));
        assert_eq!(third.path, Some(d.join("photo (2).jpg").display().to_string()));
        assert_eq!(std::fs::read(d.join("photo.jpg")).unwrap(), b"one");
        assert_eq!(std::fs::read(d.join("photo (2).jpg")).unwrap(), b"three");
        // Claude's take the place of one, as before.
        write(&user, at, 4, None, false, &mut &b"four"[..]).unwrap();
        assert_eq!(std::fs::read(d.join("photo.jpg")).unwrap(), b"four");
        // Nothing left half-way.
        let left: Vec<_> = std::fs::read_dir(&d).unwrap().flatten().map(|e| e.file_name()).collect();
        assert_eq!(left.len(), 3, "{left:?}");
    }

    #[test]
    fn the_users_folders_are_found_in_their_language() {
        let d = temp("places");
        std::fs::create_dir_all(d.join(".config")).unwrap();
        std::fs::create_dir_all(d.join("Λήψεις")).unwrap();
        std::fs::create_dir_all(d.join("Desktop")).unwrap();
        std::fs::write(d.join(".config/user-dirs.dirs"),
                       "# written by xdg-user-dirs-update\nXDG_DOWNLOAD_DIR=\"$HOME/Λήψεις\"\nXDG_DOCUMENTS_DIR=\"$HOME/Έγγραφα\"\n\
                        XDG_DESKTOP_DIR=\"$HOME/\"\n").unwrap();
        let user = User { home: d.clone(), ..me() };
        let r = places(&user).unwrap();
        let data = r.data.unwrap();
        assert_eq!(data["home"], d.display().to_string());
        assert_eq!(data["downloads"], d.join("Λήψεις").display().to_string());
        // Turned off (the home itself), and not there: left out.
        assert!(data.get("desktop").is_none() && data.get("documents").is_none(), "{data}");
        assert_eq!(user_dir("XDG_MUSIC_DIR=\"/srv/music\"", "MUSIC", &d), Some(PathBuf::from("/srv/music")));
    }

    #[test]
    fn the_users_groups_include_their_own() {
        let u = me();
        assert!(u.groups.contains(&u.gid), "{u:?}");
    }
}
