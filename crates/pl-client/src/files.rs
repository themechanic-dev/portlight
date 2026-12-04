//! The owner's files (M12, his «A · Με βοηθό», 26/11/2026): what the app sends to a computer with the agent
//! (dropped on its screen, picked, shared from another app on Android) and what it takes from it (the Files
//! panel). Each transfer runs on a thread of its own and goes file by file over the agent's work port; the
//! app reads how they all go (`pl_files_transfers`), and may cancel one.
//!
//! Nothing is ever written over a file already there, on either side: a file sent takes the first free
//! «name (1).ext» on the computer (the agent's `Write` with `unique`), and so does one taken into this device's
//! folder. A file cut half-way leaves nothing behind.

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::io::Write as _;
use std::os::raw::c_char;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use anyhow::{Context as _, Result, bail};
use pl_proto::{FileEntry, WorkReply, WorkRequest, numbered};
use serde_json::{Value, json};

use crate::work::{self, Link, Progress};
use crate::{arg, out, tailnet_handle};

/// More files than this in one transfer is a mistake (a whole disk, not a folder).
const MAX_FILES: usize = 10_000;
/// The files that went wrong, kept to show (the rest are counted).
const KEEP_FAILED: usize = 50;

// --- one transfer ---------------------------------------------------------------------------------------

/// What a transfer is doing now.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Phase {
    /// Finding what to move: the folders are walked.
    Preparing,
    Moving,
    Done,
    Cancelled,
    Failed,
}

impl Phase {
    fn name(self) -> &'static str {
        match self {
            Phase::Preparing => "preparing",
            Phase::Moving => "moving",
            Phase::Done => "done",
            Phase::Cancelled => "cancelled",
            Phase::Failed => "failed",
        }
    }
}

#[derive(Debug)]
struct Status {
    phase: Phase,
    /// The file on its way.
    current: String,
    /// Where each thing sent or taken went (its top: the folder, not every file in it).
    placed: Vec<String>,
    /// (name, why), the first `KEEP_FAILED`.
    failed: Vec<(String, String)>,
    failed_count: u64,
    /// Why the whole transfer could not go (nothing to send, the computer not reached).
    error: Option<String>,
}

pub struct Transfer {
    pub id: u64,
    pub sending: bool,
    pub progress: Progress,
    total: AtomicU64,
    files: AtomicU64,
    /// The things sent or taken, each a file or a whole folder (what the owner chose).
    items: AtomicU64,
    done: AtomicU64,
    status: Mutex<Status>,
}

impl Transfer {
    fn new(id: u64, sending: bool) -> Self {
        Self {
            id,
            sending,
            progress: Progress::default(),
            total: AtomicU64::new(0),
            files: AtomicU64::new(0),
            items: AtomicU64::new(0),
            done: AtomicU64::new(0),
            status: Mutex::new(Status {
                phase: Phase::Preparing,
                current: String::new(),
                placed: Vec::new(),
                failed: Vec::new(),
                failed_count: 0,
                error: None,
            }),
        }
    }

    pub fn phase(&self) -> Phase {
        self.status.lock().unwrap().phase
    }

    fn set(&self, f: impl FnOnce(&mut Status)) {
        f(&mut self.status.lock().unwrap());
    }

    fn failed(&self, name: &str, e: &anyhow::Error) {
        self.set(|s| {
            s.failed_count += 1;
            if s.failed.len() < KEEP_FAILED {
                s.failed.push((name.to_owned(), format!("{e:#}")));
            }
        });
    }

    fn placed(&self, at: &str) {
        self.set(|s| {
            if !s.placed.iter().any(|p| p == at) {
                s.placed.push(at.to_owned());
            }
        });
    }

    /// The end: done, unless it was cancelled, or nothing at all went.
    fn finish(&self, error: Option<String>) {
        let cancelled = self.progress.cancel.load(Ordering::Relaxed);
        self.set(|s| {
            s.current.clear();
            s.phase = if cancelled {
                Phase::Cancelled
            } else if error.is_some() || (s.placed.is_empty() && s.failed_count > 0) {
                Phase::Failed
            } else {
                Phase::Done
            };
            s.error = error;
        });
    }

    pub fn json(&self) -> Value {
        let s = self.status.lock().unwrap();
        json!({
            "id": self.id,
            "sending": self.sending,
            "phase": s.phase.name(),
            "bytes": self.progress.bytes.load(Ordering::Relaxed),
            "total": self.total.load(Ordering::Relaxed),
            "files": self.files.load(Ordering::Relaxed),
            "items": self.items.load(Ordering::Relaxed),
            "done": self.done.load(Ordering::Relaxed),
            "current": s.current,
            "placed": s.placed,
            "failed": s.failed.iter().map(|(n, e)| json!({"name": n, "error": e})).collect::<Vec<_>>(),
            "failed_count": s.failed_count,
            "error": s.error,
        })
    }
}

// --- names and paths ------------------------------------------------------------------------------------

