//! Claude's commands and files on Windows (M7), the same protocol as on Linux (`pl_proto::WorkRequest`).
//!
//! The service listens on 127.0.0.1 and takes only its own tailnet forwarder (the owner of each connection is
//! checked). Commands run as the user signed in at the computer (his decision for M6, «Ως ο χρήστης»: their
//! token, environment and profile), in PowerShell; `admin` runs them as SYSTEM. Each command lives in a job
//! object, so a stop or a time-out ends all it started. Files are read and written with the user's rights
//! (impersonation on a thread of its own), so they belong to the user.

use std::collections::{BTreeMap, VecDeque};
use std::ffi::c_void;
use std::io::{BufRead as _, BufReader, Read, Write};
use std::os::windows::fs::MetadataExt as _;
use std::os::windows::io::FromRawHandle as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant, UNIX_EPOCH};

use anyhow::{Context as _, Result, anyhow, bail};
use base64::Engine as _;
use pl_proto::{FileEntry, WorkReply, WorkRequest};
use windows::Win32::Foundation::{
    CloseHandle, HANDLE, HANDLE_FLAG_INHERIT, SetHandleInformation, WAIT_OBJECT_0,
};
use windows::Win32::Security::{
    DuplicateTokenEx, ImpersonateLoggedOnUser, RevertToSelf, SECURITY_ATTRIBUTES, SecurityImpersonation,
    TOKEN_ACCESS_MASK, TokenPrimary,
};
use windows::Win32::System::Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectExtendedLimitInformation, SetInformationJobObject, TerminateJobObject,
};
use windows::Win32::System::Pipes::CreatePipe;
use windows::Win32::System::RemoteDesktop::WTSQueryUserToken;
use windows::Win32::System::Threading::{
    CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateProcessAsUserW, GetCurrentProcess,
    GetExitCodeProcess, OpenProcessToken, PROCESS_INFORMATION, ResumeThread, STARTF_USESTDHANDLES, STARTUPINFOW,
    WaitForSingleObject,
};
use windows::Win32::UI::Shell::GetUserProfileDirectoryW;
use windows::core::{PCWSTR, PWSTR};

use super::sys::{console_session, wide};

const KEEP: usize = 64 * 1024;
const KEEP_JOBS: usize = 32;
const MAX_LINE: u64 = 1 << 20;
const MAX_ENTRIES: usize = 2000;
const LONGEST_WAIT: Duration = Duration::from_secs(60);

/// Whose rights: a token (closed with it), the account's name and profile folder.
struct Who {
    token: HANDLE,
    name: String,
    home: PathBuf,
}

// SAFETY: a token handle may be used from any thread.
unsafe impl Send for Who {}

impl Drop for Who {
    fn drop(&mut self) {
        // SAFETY: closed once.
        unsafe {
            let _ = CloseHandle(self.token);
        }
    }
}

fn profile_dir(token: HANDLE) -> PathBuf {
    let mut buf = vec![0u16; 512];
    let mut len = buf.len() as u32;
    // SAFETY: the buffer and its length in characters.
    if unsafe { GetUserProfileDirectoryW(token, Some(PWSTR(buf.as_mut_ptr())), &mut len) }.is_ok() {
        let n = buf.iter().position(|&c| c == 0).unwrap_or(0);
        return PathBuf::from(String::from_utf16_lossy(&buf[..n]));
    }
    PathBuf::from(r"C:\Windows\Temp")
}

/// The user signed in at the computer, or SYSTEM for `admin`.
fn who(admin: bool) -> Result<Who> {
    // SAFETY: Win32 token calls; the handles are owned by `Who`.
    unsafe {
        let mut token = HANDLE::default();
        if admin {
            let mut own = HANDLE::default();
            OpenProcessToken(GetCurrentProcess(), TOKEN_ACCESS_MASK(0x0200_0000), &mut own).context("OpenProcessToken")?;
            let r = DuplicateTokenEx(own, TOKEN_ACCESS_MASK(0x0200_0000), None, SecurityImpersonation, TokenPrimary, &mut token);
            let _ = CloseHandle(own);
            r.context("DuplicateTokenEx")?;
            return Ok(Who { token, name: "SYSTEM".into(), home: PathBuf::from(r"C:\Windows\Temp") });
        }
        if WTSQueryUserToken(console_session(), &mut token).is_err() {
            bail!("nobody is signed in at this computer: commands as its user need someone signed in (admin: true \
                   runs them as SYSTEM)");
        }
        let home = profile_dir(token);
        let name = home.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "user".into());
        Ok(Who { token, name, home })
    }
}

