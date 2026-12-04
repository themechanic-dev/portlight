//! The agent's copy of what the owner's apps share (`pl_proto::AGENT_SYNC_PORT`, Phase 3: the shortcuts, his
//! choice 21/11/2026). An app sends all it has; the agent merges it with its copy, keeps the merge and answers
//! it. So a phone finds the shortcuts made on a PC even while that PC is off, as long as one agent is on.
//! Only the owner's devices reach it (the tailnet forward checks who connects).

use anyhow::{Context, Result};
use pl_proto::sync::{MAX_BUNDLE, SyncBundle, merge};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// The copy, in the agent's state folder (only root's / SYSTEM's).
pub const FILE: &str = "sync.json";

/// Linux: the sync socket, next to the work and audio sockets (a folder only root may open).
#[cfg(target_os = "linux")]
pub const SOCKET: &str = "/run/portlight-agent/sync.sock";

static READY: AtomicBool = AtomicBool::new(false);
/// One exchange at a time reads and writes the copy.
static COPY: Mutex<()> = Mutex::new(());

/// Whether the sync port listens (the agent then says "sync" in its info).
pub fn ready() -> bool {
    READY.load(Ordering::Relaxed)
}

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

fn load(file: &Path) -> SyncBundle {
    std::fs::read(file).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn save(file: &Path, bundle: &SyncBundle) -> Result<()> {
    let tmp = file.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec(bundle)?)?;
    std::fs::rename(&tmp, file)?;
    Ok(())
}

/// One request: what the app has (a JSON line) merged into the copy; the merge is kept and is the answer.
fn exchange(line: &str, file: &Path) -> Result<String> {
    let theirs: SyncBundle = serde_json::from_str(line.trim()).context("not a sync bundle")?;
    let _one = COPY.lock().unwrap();
    let merged = merge(&load(file), &theirs, now_ms());
    save(file, &merged)?;
    Ok(serde_json::to_string(&merged)?)
}

fn serve(read: impl Read, mut write: impl Write, file: &Path) {
    let mut line = String::new();
    let mut reader = BufReader::new(read.take(MAX_BUNDLE as u64 + 1));
    if reader.read_line(&mut line).is_err() || line.is_empty() || line.len() > MAX_BUNDLE {
        return;
    }
    let reply = match exchange(&line, file) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("[sync] {e:#}");
            return;
        }
    };
    let _ = write.write_all(reply.as_bytes()).and_then(|_| write.write_all(b"\n"));
}

/// Linux: listen on `path` (made only root's), the copy in `file`.
#[cfg(target_os = "linux")]
pub fn start_unix(path: &Path, file: PathBuf) -> Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    use std::os::unix::net::UnixListener;
    let dir = path.parent().context("the socket's folder")?;
    std::fs::create_dir_all(dir)?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    let _ = std::fs::remove_file(path);
    let listener = UnixListener::bind(path).with_context(|| format!("listen on {}", path.display()))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    std::thread::Builder::new().name("sync".into()).spawn(move || {
        for conn in listener.incoming() {
            let Ok(c) = conn else {
                std::thread::sleep(Duration::from_millis(200));
                continue;
            };
            let file = file.clone();
            let _ = std::thread::Builder::new().name("sync-request".into()).spawn(move || {
                let _ = c.set_read_timeout(Some(Duration::from_secs(20)));
                if let Ok(r) = c.try_clone() {
                    serve(r, c, &file);
                }
            });
        }
    })?;
    READY.store(true, Ordering::Relaxed);
    eprintln!("[sync] shared shortcuts on {}", path.display());
    Ok(())
}

/// Windows: listen on a port of 127.0.0.1 (the tailnet forward is its only door), the copy in `file`.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn start_tcp(file: PathBuf) -> Result<u16> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    std::thread::Builder::new().name("sync".into()).spawn(move || {
        for conn in listener.incoming() {
            let Ok(c) = conn else {
                std::thread::sleep(Duration::from_millis(200));
                continue;
            };
            let file = file.clone();
            let _ = std::thread::Builder::new().name("sync-request".into()).spawn(move || {
                let _ = c.set_read_timeout(Some(Duration::from_secs(20)));
                if let Ok(r) = c.try_clone() {
                    serve(r, c, &file);
                }
            });
        }
    })?;
    READY.store(true, Ordering::Relaxed);
    eprintln!("[sync] shared shortcuts on 127.0.0.1:{port}");
    Ok(port)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::BufReader;

    fn line(id: &str, updated: i64, name: &str) -> String {
        format!(r#"{{"items":[{{"kind":"shortcut","id":"{id}","created":1,"updated":{updated},"value":{{"name":"{name}"}}}}]}}"#)
    }

    #[test]
    fn the_copy_keeps_what_each_app_brought() {
        let dir = std::env::temp_dir().join(format!("pl-sync-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join(FILE);
        let _ = std::fs::remove_file(&file);
        // The phone brings one, the PC another and a newer change of the first: all three end in the copy.
        exchange(&line("a", 10, "Claude"), &file).unwrap();
        let answer: SyncBundle = serde_json::from_str(&exchange(&line("b", 11, "Run"), &file).unwrap()).unwrap();
        assert_eq!(answer.items.len(), 2);
        exchange(&line("a", 20, "Dictate"), &file).unwrap();
        let kept = load(&file);
        assert_eq!(kept.items.len(), 2);
        assert_eq!(kept.items.iter().find(|i| i.id == "a").unwrap().value["name"], "Dictate");
        assert!(exchange("not json", &file).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn one_line_in_one_line_out_over_a_socket() {
        let dir = std::env::temp_dir().join(format!("pl-sync-tcp-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let port = start_tcp(dir.join(FILE)).unwrap();
        let mut c = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        c.write_all(format!("{}\n", line("x", 5, "Copy")).as_bytes()).unwrap();
        let mut answer = String::new();
        BufReader::new(c).read_line(&mut answer).unwrap();
        let b: SyncBundle = serde_json::from_str(&answer).unwrap();
        assert_eq!(b.items[0].id, "x");
        assert!(ready());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