/// A remote folder and a name in it, with the computer's own separator (Windows' «\», as its paths show).
pub fn remote_join(dir: &str, name: &str) -> String {
    let sep = if dir.contains('\\') && !dir.contains('/') { '\\' } else { '/' };
    if dir.ends_with(sep) { format!("{dir}{name}") } else { format!("{dir}{sep}{name}") }
}

/// A name from elsewhere (the other computer, another app) as a name this device can keep: never a path, never
/// «..», and on Windows none of the characters it does not take in a name.
pub fn local_name(name: &str) -> String {
    let bad = |c: char| c == '/' || c == '\\' || c == '\0' || (cfg!(windows) && matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*'));
    let mut s: String = name.chars().map(|c| if bad(c) || c.is_control() { '_' } else { c }).collect();
    if cfg!(windows) {
        // Windows drops a name's last dots and spaces.
        while s.ends_with('.') || s.ends_with(' ') {
            s.pop();
        }
    }
    if s.is_empty() || s == "." || s == ".." { "file".to_owned() } else { s }
}

/// Where a file cut half-way would be: beside it, hidden, a name of its own.
fn part_of(dir: &Path, name: &str, id: u64) -> PathBuf {
    static N: AtomicU64 = AtomicU64::new(0);
    dir.join(format!(".{name}.{id}-{}.portlight-part", N.fetch_add(1, Ordering::Relaxed)))
}

/// `part` in place at the first free «name (1).ext» in `dir`: the name is taken first (made empty, only if
/// none is there), so two files of one name never take the same.
fn place_free(part: &Path, dir: &Path, name: &str) -> Result<PathBuf> {
    for n in 0..10_000 {
        let at = dir.join(numbered(name, n));
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&at) {
            Ok(f) => {
                drop(f);
                if let Err(e) = std::fs::rename(part, &at) {
                    let _ = std::fs::remove_file(&at);
                    return Err(e).with_context(|| format!("{}", at.display()));
                }
                return Ok(at);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e).with_context(|| format!("{}", at.display())),
        }
    }
    bail!("{}: no free name for it", dir.join(name).display())
}

/// A new folder at the first free «name (1)» in `dir`.
fn folder_free(dir: &Path, name: &str) -> Result<PathBuf> {
    std::fs::create_dir_all(dir).with_context(|| format!("make {}", dir.display()))?;
    for n in 0..10_000 {
        let at = dir.join(numbered(name, n));
        match std::fs::create_dir(&at) {
            Ok(()) => return Ok(at),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e).with_context(|| format!("{}", at.display())),
        }
    }
    bail!("{}: no free name for it", dir.join(name).display())
}

// --- sending --------------------------------------------------------------------------------------------

/// Something to send, as the app gives it.
pub enum Source {
    /// A file or a folder of this device.
    Path(PathBuf),
    /// Android: a file another app gave (its picker, its Share), open already; its name and size as that app
    /// said. Taken by the core, which closes it.
    #[cfg(unix)]
    Fd { fd: std::os::fd::OwnedFd, name: String, size: u64 },
}

/// One file to send.
struct Outgoing {
    from: OutFrom,
    size: u64,
    mode: Option<u32>,
    remote: String,
    /// Its name, as the transfer shows it.
    shown: String,
    /// Where its top (itself, or the folder it is in) went.
    top: String,
}

enum OutFrom {
    Path(PathBuf),
    /// A file another app gave (Android), open.
    #[cfg_attr(not(unix), allow(dead_code))]
    Open(std::fs::File),
}

#[cfg(unix)]
fn mode_of(meta: &std::fs::Metadata) -> Option<u32> {
    Some(std::os::unix::fs::PermissionsExt::mode(&meta.permissions()) & 0o7777)
}

#[cfg(not(unix))]
fn mode_of(_: &std::fs::Metadata) -> Option<u32> {
    None
}

