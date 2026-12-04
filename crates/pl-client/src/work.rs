//! The agent's work port, from the app (M6): Claude's commands and files on a remote computer. One request a
//! connection, through the tailnet (see `pl_proto::WorkRequest`).

use std::io::{BufRead as _, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use pl_proto::{WorkReply, WorkRequest};

/// How long one `Job` request waits on the agent before it answers "still running": short, so the user's
/// Stop takes at once (19/11/2026: it took 20 seconds with 20).
const POLL_MS: u64 = 2_000;
/// Folders sent are walked; more files than this is a mistake.
const MAX_FILES: usize = 10_000;

pub type Reader = BufReader<Box<dyn Read + Send>>;
pub type Writer = Box<dyn Write + Send>;

/// How the app reaches an agent's work port: through the tailnet; in tests, any other way.
pub trait Link: Send + Sync {
    /// A connection to `address`'s work port, its reads waiting at most `read_timeout`.
    fn open(&self, address: &str, read_timeout: Duration) -> Result<(Reader, Writer)>;
}

impl Link for pl_tailnet::Tailnet {
    fn open(&self, address: &str, read_timeout: Duration) -> Result<(Reader, Writer)> {
        let remote = format!("{address}:{}", pl_proto::AGENT_WORK_PORT);
        #[cfg(unix)]
        let stream = {
            let fd = self.dial_within(&remote, Duration::from_secs(10)).with_context(|| format!("reach {remote}"))?;
            std::os::unix::net::UnixStream::from(fd)
        };
        #[cfg(not(unix))]
        let stream = self.dial_within(&remote, Duration::from_secs(10)).with_context(|| format!("reach {remote}"))?;
        stream.set_read_timeout(Some(read_timeout))?;
        let read_half = stream.try_clone()?;
        Ok((BufReader::new(Box::new(read_half) as Box<dyn Read + Send>), Box::new(stream)))
    }
}

/// The owner cancelled a transfer (M12): what the counting reader and writer give back.
const CANCELLED: &str = "cancelled";

/// Send `request` (with `body`'s bytes after it), read the answer. The reader stays for bytes that follow.
fn call(link: &dyn Link, address: &str, request: &WorkRequest, body: Option<&mut dyn Read>,
        read_timeout: Duration) -> Result<(WorkReply, Reader)> {
    let (mut reader, mut writer) = link.open(address, read_timeout)?;
    let mut line = serde_json::to_vec(request)?;
    line.push(b'\n');
    writer.write_all(&line)?;
    if let Some(body) = body
        && let Err(e) = pl_proto::copy_big(body, &mut writer)
    {
        if e.to_string() == CANCELLED {
            bail!("{CANCELLED}");
        }
        // The agent may have said no before it took the bytes (a folder of that name): its reason, if it gave one.
        let mut answer = String::new();
        if reader.read_line(&mut answer).is_ok()
            && let Ok(reply) = serde_json::from_str::<WorkReply>(&answer)
            && let Some(why) = reply.error
        {
            bail!("{why}");
        }
        return Err(e.into());
    }
    writer.flush()?;
    let mut answer = String::new();
    if reader.read_line(&mut answer)? == 0 {
        bail!("the agent closed the connection (an older agent, without commands and files?)");
    }
    let reply: WorkReply = serde_json::from_str(&answer).context("the agent's answer")?;
    if !reply.ok {
        bail!("{}", reply.error.as_deref().unwrap_or("the agent said no"));
    }
    Ok((reply, reader))
}

// --- the owner's files (M12) ----------------------------------------------------------------------------

/// How a transfer goes: the bytes moved so far (all its files), and the owner's Cancel.
#[derive(Default)]
pub struct Progress {
    pub bytes: AtomicU64,
    pub cancel: AtomicBool,
}

impl Progress {
    fn check(&self) -> std::io::Result<()> {
        if self.cancel.load(Ordering::Relaxed) { Err(std::io::Error::other(CANCELLED)) } else { Ok(()) }
    }
}

/// Bytes read through it are counted; a Cancel ends the reading.
struct CountRead<'a, R>(R, &'a Progress);

impl<R: Read> Read for CountRead<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.1.check()?;
        let n = self.0.read(buf)?;
        self.1.bytes.fetch_add(n as u64, Ordering::Relaxed);
        Ok(n)
    }
}

/// Bytes written through it are counted; a Cancel ends the writing.
struct CountWrite<'a, W>(W, &'a Progress);

impl<W: Write> Write for CountWrite<'_, W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.1.check()?;
        let n = self.0.write(buf)?;
        self.1.bytes.fetch_add(n as u64, Ordering::Relaxed);
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.0.flush()
    }
}

/// Whether an error is the owner's Cancel.
pub fn cancelled(e: &anyhow::Error) -> bool {
    e.chain().any(|c| c.to_string() == CANCELLED)
}