fn resolve(who: &Who, path: &str) -> PathBuf {
    if path == "~" || path.is_empty() {
        who.home.clone()
    } else if let Some(rest) = path.strip_prefix("~/").or_else(|| path.strip_prefix("~\\")) {
        who.home.join(rest)
    } else if Path::new(path).is_absolute() {
        PathBuf::from(path)
    } else {
        who.home.join(path)
    }
}

/// Run `f` with `who`'s rights over files, on a thread of its own (impersonation is per thread).
fn as_who<R: Send + 'static>(who: &Who, f: impl FnOnce() -> R + Send + 'static) -> Result<R> {
    let token = who.token.0 as isize;
    let system = who.name == "SYSTEM";
    std::thread::spawn(move || -> Result<R> {
        if !system {
            // SAFETY: the token outlives this thread (the caller waits for it).
            unsafe { ImpersonateLoggedOnUser(HANDLE(token as *mut c_void)) }.context("ImpersonateLoggedOnUser")?;
        }
        let r = f();
        if !system {
            // SAFETY: undo this thread's impersonation.
            unsafe {
                let _ = RevertToSelf();
            }
        }
        Ok(r)
    })
    .join()
    .map_err(|_| anyhow!("the file thread failed"))?
}

// --- jobs ----------------------------------------------------------------------------------------------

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
        String::from_utf8_lossy(&[a, b].concat()).into_owned()
    }
}

#[derive(Default)]
struct Out {
    stdout: Tail,
    stderr: Tail,
    ended: Option<(Option<i32>, bool, f64)>, // exit code, timed out, seconds
    timed_out: bool,
}

struct Job {
    id: u64,
    user: String,
    job: isize,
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

    fn stop(&self) {
        // SAFETY: our job handle, alive while the Job is.
        unsafe {
            let _ = TerminateJobObject(HANDLE(self.job as *mut c_void), 1);
        }
    }

    fn reply(&self) -> WorkReply {
        let out = self.out.lock().unwrap();
        WorkReply {
            ok: true,
            job: Some(self.id),
            user: Some(self.user.clone()),
            running: Some(out.ended.is_none()),
            exit_code: out.ended.and_then(|e| e.0),
            timed_out: Some(out.ended.map(|e| e.1).unwrap_or(out.timed_out)),
            seconds: Some(out.ended.map(|e| e.2).unwrap_or_else(|| self.started.elapsed().as_secs_f64())),
            stdout: Some(out.stdout.text()),
            stderr: Some(out.stderr.text()),
            stdout_bytes: Some(out.stdout.total),
            stderr_bytes: Some(out.stderr.total),
            ..WorkReply::default()
        }
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        // SAFETY: closed once; KILL_ON_JOB_CLOSE ends anything still in it.
        unsafe {
            let _ = CloseHandle(HANDLE(self.job as *mut c_void));
        }
    }
}

fn jobs() -> &'static Mutex<BTreeMap<u64, Arc<Job>>> {
    static J: OnceLock<Mutex<BTreeMap<u64, Arc<Job>>>> = OnceLock::new();
    J.get_or_init(|| Mutex::new(BTreeMap::new()))
}

fn find(id: u64) -> Result<Arc<Job>> {
    jobs().lock().unwrap().get(&id).cloned().with_context(|| format!("no job {id} (the agent restarted, or it ended long ago)"))
}

/// A pipe whose write end the command inherits; the read end stays here.
fn pipe() -> Result<(std::fs::File, HANDLE)> {
    let sa = SECURITY_ATTRIBUTES { nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: std::ptr::null_mut(), bInheritHandle: true.into() };
    let (mut r, mut w) = (HANDLE::default(), HANDLE::default());
    // SAFETY: two handles out; the read end is made not inheritable and owned by a File.
    unsafe {
        CreatePipe(&mut r, &mut w, Some(&sa), 0).context("CreatePipe")?;
        SetHandleInformation(r, HANDLE_FLAG_INHERIT.0, windows::Win32::Foundation::HANDLE_FLAGS(0))?;
        Ok((std::fs::File::from_raw_handle(r.0), w))
    }
}