/// Every file to send, with where it goes below `to` (the remote folder): a folder goes whole, below the first
/// free name for it there (the folder's list says which are taken). A thing that cannot be read is told, and
/// the rest go.
fn plan_send(link: &dyn Link, address: &str, sources: Vec<Source>, to: &str, t: &Transfer) -> Result<Vec<Outgoing>> {
    let mut taken: HashSet<String> = match work::ask(link, address, &WorkRequest::List { path: to.to_owned(), admin: false }) {
        Ok(r) => r.entries.unwrap_or_default().into_iter().map(|e| e.name).collect(),
        Err(_) => HashSet::new(), // not there yet: the agent makes it with the first file
    };
    let mut out = Vec::new();
    for source in sources {
        match source {
            #[cfg(unix)]
            Source::Fd { fd, name, size } => {
                let name = local_name(&name);
                let remote = remote_join(to, &name);
                let f = std::fs::File::from(fd);
                // A real file says its own size: that, not what the other app said.
                let size = f.metadata().ok().filter(|m| m.is_file()).map(|m| m.len()).unwrap_or(size);
                out.push(Outgoing { from: OutFrom::Open(f), size, mode: None, top: remote.clone(), remote, shown: name });
            }
            Source::Path(path) => {
                let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.display().to_string());
                let meta = match std::fs::metadata(&path) {
                    Ok(m) => m,
                    Err(e) => {
                        t.failed(&name, &anyhow::Error::from(e).context(path.display().to_string()));
                        continue;
                    }
                };
                if !meta.is_dir() {
                    let remote = remote_join(to, &name);
                    out.push(Outgoing { from: OutFrom::Path(path), size: meta.len(), mode: mode_of(&meta), top: remote.clone(), remote, shown: name });
                    continue;
                }
                let free = (0..).map(|n| numbered(&name, n)).find(|n| !taken.contains(n)).unwrap_or(name);
                taken.insert(free.clone());
                let top = remote_join(to, &free);
                let mut folders = VecDeque::from([(path, top.clone(), free)]);
                while let Some((dir, remote, shown)) = folders.pop_front() {
                    let mut entries: Vec<_> = match std::fs::read_dir(&dir) {
                        Ok(d) => d.flatten().collect(),
                        Err(e) => {
                            t.failed(&shown, &anyhow::Error::from(e).context(dir.display().to_string()));
                            continue;
                        }
                    };
                    entries.sort_by_key(|e| e.file_name());
                    for e in entries {
                        let child = e.file_name().to_string_lossy().into_owned();
                        let (r, s) = (remote_join(&remote, &child), format!("{shown}/{child}"));
                        let Ok(ft) = e.file_type() else { continue };
                        if ft.is_dir() {
                            folders.push_back((e.path(), r, s));
                        } else if ft.is_file() {
                            let Ok(m) = e.metadata() else { continue };
                            out.push(Outgoing { from: OutFrom::Path(e.path()), size: m.len(), mode: mode_of(&m), remote: r, shown: s, top: top.clone() });
                            if out.len() > MAX_FILES {
                                bail!("more than {MAX_FILES} files: pack them first (a zip), then send one file");
                            }
                        }
                    }
                }
            }
        }
    }
    Ok(out)
}

fn send_one(link: &dyn Link, address: &str, file: Outgoing, progress: &Progress) -> Result<WorkReply> {
    match file.from {
        OutFrom::Path(path) => {
            let mut f = std::fs::File::open(&path).with_context(|| format!("{}", path.display()))?;
            // Its size now (it may have changed since the folder was walked).
            let size = f.metadata().map(|m| m.len()).unwrap_or(file.size);
            work::send_from(link, address, &mut f, size, file.mode, &file.remote, true, progress)
        }
        OutFrom::Open(mut f) => work::send_from(link, address, &mut f, file.size, None, &file.remote, true, progress),
    }
}

/// Send `sources` into the remote folder `to`, file by file.
pub fn send(link: &dyn Link, address: &str, sources: Vec<Source>, to: &str, t: &Transfer) {
    let files = match plan_send(link, address, sources, to, t) {
        Ok(f) => f,
        Err(e) => return t.finish(Some(format!("{e:#}"))),
    };
    if files.is_empty() {
        let nothing = t.status.lock().unwrap().failed_count == 0;
        return t.finish(nothing.then(|| "nothing to send (an empty folder?)".into()));
    }
    t.total.store(files.iter().map(|f| f.size).sum(), Ordering::Relaxed);
    t.files.store(files.len() as u64, Ordering::Relaxed);
    t.items.store(files.iter().map(|f| f.top.as_str()).collect::<HashSet<_>>().len() as u64, Ordering::Relaxed);
    t.set(|s| s.phase = Phase::Moving);
    for file in files {
        if t.progress.cancel.load(Ordering::Relaxed) {
            break;
        }
        let (shown, top, single) = (file.shown.clone(), file.top.clone(), file.top == file.remote);
        t.set(|s| s.current = shown.clone());
        let before = t.progress.bytes.load(Ordering::Relaxed);
        match send_one(link, address, file, &t.progress) {
            // A file alone may have taken another name there: that is where it went.
            Ok(reply) => t.placed(if single { reply.path.as_deref().unwrap_or(&top) } else { &top }),
            Err(e) if work::cancelled(&e) => break,
            Err(e) => {
                // What it sent of it does not count.
                t.progress.bytes.store(before, Ordering::Relaxed);
                t.failed(&shown, &e);
            }
        }
        t.done.fetch_add(1, Ordering::Relaxed);
    }
    t.finish(None);
}

// --- taking ---------------------------------------------------------------------------------------------

/// Something to take from the computer, as the Files panel gives it.
pub struct Wanted {
    pub path: String,
    pub dir: bool,
    pub size: u64,
}

/// One file to take: from where, and into which folder here, under which name.
struct Incoming {
    remote: String,
    size: u64,
    /// The folders below the top one, then the file's own name.
    below: Vec<String>,
    shown: String,
    /// Which of the things asked for it belongs to.
    item: usize,
}

/// The last part of a remote path, either separator.
fn remote_name(path: &str) -> String {
    path.trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next().unwrap_or(path).to_owned()
}