/// A request without bytes either way (the owner's: `List`, `Places`).
pub fn ask(link: &dyn Link, address: &str, request: &WorkRequest) -> Result<WorkReply> {
    match call(link, address, request, None, Duration::from_secs(30)) {
        Ok((reply, _)) => Ok(reply),
        Err(e) if format!("{e:#}").contains("unknown variant") => {
            bail!("this computer's agent is from before files: it updates itself, or use Update now in Settings")
        }
        Err(e) => Err(e),
    }
}

/// `size` bytes from `from` into the remote file `remote`; with `unique`, beside one of that name (the answer's
/// `path` says where it went). The bytes count in `progress`, and its Cancel ends it (the agent keeps nothing).
#[allow(clippy::too_many_arguments)]
pub fn send_from(link: &dyn Link, address: &str, from: &mut dyn Read, size: u64, mode: Option<u32>, remote: &str,
                 unique: bool, progress: &Progress) -> Result<WorkReply> {
    progress.check()?;
    let request = WorkRequest::Write { path: remote.to_owned(), size, mode, admin: false, unique };
    let mut counted = CountRead(from.take(size), progress);
    // The answer comes once the agent has the file on its disk: a big one takes its time there too.
    Ok(call(link, address, &request, Some(&mut counted), Duration::from_secs(600))?.0)
}

/// The remote file `remote` into `to`: its answer (its `path`, `size`, `mode`) and the bytes that came, which
/// count in `progress`. A Cancel, or a cut, is an error: what `to` took is the caller's to throw away.
pub fn receive_into(link: &dyn Link, address: &str, remote: &str, to: &mut dyn Write, progress: &Progress) -> Result<WorkReply> {
    progress.check()?;
    let request = WorkRequest::Read { path: remote.to_owned(), admin: false };
    let (reply, mut reader) = call(link, address, &request, None, Duration::from_secs(120))?;
    let size = reply.size.unwrap_or(0);
    let shown = reply.path.clone().unwrap_or_else(|| remote.to_owned());
    let mut counted = CountWrite(to, progress);
    let n = pl_proto::copy_big(&mut (&mut reader).take(size), &mut counted)?;
    if n != size {
        bail!("{shown}: the connection ended after {n} of {size} bytes");
    }
    counted.flush()?;
    Ok(reply)
}

/// A bridge request (M11): Proxmox servers, their guests, Wake-on-LAN. A list asks every server the bridge
/// keeps, so the answer may take a while.
pub fn bridge(tn: &pl_tailnet::Tailnet, address: &str, request: &WorkRequest) -> Result<WorkReply> {
    match call(tn, address, request, None, Duration::from_secs(60)) {
        Ok((reply, _)) => Ok(reply),
        Err(e) if format!("{e:#}").contains("an older agent") => {
            bail!("this computer's agent is from before the bridge: update it first")
        }
        Err(e) => Err(e),
    }
}

/// The owner's "Update now" (Phase 3): the agent reads the update feed and puts a newer version in at once.
pub fn update_now(tn: &pl_tailnet::Tailnet, address: &str) -> Result<()> {
    match call(tn, address, &WorkRequest::Update, None, Duration::from_secs(15)) {
        Ok(_) => Ok(()),
        // An agent from before updates: it does not know the request.
        Err(e) if format!("{e:#}").contains("unknown variant") => {
            bail!("This computer's agent is from before updates: install the new version on it once, by hand.")
        }
        Err(e) => Err(e),
    }
}

/// Run a command and follow it to its end: `progress` hears how it goes every 2 seconds; `cancel` stops it.
#[allow(clippy::too_many_arguments)]
pub fn run_command(tn: &pl_tailnet::Tailnet, address: &str, command: &str, cwd: Option<&str>, admin: bool,
                   timeout_s: u64, cancel: &AtomicBool, mut progress: impl FnMut(&WorkReply)) -> Result<WorkReply> {
    let start = WorkRequest::Run { command: command.to_owned(), cwd: cwd.map(str::to_owned), admin, timeout_s };
    let (reply, _) = call(tn, address, &start, None, Duration::from_secs(30))?;
    let job = reply.job.context("no job number")?;
    let mut stopped = false;
    loop {
        if cancel.load(Ordering::Relaxed) && !stopped {
            stopped = true;
            let _ = call(tn, address, &WorkRequest::Stop { job }, None, Duration::from_secs(30));
        }
        let ask = WorkRequest::Job { job, wait_ms: if cancel.load(Ordering::Relaxed) { 1000 } else { POLL_MS } };
        let (r, _) = call(tn, address, &ask, None, Duration::from_millis(POLL_MS) + Duration::from_secs(30))?;
        if r.running != Some(true) {
            return Ok(r);
        }
        progress(&r);
    }
}