fn run(command: &str, cwd: Option<&str>, admin: bool, timeout: Duration) -> Result<Arc<Job>> {
    let who = who(admin)?;
    let dir = cwd.map(|c| resolve(&who, c)).unwrap_or_else(|| who.home.clone());
    if !dir.is_dir() {
        bail!("no folder {}", dir.display());
    }
    // PowerShell, its output in UTF-8; the command as -EncodedCommand (UTF-16LE in base64), so nothing in it
    // needs quoting.
    // No progress records: piped, PowerShell writes them to stderr as CLIXML ("Preparing modules for first use",
    // 19/11/2026).
    let script = format!("$ProgressPreference = 'SilentlyContinue'; [Console]::OutputEncoding = [Text.Encoding]::UTF8; \
                          $OutputEncoding = [Text.Encoding]::UTF8\n{command}");
    let utf16: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let line = format!("powershell.exe -NoLogo -NoProfile -NonInteractive -ExecutionPolicy Bypass -EncodedCommand {}",
                       base64::engine::general_purpose::STANDARD.encode(utf16));
    let (out_r, out_w) = pipe()?;
    let (err_r, err_w) = pipe()?;
    // SAFETY: Win32 process and job calls; every handle is closed or owned.
    let (process, job) = unsafe {
        let job = CreateJobObjectW(None, PCWSTR::null()).context("CreateJobObjectW")?;
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        SetInformationJobObject(job, JobObjectExtendedLimitInformation, (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32)?;
        let mut env: *mut c_void = std::ptr::null_mut();
        let have_env = CreateEnvironmentBlock(&mut env, Some(who.token), false).is_ok();
        let si = STARTUPINFOW {
            cb: std::mem::size_of::<STARTUPINFOW>() as u32,
            dwFlags: STARTF_USESTDHANDLES,
            hStdInput: HANDLE::default(),
            hStdOutput: out_w,
            hStdError: err_w,
            ..Default::default()
        };
        let mut cmd = wide(&line);
        let cwd_w = wide(&dir.display().to_string());
        let mut pi = PROCESS_INFORMATION::default();
        let r = CreateProcessAsUserW(Some(who.token), PCWSTR::null(), Some(PWSTR(cmd.as_mut_ptr())), None, None, true,
                                     CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT | CREATE_SUSPENDED,
                                     if have_env { Some(env) } else { None }, PCWSTR(cwd_w.as_ptr()), &si, &mut pi);
        if have_env {
            let _ = DestroyEnvironmentBlock(env);
        }
        let _ = CloseHandle(out_w);
        let _ = CloseHandle(err_w);
        if let Err(e) = r {
            let _ = CloseHandle(job);
            bail!("start PowerShell as {}: {e}", who.name);
        }
        AssignProcessToJobObject(job, pi.hProcess).context("AssignProcessToJobObject")?;
        ResumeThread(pi.hThread);
        let _ = CloseHandle(pi.hThread);
        (pi.hProcess.0 as isize, job.0 as isize)
    };
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let job = Arc::new(Job {
        id: NEXT.fetch_add(1, Ordering::Relaxed),
        user: who.name.clone(),
        job,
        started: Instant::now(),
        out: Mutex::new(Out::default()),
        changed: Condvar::new(),
    });
    let mut readers = Vec::new();
    for (mut pipe, is_err) in [(out_r, false), (err_r, true)] {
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
    std::thread::spawn(move || {
        let _busy = crate::busy::Busy::start(); // a command still running
        let job = waiter;
        let process = HANDLE(process as *mut c_void);
        loop {
            // SAFETY: our process handle.
            if unsafe { WaitForSingleObject(process, 100) } == WAIT_OBJECT_0 {
                break;
            }
            if job.started.elapsed() > timeout && !job.out.lock().unwrap().timed_out {
                job.out.lock().unwrap().timed_out = true;
                job.stop();
            }
        }
        let mut code = 0u32;
        // SAFETY: our process handle, closed after.
        let exit = unsafe {
            let ok = GetExitCodeProcess(process, &mut code).is_ok();
            let _ = CloseHandle(process);
            ok.then_some(code as i32)
        };
        let until = Instant::now() + Duration::from_secs(2);
        for r in readers {
            while !r.is_finished() && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        let mut out = job.out.lock().unwrap();
        let timed_out = out.timed_out;
        out.ended = Some((exit, timed_out, job.started.elapsed().as_secs_f64()));
        drop(out);
        job.changed.notify_all();
    });
    let mut all = jobs().lock().unwrap();
    all.insert(job.id, Arc::clone(&job));
    let ended: Vec<u64> = all.iter().filter(|(_, j)| j.out.lock().unwrap().ended.is_some()).map(|(id, _)| *id).collect();
    for id in ended.iter().take(ended.len().saturating_sub(KEEP_JOBS)) {
        all.remove(id);
    }
    Ok(job)
}

// --- files ---------------------------------------------------------------------------------------------

fn seconds(t: std::io::Result<std::time::SystemTime>) -> u64 {
    t.ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs()).unwrap_or(0)
}

/// What File Explorer hides: the hidden and system marks (desktop.ini, Documents' «My Music» links — the panel
/// showed them, 26/11/2026), and a leading dot as on the other systems.
fn hidden_here(name: &str, attributes: u32) -> bool {
    const HIDDEN_OR_SYSTEM: u32 = 0x2 | 0x4; // FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM
    name.starts_with('.') || attributes & HIDDEN_OR_SYSTEM != 0
}

fn list(who: &Who, path: &str) -> Result<WorkReply> {
    let dir = resolve(who, path);
    let shown = dir.display().to_string();
    let (mut entries, more) = as_who(who, move || -> Result<(Vec<FileEntry>, bool)> {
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
            let hidden = hidden_here(&name, meta.as_ref().map_or(0, |m| m.file_attributes()));
            entries.push(FileEntry { name, kind: kind.into(), size, modified, hidden });
        }
        Ok((entries, more))
    })??;
    entries.sort_by(|a, b| (a.kind != "dir", a.name.to_lowercase()).cmp(&(b.kind != "dir", b.name.to_lowercase())));
    Ok(WorkReply { ok: true, user: Some(who.name.clone()), path: Some(shown), entries: Some(entries), more: Some(more), ..WorkReply::default() })
}

fn open_to_read(who: &Who, path: &str) -> Result<(std::fs::File, WorkReply)> {
    let file = resolve(who, path);
    let shown = file.display().to_string();
    let (f, len) = as_who(who, move || -> Result<(std::fs::File, u64)> {
        let f = std::fs::File::open(&file).with_context(|| format!("{}", file.display()))?;
        let meta = f.metadata()?;
        if meta.is_dir() {
            bail!("{} is a folder", file.display());
        }
        Ok((f, meta.len()))
    })??;
    Ok((f, WorkReply { ok: true, user: Some(who.name.clone()), path: Some(shown), size: Some(len), ..WorkReply::default() }))
}

/// The user's own folders (M12): their Known Folders (Downloads, and a Desktop OneDrive keeps), with their token.
fn places(who: &Who) -> Result<WorkReply> {
    use windows::Win32::UI::Shell::{FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, KF_FLAG_DEFAULT, SHGetKnownFolderPath};
    let mut out = serde_json::Map::new();
    out.insert("home".into(), who.home.display().to_string().into());
    for (key, id) in [("desktop", &FOLDERID_Desktop), ("downloads", &FOLDERID_Downloads), ("documents", &FOLDERID_Documents)] {
        // SAFETY: a known folder's id and the user's token; the path the shell gives is freed after it is read.
        let path = unsafe {
            match SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, Some(who.token)) {
                Ok(p) => {
                    let s = p.to_string().ok();
                    windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as *const c_void));
                    s
                }
                Err(_) => None,
            }
        };
        if let Some(path) = path.filter(|p| Path::new(p).is_dir()) {
            out.insert(key.into(), path.into());
        }
    }
    Ok(WorkReply { ok: true, user: Some(who.name.clone()), data: Some(out.into()), ..WorkReply::default() })
}