/// Every file of the things wanted: a folder is walked (one look at each of its folders).
fn plan_take(link: &dyn Link, address: &str, wanted: &[Wanted], t: &Transfer) -> Result<Vec<Incoming>> {
    let mut out = Vec::new();
    for (item, w) in wanted.iter().enumerate() {
        let top = remote_name(&w.path);
        if !w.dir {
            out.push(Incoming { remote: w.path.clone(), size: w.size, below: vec![local_name(&top)], shown: top, item });
            continue;
        }
        let mut folders = VecDeque::from([(w.path.clone(), Vec::<String>::new(), top.clone())]);
        while let Some((dir, below, shown)) = folders.pop_front() {
            if t.progress.cancel.load(Ordering::Relaxed) {
                bail!("{}", "cancelled");
            }
            let listed = match work::ask(link, address, &WorkRequest::List { path: dir.clone(), admin: false }) {
                Ok(l) => l,
                Err(e) => {
                    t.failed(&shown, &e);
                    continue;
                }
            };
            if listed.more == Some(true) {
                t.failed(&shown, &anyhow::anyhow!("it has more files than one look shows: some stay there"));
            }
            for e in listed.entries.unwrap_or_default() {
                let FileEntry { name, kind, size, .. } = e;
                let mut b = below.clone();
                b.push(local_name(&name));
                let (r, s) = (remote_join(&dir, &name), format!("{shown}/{name}"));
                match kind.as_str() {
                    "dir" => folders.push_back((r, b, s)),
                    "file" => {
                        out.push(Incoming { remote: r, size, below: b, shown: s, item });
                        if out.len() > MAX_FILES {
                            bail!("more than {MAX_FILES} files: pack them there first (a zip), then take one file");
                        }
                    }
                    _ => {} // links and the rest stay
                }
            }
        }
    }
    Ok(out)
}

/// One remote file into `dir` under `name`: written beside it first; `unique` puts it at the first free name.
fn take_one(link: &dyn Link, address: &str, remote: &str, dir: &Path, name: &str, unique: bool, t: &Transfer) -> Result<PathBuf> {
    std::fs::create_dir_all(dir).with_context(|| format!("make {}", dir.display()))?;
    let part = part_of(dir, name, t.id);
    let mut f = std::fs::File::create(&part).with_context(|| format!("{}", part.display()))?;
    let got = work::receive_into(link, address, remote, &mut f, &t.progress).and_then(|reply| {
        f.flush()?;
        #[cfg(unix)]
        if let Some(mode) = reply.mode {
            // Its permissions come with it (a script stays runnable), never more than the owner's own.
            let _ = f.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(mode & 0o755));
        }
        #[cfg(not(unix))]
        let _ = reply;
        Ok(())
    });
    drop(f);
    let placed = got.and_then(|()| {
        if unique {
            place_free(&part, dir, name)
        } else {
            let at = dir.join(name);
            std::fs::rename(&part, &at).with_context(|| format!("{}", at.display()))?;
            Ok(at)
        }
    });
    if placed.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    placed
}

/// Take `wanted` from the computer into this device's folder `to`, file by file. A folder comes whole, as a new
/// folder at the first free name for it here.
pub fn take(link: &dyn Link, address: &str, wanted: Vec<Wanted>, to: &Path, t: &Transfer) {
    let files = match plan_take(link, address, &wanted, t) {
        Ok(f) => f,
        Err(e) if work::cancelled(&e) => return t.finish(None),
        Err(e) => return t.finish(Some(format!("{e:#}"))),
    };
    if files.is_empty() {
        let nothing = t.status.lock().unwrap().failed_count == 0;
        return t.finish(nothing.then(|| "nothing to take (an empty folder?)".into()));
    }
    t.total.store(files.iter().map(|f| f.size).sum(), Ordering::Relaxed);
    t.files.store(files.len() as u64, Ordering::Relaxed);
    t.items.store(files.iter().map(|f| f.item).collect::<HashSet<_>>().len() as u64, Ordering::Relaxed);
    t.set(|s| s.phase = Phase::Moving);
    // Each folder wanted: its new folder here, made with its first file.
    let mut tops: BTreeMap<usize, Result<PathBuf, String>> = BTreeMap::new();
    for file in files {
        if t.progress.cancel.load(Ordering::Relaxed) {
            break;
        }
        t.set(|s| s.current = file.shown.clone());
        let before = t.progress.bytes.load(Ordering::Relaxed);
        let result = if wanted[file.item].dir {
            let top = tops
                .entry(file.item)
                .or_insert_with(|| folder_free(to, &local_name(&remote_name(&wanted[file.item].path))).map_err(|e| format!("{e:#}")))
                .clone();
            match top {
                Err(e) => Err(anyhow::anyhow!(e)),
                Ok(top) => {
                    let (name, folders) = file.below.split_last().expect("a file has a name");
                    let dir = folders.iter().fold(top.clone(), |d, f| d.join(f));
                    take_one(link, address, &file.remote, &dir, name, false, t).map(|_| top)
                }
            }
        } else {
            take_one(link, address, &file.remote, to, &file.below[0], true, t)
        };
        match result {
            Ok(at) => t.placed(&at.display().to_string()),
            Err(e) if work::cancelled(&e) => break,
            Err(e) => {
                t.progress.bytes.store(before, Ordering::Relaxed);
                t.failed(&file.shown, &e);
            }
        }
        t.done.fetch_add(1, Ordering::Relaxed);
    }
    t.finish(None);
}