pub fn list(tn: &pl_tailnet::Tailnet, address: &str, path: &str, admin: bool) -> Result<WorkReply> {
    Ok(call(tn, address, &WorkRequest::List { path: path.to_owned(), admin }, None, Duration::from_secs(30))?.0)
}

/// One local file to `remote` (a file path). Its permissions go with it (a script stays runnable).
pub fn send_file(tn: &pl_tailnet::Tailnet, address: &str, local: &Path, remote: &str, admin: bool) -> Result<WorkReply> {
    let mut f = std::fs::File::open(local).with_context(|| format!("{}", local.display()))?;
    let meta = f.metadata()?;
    #[cfg(unix)]
    let mode = Some(std::os::unix::fs::PermissionsExt::mode(&meta.permissions()) & 0o7777);
    #[cfg(not(unix))]
    let mode = None;
    let request = WorkRequest::Write { path: remote.to_owned(), size: meta.len(), mode, admin, unique: false };
    Ok(call(tn, address, &request, Some(&mut f), Duration::from_secs(120))?.0)
}

/// Every file to send for `local` (a file, or a folder walked through), with its path below `to`.
pub fn files_to_send(local: &Path, to: &str) -> Result<Vec<(PathBuf, String)>> {
    let to = to.trim_end_matches('/');
    let name = local.file_name().context("no file name")?.to_string_lossy().into_owned();
    let meta = std::fs::metadata(local).with_context(|| format!("{}", local.display()))?;
    if !meta.is_dir() {
        return Ok(vec![(local.to_owned(), format!("{to}/{name}"))]);
    }
    let mut out = Vec::new();
    let mut folders = vec![(local.to_owned(), format!("{to}/{name}"))];
    while let Some((dir, remote)) = folders.pop() {
        let mut entries: Vec<_> = std::fs::read_dir(&dir)?.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let ft = e.file_type()?;
            let child = format!("{remote}/{}", e.file_name().to_string_lossy());
            if ft.is_dir() {
                folders.push((e.path(), child));
            } else if ft.is_file() {
                out.push((e.path(), child));
                if out.len() > MAX_FILES {
                    bail!("{} has more than {MAX_FILES} files: pack it first (tar), then send one file", local.display());
                }
            }
        }
    }
    Ok(out)
}

/// A remote file into the local folder `to`; the local file's path and size. Written next to it first, so a
/// cut connection leaves no half file.
pub fn receive_file(tn: &pl_tailnet::Tailnet, address: &str, remote: &str, to: &Path, admin: bool) -> Result<(PathBuf, u64)> {
    let request = WorkRequest::Read { path: remote.to_owned(), admin };
    let (reply, mut reader) = call(tn, address, &request, None, Duration::from_secs(120))?;
    let size = reply.size.unwrap_or(0);
    let shown = reply.path.unwrap_or_else(|| remote.to_owned());
    let name = Path::new(&shown).file_name().context("no file name")?.to_owned();
    std::fs::create_dir_all(to).with_context(|| format!("make {}", to.display()))?;
    let target = to.join(&name);
    let part = to.join(format!(".{}.portlight-part", name.to_string_lossy()));
    let mut f = std::fs::File::create(&part).with_context(|| format!("{}", part.display()))?;
    let got = pl_proto::copy_big(&mut (&mut reader).take(size), &mut f);
    match got {
        Ok(n) if n == size => {
            #[cfg(unix)]
            if let Some(mode) = reply.mode {
                let _ = f.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(mode & 0o777));
            }
            drop(f);
            std::fs::rename(&part, &target)?;
            Ok((target, size))
        }
        Ok(n) => {
            let _ = std::fs::remove_file(&part);
            bail!("{shown}: the connection ended after {n} of {size} bytes")
        }
        Err(e) => {
            let _ = std::fs::remove_file(&part);
            Err(e.into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_is_sent_file_by_file_below_its_own_name() {
        let d = std::env::temp_dir().join(format!("pl-send-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("proj/src")).unwrap();
        std::fs::write(d.join("proj/Cargo.toml"), "x").unwrap();
        std::fs::write(d.join("proj/src/main.rs"), "y").unwrap();
        let mut got = files_to_send(&d.join("proj"), "~/work/").unwrap();
        got.sort_by(|a, b| a.1.cmp(&b.1));
        let remote: Vec<_> = got.iter().map(|g| g.1.as_str()).collect();
        assert_eq!(remote, ["~/work/proj/Cargo.toml", "~/work/proj/src/main.rs"]);
        let one = files_to_send(&d.join("proj/Cargo.toml"), "/tmp").unwrap();
        assert_eq!(one[0].1, "/tmp/Cargo.toml");
    }
}