/// A small picture of the screens (M13): taken in the console session by this program, started there for it
/// (`--thumbnail`): the screens are on the helper's side, not the service's.
fn thumbnail(max_w: u32, max_h: u32) -> Result<WorkReply> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let session = super::sys::console_session();
    if session == u32::MAX {
        bail!("no screen is on (no console session)");
    }
    let dir = super::state_dir();
    let out = dir.join(format!("thumbnail-{}.json", NEXT.fetch_add(1, Ordering::Relaxed)));
    let exe = std::env::current_exe()?;
    let line = format!("\"{}\" --thumbnail {max_w} {max_h} \"{}\"", exe.display(), out.display());
    let child = super::sys::spawn_in_session(session, &line, &dir)?;
    if !child.wait(8000) {
        child.kill();
        let _ = std::fs::remove_file(&out);
        bail!("the screens did not answer in time");
    }
    let got = std::fs::read(&out);
    let _ = std::fs::remove_file(&out);
    let reply: WorkReply = serde_json::from_slice(&got.context("no picture came (the screen locked?)")?)?;
    Ok(reply)
}

/// Move `from` to `to` only if nothing is at `to` (false: something is), in one step.
fn move_if_free(from: &Path, to: &Path) -> Result<bool> {
    use std::os::windows::ffi::OsStrExt as _;
    use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, ERROR_FILE_EXISTS};
    use windows::Win32::Storage::FileSystem::{MOVE_FILE_FLAGS, MoveFileExW};
    let w = |p: &Path| -> Vec<u16> { p.as_os_str().encode_wide().chain(std::iter::once(0)).collect() };
    let (f, t) = (w(from), w(to));
    // SAFETY: two NUL-terminated paths, alive during the call. No MOVEFILE_REPLACE_EXISTING: it fails when taken.
    match unsafe { MoveFileExW(PCWSTR(f.as_ptr()), PCWSTR(t.as_ptr()), MOVE_FILE_FLAGS(0)) } {
        Ok(()) => Ok(true),
        Err(e) if e.code() == ERROR_ALREADY_EXISTS.to_hresult() || e.code() == ERROR_FILE_EXISTS.to_hresult() => Ok(false),
        Err(e) => Err(anyhow!("{}: {e}", to.display())),
    }
}