// --- the C ABI, for the app -----------------------------------------------------------------------------

fn transfers() -> &'static Mutex<BTreeMap<u64, Arc<Transfer>>> {
    static T: OnceLock<Mutex<BTreeMap<u64, Arc<Transfer>>>> = OnceLock::new();
    T.get_or_init(Default::default)
}

fn answers() -> &'static Mutex<BTreeMap<u64, Option<Value>>> {
    static A: OnceLock<Mutex<BTreeMap<u64, Option<Value>>>> = OnceLock::new();
    A.get_or_init(Default::default)
}

static NEXT: AtomicU64 = AtomicU64::new(1);

/// The panel's and the list's questions to the agent at `address`: a folder's entries (`{"op": "list", "path"}`),
/// the user's own folders (`{"op": "places"}`), or a small picture of its screens (`{"op": "thumbnail", "max_w",
/// "max_h"}`, M13), in the background. Gives {"id"} (`pl_files_answer` gives the answer), or
/// {"error"} for anything else.
///
/// # Safety
/// `address` and `request` are NUL-terminated strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pl_files_ask(address: *const c_char, request: *const c_char) -> *mut c_char {
    // SAFETY: the caller's promise above.
    let (Some(address), Some(request)) = (unsafe { arg(address) }, unsafe { arg(request) }) else {
        return out(json!({"error": "no address or request"}));
    };
    let request = match serde_json::from_str::<WorkRequest>(&request) {
        // Never as root: the owner's files are the user's.
        Ok(WorkRequest::List { path, .. }) => WorkRequest::List { path, admin: false },
        Ok(WorkRequest::Places) => WorkRequest::Places,
        Ok(WorkRequest::Thumbnail { max_w, max_h }) => WorkRequest::Thumbnail { max_w, max_h },
        Ok(other) => return out(json!({"error": format!("not a question for the panel or the list: {other:?}")})),
        Err(e) => return out(json!({"error": format!("not a request: {e}")})),
    };
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    answers().lock().unwrap().insert(id, None);
    let spawned = std::thread::Builder::new().name("pl-files-ask".into()).spawn(move || {
        let answer = match tailnet_handle() {
            None => json!({"ok": false, "error": "this app is not in the tailnet yet"}),
            Some(tn) => match work::ask(&*tn, &address, &request) {
                Ok(reply) => serde_json::to_value(reply).unwrap_or(Value::Null),
                Err(e) => json!({"ok": false, "error": format!("{e:#}")}),
            },
        };
        answers().lock().unwrap().insert(id, Some(answer));
    });
    if let Err(e) = spawned {
        answers().lock().unwrap().remove(&id);
        return out(json!({"error": format!("{e}")}));
    }
    out(json!({"id": id}))
}

/// Question `id`'s answer (a `pl_proto::WorkReply`), taken once; null while it is on its way.
#[unsafe(no_mangle)]
pub extern "C" fn pl_files_answer(id: u64) -> *mut c_char {
    let mut all = answers().lock().unwrap();
    match all.get(&id) {
        Some(Some(_)) => all.remove(&id).flatten().map(out).unwrap_or(std::ptr::null_mut()),
        _ => std::ptr::null_mut(),
    }
}

/// A transfer on a thread of its own: {"id"}.
fn start(sending: bool, run: impl FnOnce(&dyn Link, &Transfer) + Send + 'static) -> *mut c_char {
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let t = Arc::new(Transfer::new(id, sending));
    transfers().lock().unwrap().insert(id, t.clone());
    let spawned = std::thread::Builder::new().name("pl-files".into()).spawn(move || match tailnet_handle() {
        None => t.finish(Some("this app is not in the tailnet yet".into())),
        Some(tn) => run(&*tn, &t),
    });
    if let Err(e) = spawned {
        transfers().lock().unwrap().remove(&id);
        return out(json!({"error": format!("{e}")}));
    }
    out(json!({"id": id}))
}

/// Android: the files another app gave are open already, as numbers the core takes (and closes).
#[cfg(unix)]
fn fd_source(item: &Value) -> Option<Source> {
    use std::os::fd::FromRawFd as _;
    let fd = i32::try_from(item["fd"].as_i64()?).ok().filter(|fd| *fd >= 0)?;
    // SAFETY: the app hands the descriptor over: nothing else uses or closes it from now on.
    let fd = unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) };
    Some(Source::Fd { fd, name: item["name"].as_str().unwrap_or("file").to_owned(), size: item["size"].as_u64().unwrap_or(0) })
}