fn write(who: &Who, path: &str, size: u64, unique: bool, from: &mut impl Read) -> Result<WorkReply> {
    let target = resolve(who, path);
    let name = target.file_name().context("no file name")?.to_string_lossy().into_owned();
    // A name of its own: two files of one name may come at once (the owner's, side by side).
    static PART: AtomicU64 = AtomicU64::new(0);
    let part = target.with_file_name(format!(".{name}.{}.portlight-part", PART.fetch_add(1, Ordering::Relaxed)));
    let (t, p) = (target.clone(), part.clone());
    let mut file = as_who(who, move || -> Result<std::fs::File> {
        if let Some(dir) = t.parent() {
            std::fs::create_dir_all(dir).with_context(|| format!("make {}", dir.display()))?;
        }
        if t.is_dir() {
            bail!("{} is a folder", t.display());
        }
        std::fs::File::create(&p).with_context(|| format!("{}", t.display()))
    })??;
    let done = match pl_proto::copy_big(&mut from.take(size), &mut file) {
        Ok(n) if n == size => file.sync_all().map_err(anyhow::Error::from),
        Ok(n) => Err(anyhow!("the connection ended after {n} of {size} bytes")),
        Err(e) => Err(e.into()),
    };
    drop(file);
    let (t, p, ok) = (target.clone(), part, done.is_ok());
    let placed = as_who(who, move || -> Result<PathBuf> {
        if !ok {
            let _ = std::fs::remove_file(&p);
            return Ok(t);
        }
        if !unique {
            let _ = std::fs::remove_file(&t);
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
                    return Err(e);
                }
            }
        }
        let _ = std::fs::remove_file(&p);
        bail!("{}: no free name for it", t.display())
    })??;
    done?;
    Ok(WorkReply { ok: true, user: Some(who.name.clone()), path: Some(placed.display().to_string()), size: Some(size), ..WorkReply::default() })
}

// --- the port ------------------------------------------------------------------------------------------

fn answer(w: &mut impl Write, reply: &WorkReply) -> Result<()> {
    let mut line = serde_json::to_vec(reply)?;
    line.push(b'\n');
    w.write_all(&line)?;
    Ok(())
}