#[cfg(not(unix))]
fn fd_source(_: &Value) -> Option<Source> {
    None
}

/// Send to the agent at `address`: `{"to": "<remote folder>", "items": [{"path": "<file or folder here>"} |
/// {"fd": n, "name", "size"}]}`. Gives {"id"} (`pl_files_transfers` tells how it goes), or {"error"}.
///
/// # Safety
/// `address` and `plan` are NUL-terminated strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pl_files_send(address: *const c_char, plan: *const c_char) -> *mut c_char {
    // SAFETY: the caller's promise above.
    let (Some(address), Some(plan)) = (unsafe { arg(address) }, unsafe { arg(plan) }) else {
        return out(json!({"error": "no address or plan"}));
    };
    let Ok(plan) = serde_json::from_str::<Value>(&plan) else { return out(json!({"error": "not a plan"})) };
    // Taken at once: an open file given is the core's from here, whatever happens.
    let sources: Vec<Source> = plan["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|i| match i["path"].as_str() {
            Some(p) => Some(Source::Path(PathBuf::from(p))),
            None => fd_source(i),
        })
        .collect();
    let Some(to) = plan["to"].as_str().map(str::to_owned) else { return out(json!({"error": "no folder to send to"})) };
    if sources.is_empty() {
        return out(json!({"error": "nothing to send"}));
    }
    start(true, move |link, t| send(link, &address, sources, &to, t))
}

/// Take from the agent at `address`: `{"to": "<folder here>", "items": [{"path": "<remote>", "kind": "file" |
/// "dir", "size"}]}`. Gives {"id"}, or {"error"}.
///
/// # Safety
/// `address` and `plan` are NUL-terminated strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pl_files_receive(address: *const c_char, plan: *const c_char) -> *mut c_char {
    // SAFETY: the caller's promise above.
    let (Some(address), Some(plan)) = (unsafe { arg(address) }, unsafe { arg(plan) }) else {
        return out(json!({"error": "no address or plan"}));
    };
    let Ok(plan) = serde_json::from_str::<Value>(&plan) else { return out(json!({"error": "not a plan"})) };
    let wanted: Vec<Wanted> = plan["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|i| {
            Some(Wanted { path: i["path"].as_str()?.to_owned(), dir: i["kind"] == "dir", size: i["size"].as_u64().unwrap_or(0) })
        })
        .collect();
    let Some(to) = plan["to"].as_str().map(PathBuf::from) else { return out(json!({"error": "no folder to take them to"})) };
    if wanted.is_empty() {
        return out(json!({"error": "nothing to take"}));
    }
    start(false, move |link, t| take(link, &address, wanted, &to, t))
}

/// Every transfer, newest last: [{"id", "sending", "phase", "bytes", "total", "files", "items", "done", "current",
/// "placed", "failed", "failed_count", "error"}].
#[unsafe(no_mangle)]
pub extern "C" fn pl_files_transfers() -> *mut c_char {
    let all: Vec<Value> = transfers().lock().unwrap().values().map(|t| t.json()).collect();
    out(Value::Array(all))
}

/// The owner's Cancel: the file on its way stops, nothing of it stays, the rest do not go.
#[unsafe(no_mangle)]
pub extern "C" fn pl_files_cancel(id: u64) {
    if let Some(t) = transfers().lock().unwrap().get(&id) {
        t.progress.cancel.store(true, Ordering::Relaxed);
    }
}