fn handle(request: WorkRequest, reader: &mut BufReader<std::net::TcpStream>, writer: &mut std::net::TcpStream) -> Result<()> {
    match request {
        WorkRequest::Run { command, cwd, admin, timeout_s } => {
            let first = command.lines().next().unwrap_or("").chars().take(120).collect::<String>();
            eprintln!("[work] run{}: {first}", if admin { " as SYSTEM" } else { "" });
            let job = run(&command, cwd.as_deref(), admin, Duration::from_secs(timeout_s.max(1)))?;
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
            job.wait(Duration::from_secs(5));
            answer(writer, &job.reply())
        }
        WorkRequest::List { path, admin } => answer(writer, &list(&who(admin)?, &path)?),
        WorkRequest::Read { path, admin } => {
            let (file, reply) = open_to_read(&who(admin)?, &path)?;
            answer(writer, &reply)?;
            let size = reply.size.unwrap_or(0);
            let sent = pl_proto::copy_big(&mut file.take(size), writer)?;
            if sent != size {
                bail!("{path}: the file shrank while it was read ({sent} of {size} bytes)");
            }
            Ok(())
        }
        WorkRequest::Write { path, size, admin, unique, .. } => {
            let who = who(admin)?;
            answer(writer, &write(&who, &path, size, unique, reader)?)
        }
        WorkRequest::Places => answer(writer, &places(&who(false)?)?),
        WorkRequest::Thumbnail { max_w, max_h } => answer(writer, &thumbnail(max_w, max_h)?),
        // The app records (M14): the helper in the screen's session reads this file's time (it holds the pictures).
        WorkRequest::Recording { on } => {
            let flag = super::state_dir().join("recording");
            if on {
                // Its time set outright: writing an empty file over an empty one leaves NTFS's time as it was (the
                // test 27/11/2026: the helper stopped helping 30 s in).
                std::fs::File::create(&flag)?.set_modified(std::time::SystemTime::now())?;
            } else {
                let _ = std::fs::remove_file(&flag);
            }
            answer(writer, &WorkReply { ok: true, ..WorkReply::default() })
        }
        WorkRequest::Update => {
            crate::update::now()?;
            eprintln!("[work] update now, asked from the app");
            answer(writer, &WorkReply { ok: true, ..WorkReply::default() })
        }
        r if crate::bridge::is_bridge(&r) => answer(writer, &crate::bridge::request(r)?),
        r => anyhow::bail!("not a work request this agent knows: {r:?}"),
    }
}

/// Listen on 127.0.0.1 (a port of its own); only this process may connect (its tailnet forwarder).
pub fn start() -> Result<u16> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    let me = std::process::id();
    std::thread::Builder::new().name("work".into()).spawn(move || {
        for conn in listener.incoming().flatten() {
            let Ok(peer) = conn.peer_addr() else { continue };
            if super::session::owner_pid(peer, port) != Some(me) {
                eprintln!("[work] refused {peer}: not this agent's tailnet forwarder");
                continue;
            }
            std::thread::spawn(move || {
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
                // Claude at work: no new version goes in meanwhile (`update`); the app's looks at its list do not.
                let _busy = request.as_ref().is_ok_and(WorkRequest::is_use).then(crate::busy::Busy::start);
                if let Err(e) = request.and_then(|r| handle(r, &mut reader, &mut writer)) {
                    let _ = answer(&mut writer, &WorkReply::fail(format!("{e:#}")));
                }
            });
        }
    })?;
    eprintln!("[work] commands and files on 127.0.0.1:{port}");
    Ok(port)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// desktop.ini and its like stay out of the Files panel, as out of File Explorer (26/11/2026).
    #[test]
    fn what_explorer_hides_is_hidden() {
        let dir = std::env::temp_dir().join(format!("portlight-hidden-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (plain, marked) = (dir.join("report.txt"), dir.join("desktop.ini"));
        std::fs::write(&plain, b"seen").unwrap();
        std::fs::write(&marked, b"hidden").unwrap();
        let ok = std::process::Command::new("attrib").args(["+h", "+s"]).arg(&marked).status().unwrap();
        assert!(ok.success());
        let attrs = |p: &Path| p.symlink_metadata().unwrap().file_attributes();
        assert!(!hidden_here("report.txt", attrs(&plain)));
        assert!(hidden_here("desktop.ini", attrs(&marked)));
        assert!(hidden_here(".git", 0));
        let _ = std::process::Command::new("attrib").args(["-h", "-s"]).arg(&marked).status();
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