/// A transfer that ended leaves the list.
#[unsafe(no_mangle)]
pub extern "C" fn pl_files_forget(id: u64) {
    let mut all = transfers().lock().unwrap();
    if all.get(&id).is_some_and(|t| !matches!(t.phase(), Phase::Preparing | Phase::Moving)) {
        all.remove(&id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead as _, BufReader, Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::time::Duration;

    /// A small agent for the tests: its work port on 127.0.0.1, files as the real one keeps them.
    struct Agent {
        port: u16,
    }

    impl Agent {
        fn start() -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            std::thread::spawn(move || {
                for conn in listener.incoming().flatten() {
                    std::thread::spawn(move || {
                        let mut reader = BufReader::new(conn.try_clone().unwrap());
                        let mut writer = conn;
                        let mut line = String::new();
                        if reader.read_line(&mut line).unwrap_or(0) == 0 {
                            return;
                        }
                        let reply = match serde_json::from_str::<WorkRequest>(&line).unwrap() {
                            WorkRequest::List { path, .. } => match std::fs::read_dir(&path) {
                                Err(e) => WorkReply::fail(e.to_string()),
                                Ok(d) => {
                                    let mut entries: Vec<FileEntry> = d
                                        .flatten()
                                        .map(|e| {
                                            let m = e.metadata().unwrap();
                                            let kind = if m.is_dir() { "dir" } else { "file" };
                                            FileEntry { name: e.file_name().to_string_lossy().into(), kind: kind.into(), size: m.len(), modified: 0, hidden: false }
                                        })
                                        .collect();
                                    entries.sort_by(|a, b| a.name.cmp(&b.name));
                                    WorkReply { ok: true, path: Some(path), entries: Some(entries), more: Some(false), ..WorkReply::default() }
                                }
                            },
                            WorkRequest::Read { path, .. } => {
                                let body = std::fs::read(&path).unwrap();
                                let reply = WorkReply { ok: true, path: Some(path), size: Some(body.len() as u64), ..WorkReply::default() };
                                let mut l = serde_json::to_vec(&reply).unwrap();
                                l.push(b'\n');
                                writer.write_all(&l).unwrap();
                                // A little at a time, as through a slow network: a Cancel comes half-way.
                                for chunk in body.chunks(64 * 1024) {
                                    if writer.write_all(chunk).is_err() {
                                        return;
                                    }
                                    std::thread::sleep(Duration::from_millis(2));
                                }
                                return;
                            }
                            WorkRequest::Write { path, size, unique, .. } => {
                                let mut body = vec![0; size as usize];
                                if reader.read_exact(&mut body).is_err() {
                                    return; // cut: nothing kept
                                }
                                let target = PathBuf::from(&path);
                                std::fs::create_dir_all(target.parent().unwrap()).unwrap();
                                let name = target.file_name().unwrap().to_string_lossy().into_owned();
                                let at = (0..)
                                    .map(|n| target.with_file_name(numbered(&name, n)))
                                    .find(|p| !unique || !p.exists())
                                    .unwrap();
                                std::fs::write(&at, &body).unwrap();
                                WorkReply { ok: true, path: Some(at.display().to_string()), size: Some(size), ..WorkReply::default() }
                            }
                            other => WorkReply::fail(format!("unknown variant: {other:?}")),
                        };
                        let mut l = serde_json::to_vec(&reply).unwrap();
                        l.push(b'\n');
                        let _ = writer.write_all(&l);
                    });
                }
            });
            Agent { port }
        }
    }

    impl Link for Agent {
        fn open(&self, _address: &str, read_timeout: Duration) -> Result<(work::Reader, work::Writer)> {
            let s = TcpStream::connect(("127.0.0.1", self.port))?;
            s.set_read_timeout(Some(read_timeout))?;
            let r = s.try_clone()?;
            Ok((BufReader::new(Box::new(r) as Box<dyn Read + Send>), Box::new(s)))
        }
    }

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("pl-files-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut n: Vec<String> = std::fs::read_dir(dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into()).collect();
        n.sort();
        n
    }

    #[test]
    fn a_folder_sent_twice_goes_beside_the_first_and_a_file_too() {
        let (agent, d) = (Agent::start(), temp("send"));
        let (here, there) = (d.join("here"), d.join("there"));
        std::fs::create_dir_all(here.join("proj/src")).unwrap();
        std::fs::create_dir_all(&there).unwrap();
        std::fs::write(here.join("proj/Cargo.toml"), "x").unwrap();
        std::fs::write(here.join("proj/src/main.rs"), "fn main() {}").unwrap();
        std::fs::write(here.join("photo.jpg"), vec![7u8; 300_000]).unwrap();
        let to = there.display().to_string();
        for round in 0..2 {
            let t = Transfer::new(round, true);
            let sources = vec![Source::Path(here.join("proj")), Source::Path(here.join("photo.jpg"))];
            send(&agent, "x", sources, &to, &t);
            let j = t.json();
            assert_eq!(j["phase"], "done", "{j}");
            assert_eq!((j["files"].as_u64(), j["done"].as_u64()), (Some(3), Some(3)));
            // A folder and a file: two things, not «proj (3 files)» (the Windows test, 26/11/2026).
            assert_eq!(j["items"].as_u64(), Some(2));
            assert_eq!(j["bytes"], j["total"]);
            assert_eq!(j["total"].as_u64(), Some(300_000 + 1 + 12));
        }
        assert_eq!(names(&there), ["photo (1).jpg", "photo.jpg", "proj", "proj (1)"]);
        assert_eq!(std::fs::read_to_string(there.join("proj (1)/src/main.rs")).unwrap(), "fn main() {}");
    }

    #[test]
    fn a_folder_taken_comes_whole_and_never_over_one_here() {
        let (agent, d) = (Agent::start(), temp("take"));
        let (there, here) = (d.join("there"), d.join("here"));
        std::fs::create_dir_all(there.join("logs/old")).unwrap();
        std::fs::create_dir_all(&here).unwrap();
        std::fs::write(there.join("logs/a.txt"), "a").unwrap();
        std::fs::write(there.join("logs/old/b.txt"), "bb").unwrap();
        std::fs::write(there.join("report.pdf"), "pdf").unwrap();
        std::fs::write(here.join("report.pdf"), "mine").unwrap();
        let t = Transfer::new(1, false);
        let wanted = vec![
            Wanted { path: there.join("logs").display().to_string(), dir: true, size: 0 },
            Wanted { path: there.join("report.pdf").display().to_string(), dir: false, size: 3 },
        ];
        take(&agent, "x", wanted, &here, &t);
        let j = t.json();
        assert_eq!(j["phase"], "done", "{j}");
        assert_eq!(j["bytes"].as_u64(), Some(6));
        assert_eq!((j["files"].as_u64(), j["items"].as_u64()), (Some(3), Some(2)));
        assert_eq!(names(&here), ["logs", "report (1).pdf", "report.pdf"]);
        assert_eq!(std::fs::read_to_string(here.join("report.pdf")).unwrap(), "mine");
        assert_eq!(std::fs::read_to_string(here.join("logs/old/b.txt")).unwrap(), "bb");
        // Again: a new folder beside it.
        let t = Transfer::new(2, false);
        take(&agent, "x", vec![Wanted { path: there.join("logs").display().to_string(), dir: true, size: 0 }], &here, &t);
        assert_eq!(names(&here), ["logs", "logs (1)", "report (1).pdf", "report.pdf"]);
        assert_eq!(t.json()["placed"][0], here.join("logs (1)").display().to_string());
    }

    #[test]
    fn a_cancel_leaves_nothing_half_way() {
        let (agent, d) = (Agent::start(), temp("cancel"));
        let (there, here) = (d.join("there"), d.join("here"));
        std::fs::create_dir_all(&there).unwrap();
        std::fs::create_dir_all(&here).unwrap();
        std::fs::write(there.join("big.bin"), vec![1u8; 4 << 20]).unwrap();
        let t = Arc::new(Transfer::new(3, false));
        let stop = t.clone();
        // Cancelled once the first bytes are here.
        let watcher = std::thread::spawn(move || {
            while stop.progress.bytes.load(Ordering::Relaxed) == 0 && stop.phase() != Phase::Done {
                std::thread::sleep(Duration::from_millis(1));
            }
            stop.progress.cancel.store(true, Ordering::Relaxed);
        });
        take(&agent, "x", vec![Wanted { path: there.join("big.bin").display().to_string(), dir: false, size: 4 << 20 }], &here, &t);
        watcher.join().unwrap();
        assert_eq!(t.phase(), Phase::Cancelled);
        assert!(t.progress.bytes.load(Ordering::Relaxed) < 4 << 20);
        assert!(names(&here).is_empty(), "{:?}", names(&here));
    }

    #[test]
    fn what_fails_is_told_and_the_rest_goes() {
        let (agent, d) = (Agent::start(), temp("fail"));
        let there = d.join("there");
        std::fs::create_dir_all(&there).unwrap();
        std::fs::write(d.join("ok.txt"), "ok").unwrap();
        let t = Transfer::new(4, true);
        let sources = vec![Source::Path(d.join("missing.txt")), Source::Path(d.join("ok.txt"))];
        send(&agent, "x", sources, &there.display().to_string(), &t);
        // A thing that is not there is told; the rest went.
        let j = t.json();
        assert_eq!(j["phase"], "done", "{j}");
        assert_eq!(j["failed_count"].as_u64(), Some(1));
        assert_eq!(j["failed"][0]["name"], "missing.txt");
        assert_eq!(names(&there), ["ok.txt"]);
        // Only things that are not there: it failed.
        let t = Transfer::new(5, true);
        send(&agent, "x", vec![Source::Path(d.join("gone.txt"))], &there.display().to_string(), &t);
        assert_eq!(t.json()["phase"], "failed");
    }

    #[test]
    #[cfg(unix)]
    fn an_open_file_given_goes_whole_whatever_size_it_was_said_to_have() {
        let (agent, d) = (Agent::start(), temp("fd"));
        let there = d.join("there");
        std::fs::create_dir_all(&there).unwrap();
        std::fs::write(d.join("shared.jpg"), vec![9u8; 306_133]).unwrap();
        let fd = std::os::fd::OwnedFd::from(std::fs::File::open(d.join("shared.jpg")).unwrap());
        let t = Transfer::new(6, true);
        // As Android said it once: -1, which the app gave as nothing.
        send(&agent, "x", vec![Source::Fd { fd, name: "shared.jpg".into(), size: 0 }], &there.display().to_string(), &t);
        assert_eq!(t.json()["phase"], "done", "{}", t.json());
        assert_eq!(std::fs::metadata(there.join("shared.jpg")).unwrap().len(), 306_133);
    }

    #[test]
    fn names_from_elsewhere_are_names_here() {
        assert_eq!(local_name("../../etc/passwd"), ".._.._etc_passwd");
        assert_eq!(local_name(".."), "file");
        assert_eq!(local_name("a\\b.txt"), "a_b.txt");
        assert_eq!(local_name("Φωτογραφία 1.jpg"), "Φωτογραφία 1.jpg");
        assert_eq!(remote_join(r"C:\Users\a\Downloads", "x.txt"), r"C:\Users\a\Downloads\x.txt");
        assert_eq!(remote_join("/home/a/", "x.txt"), "/home/a/x.txt");
        assert_eq!(remote_name(r"C:\Users\a\Downloads\"), "Downloads");
        assert_eq!(remote_name("/home/a/logs/"), "logs");
    }
}
