//! The agent keeps itself new (his choice 21/11/2026, «Μόνοι τους»). It reads the signed feed about every 6
//! hours, fetches its own new version and checks it. Then it puts it in once no one has used the computer through
//! it for 5 minutes (no viewer, no request of Claude's, no command running), or at once when the owner asks from
//! the app ("Update now").
//!
//! The putting in is done by a copy of the agent started apart (`--apply-update`), because the install stops this
//! agent. That copy first keeps the old program's files. If the new agent is not back in 2 minutes (in the
//! tailnet, as the old one was), it puts the old files back, and that version is never tried here again: the
//! agent is often the only way to a computer far away.
//!
//! Only an agent installed from Portlight's package updates itself (one run from a build folder for tests does
//! not).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};
use pl_update::{State, Target, fetch, state, system};

/// In the agent's state folder: the files on their way, `update.json`, `update.log`, the old program kept.
pub const DIR: &str = "updates";
const STATE_FILE: &str = "update.json";
const LOG_FILE: &str = "update.log";
const KEPT: &str = "previous";
/// No one for this long before a new version goes in.
const IDLE: Duration = Duration::from_secs(5 * 60);
/// The new agent back in this time, or the old one is put back.
const BACK_IN: Duration = Duration::from_secs(120);

/// The newer version this agent has ready or is putting in (its "who are you" answer gives it).
static PENDING: Mutex<Option<String>> = Mutex::new(None);
/// "Update now", from the owner's app.
static NOW: (Mutex<bool>, Condvar) = (Mutex::new(false), Condvar::new());
/// When a round last saw someone using the computer in a way this process does not count (Windows: a viewer of
/// the helper). Each round looks; a new version waits 5 minutes after (29/11/2026, VM 304: it went in a minute
/// after the viewer left, as this process had never counted that viewer).
static ELSEWHERE_SEEN: Mutex<Option<Instant>> = Mutex::new(None);
static RUNNING: AtomicBool = AtomicBool::new(false);
/// Its rounds found that this agent did not come from the package.
static NOT_OURS: AtomicBool = AtomicBool::new(false);

/// The newer version on its way here, if any.
pub fn pending() -> Option<String> {
    PENDING.lock().unwrap().clone()
}

/// The owner asked: the feed now, and a newer version in at once.
pub fn now() -> Result<()> {
    if !RUNNING.load(Ordering::SeqCst) || NOT_OURS.load(Ordering::SeqCst) {
        bail!("This agent was not installed from Portlight's package, so it does not update itself.");
    }
    *NOW.0.lock().unwrap() = true;
    NOW.1.notify_all();
    Ok(())
}

pub struct Updater {
    /// The agent's state folder.
    pub state_dir: PathBuf,
    pub target: Target,
    /// Where the program's files are (the old ones are kept from here).
    pub program_dir: PathBuf,
    /// Someone uses the computer in a way this process does not see (Windows: the viewer's connection is the
    /// helper's, in the user's session).
    pub busy_elsewhere: fn() -> bool,
}

/// The updater, on a thread of its own. Each round first looks whether this agent came from the package
/// (`from_package`): it is asked then, not at the start, when the package's own install may still be going on.
pub fn start(u: Updater, from_package: fn() -> bool) {
    RUNNING.store(true, Ordering::SeqCst);
    let started = std::thread::Builder::new().name("update".into()).spawn(move || run(&u, from_package));
    if let Err(e) = started {
        RUNNING.store(false, Ordering::SeqCst);
        eprintln!("[update] not started: {e}");
    }
}

/// Sleep `wait`, or less when the owner asks; whether they asked.
fn sleep_or_now(wait: Duration) -> bool {
    let (lock, asked) = &NOW;
    let guard = lock.lock().unwrap();
    let (mut guard, _) = asked.wait_timeout_while(guard, wait, |now| !*now).unwrap();
    std::mem::take(&mut *guard)
}

fn run(u: &Updater, from_package: fn() -> bool) {
    let dir = u.state_dir.join(DIR);
    if let Err(e) = std::fs::create_dir_all(&dir) {
        eprintln!("[update] {}: {e}", dir.display());
        return;
    }
    // The first round 2 to 10 minutes after the start: the agents of a tailnet do not all knock at once after a
    // power cut, and a new agent first settles.
    let mut wait = Duration::from_secs(120 + state::random_below(480));
    let mut said = false;
    loop {
        let urgent = sleep_or_now(wait);
        if !from_package() {
            NOT_OURS.store(true, Ordering::SeqCst);
            if !said {
                eprintln!("[update] not installed from Portlight's package: this agent does not update itself");
                said = true;
            }
            wait = Duration::from_secs(3600);
            continue;
        }
        wait = match round(u, &dir, urgent) {
            Ok(w) => w,
            Err(e) => {
                let path = dir.join(STATE_FILE);
                let mut st = State::load(&path);
                st.state = "error".into();
                st.error = Some(format!("{e:#}"));
                let _ = st.save(&path);
                system::log_line(&dir.join(LOG_FILE), &format!("{e:#}"));
                Duration::from_secs(3600)
            }
        };
    }
}

fn drop_staged(st: &mut State) {
    if let Some(p) = st.staged.take() {
        let _ = std::fs::remove_file(p);
    }
    st.staged_version = None;
}

/// One round: the feed when it is time (or asked), the new file, and the moment to put it in. Gives how long
/// until the next round.
fn round(u: &Updater, dir: &Path, urgent: bool) -> Result<Duration> {
    let path = dir.join(STATE_FILE);
    let log = dir.join(LOG_FILE);
    let mut st = State::load(&path);
    st.running = pl_proto::VERSION.into();
    let now = state::now();
    if urgent || st.due(now) {
        match fetch::feed(pl_update::FEED_URL) {
            Ok(feed) => st.read_ok(feed, now),
            Err(e) => {
                system::log_line(&log, &format!("the feed: {e:#}"));
                st.read_failed(format!("{e:#}"), now);
            }
        }
    }
    let until_feed = Duration::from_secs(st.next_check.saturating_sub(now).max(60));
    let wanted = st.wanted(pl_proto::VERSION).and_then(|f| f.file(u.target).map(|file| (f.version.clone(), file.clone())));
    let Some((version, file)) = wanted else {
        *PENDING.lock().unwrap() = None;
        if st.state != "error" || st.error.is_none() {
            st.state = "up-to-date".into();
        }
        st.waiting_for = None;
        drop_staged(&mut st);
        st.save(&path)?;
        return Ok(until_feed);
    };
    *PENDING.lock().unwrap() = Some(version.clone());
    // The copy started by an earlier round still works: it is left alone.
    if st.installing(&version, now) {
        return Ok(Duration::from_secs(60));
    }

    let staged = st.staged_version.as_deref() == Some(version.as_str()) && st.staged.as_ref().is_some_and(|p| Path::new(p).exists());
    if !staged {
        drop_staged(&mut st);
        st.state = "downloading".into();
        st.save(&path)?;
        system::log_line(&log, &format!("{version}: downloading {}", file.url));
        let got = fetch::download(&file, dir, |_, _| {}, &AtomicBool::new(false))?;
        st.staged = Some(got.display().to_string());
        st.staged_version = Some(version.clone());
        system::log_line(&log, &format!("{version}: downloaded, its SHA-256 checked"));
    }
    st.state = "ready".into();
    if !urgent && now < st.retry_after {
        st.save(&path)?;
        return Ok(Duration::from_secs((st.retry_after - now).clamp(60, 3600)));
    }
    st.error = None;
    let busy_now = (u.busy_elsewhere)();
    let seen = {
        let mut seen = ELSEWHERE_SEEN.lock().unwrap();
        if busy_now {
            *seen = Some(Instant::now());
        }
        *seen
    };
    let free = free_to_update(busy_now, seen, crate::busy::idle_for(), Instant::now());
    if !urgent && !free {
        st.waiting_for = Some("no one connected".into());
        st.save(&path)?;
        return Ok(Duration::from_secs(60));
    }
    st.waiting_for = None;
    st.state = "installing".into();
    st.installing_at = now;
    st.save(&path)?;
    let why = if urgent { "asked from the app" } else { "no one connected" };
    system::log_line(&log, &format!("{version}: putting it in ({why})"));
    let file = PathBuf::from(st.staged.clone().unwrap_or_default());
    apply_apart(u, dir, &file, &version)?;
    // The install stops this agent; still here in 10 minutes, the next round looks again.
    Ok(Duration::from_secs(600))
}

// --- the copy started apart ---------------------------------------------------------------------------------

/// Start the copy that puts `file` in.
fn apply_apart(u: &Updater, dir: &Path, file: &Path, version: &str) -> Result<()> {
    #[cfg(target_os = "linux")]
    let (from, copy) = (PathBuf::from(crate::linux_main::OWN_PROGRAM), dir.join("portlight-agent-apply"));
    #[cfg(windows)]
    let (from, copy) = (std::env::current_exe()?, dir.join("portlight-agent-apply.exe"));
    std::fs::copy(&from, &copy).with_context(|| format!("copy the agent to {}", copy.display()))?;
    let args = [
        std::ffi::OsStr::new("--apply-update"),
        file.as_os_str(),
        std::ffi::OsStr::new(version),
        u.state_dir.as_os_str(),
        u.program_dir.as_os_str(),
    ];
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&copy, std::fs::Permissions::from_mode(0o700))?;
        system::start_apart(&format!("portlight-agent-update-{}", state::now()), &copy, &args)
    }
    #[cfg(windows)]
    system::start_apart(&copy, &args)
}

/// `--apply-update FILE VERSION STATE_DIR PROGRAM_DIR`: keep the old program, put the new one in, and wait for
/// it; the old one back if it does not come.
pub fn apply_main(args: &[String]) -> Result<()> {
    let [file, version, state_dir, program_dir] = args else {
        bail!("--apply-update FILE VERSION STATE_DIR PROGRAM_DIR");
    };
    let (state_dir, program_dir) = (PathBuf::from(state_dir), PathBuf::from(program_dir));
    let dir = state_dir.join(DIR);
    let (path, log) = (dir.join(STATE_FILE), dir.join(LOG_FILE));
    let before = status(&state_dir).and_then(|s| s["state"].as_str().map(str::to_owned)).unwrap_or_default();
    let kept = dir.join(KEPT);
    keep_program(&program_dir, &kept)?;
    system::log_line(&log, &format!("{version}: the old program kept in {}", kept.display()));
    let installed = install(Path::new(file), &dir, &log);
    let back = installed.is_ok() && back_in(&state_dir, version, &before);
    let mut st = State::load(&path);
    if back {
        system::log_line(&log, &format!("{version}: in, and back ({before})"));
        st.installed = Some(version.clone());
        st.installed_at = state::now();
        st.state = "up-to-date".into();
        st.error = None;
        drop_staged(&mut st);
    } else {
        let why = match &installed {
            Err(e) => format!("{e:#}"),
            Ok(()) => format!("{version} did not come back in {} s", BACK_IN.as_secs()),
        };
        system::log_line(&log, &format!("{why}: the old program back"));
        if let Err(e) = restore_program(&program_dir, &kept, &log) {
            system::log_line(&log, &format!("the old program could not be put back: {e:#}"));
        }
        // A version that went in and did not start is never tried again here; one that could not go in (the
        // system's own updates held the lock, say) is tried at the next round.
        if installed.is_ok() && !st.bad.contains(version) {
            st.bad.push(version.clone());
        } else if installed.is_err() {
            st.retry_after = state::now() + 6 * 3600;
        }
        st.state = "error".into();
        st.error = Some(why);
    }
    st.save(&path)
}

/// The agent's status.json (written by the service: its state in the tailnet and its version).
fn status(state_dir: &Path) -> Option<serde_json::Value> {
    serde_json::from_slice(&std::fs::read(state_dir.join("status.json")).ok()?).ok()
}

/// The new agent wrote its status: as `version`, and in the tailnet again if the old one was.
fn back_in(state_dir: &Path, version: &str, before: &str) -> bool {
    let until = Instant::now() + BACK_IN;
    while Instant::now() < until {
        if let Some(s) = status(state_dir)
            && s["version"] == version
            && (before != "Running" || s["state"] == "Running")
        {
            return true;
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    false
}

/// The program's own files (what the package or the setup put in `program_dir`).
fn program_files(program_dir: &Path) -> Vec<PathBuf> {
    #[cfg(target_os = "linux")]
    {
        let _ = program_dir;
        vec![PathBuf::from("/usr/bin/portlight-agent"), PathBuf::from("/usr/lib/portlight/libpltsnet.so")]
    }
    #[cfg(windows)]
    {
        vec![program_dir.join("portlight-agent.exe"), program_dir.join("pltsnet.dll")]
    }
}

fn keep_program(program_dir: &Path, kept: &Path) -> Result<()> {
    let _ = std::fs::remove_dir_all(kept);
    std::fs::create_dir_all(kept)?;
    for f in program_files(program_dir) {
        let name = f.file_name().context("a file name")?;
        std::fs::copy(&f, kept.join(name)).with_context(|| format!("keep {}", f.display()))?;
    }
    Ok(())
}

fn restore_program(program_dir: &Path, kept: &Path, log: &Path) -> Result<()> {
    service(false, log);
    for f in program_files(program_dir) {
        let name = f.file_name().context("a file name")?;
        // Beside it first, then in its place in one step.
        let beside = f.with_extension("portlight-old");
        std::fs::copy(kept.join(name), &beside).with_context(|| format!("put back {}", f.display()))?;
        std::fs::rename(&beside, &f).with_context(|| format!("put back {}", f.display()))?;
    }
    service(true, log);
    Ok(())
}

#[cfg(target_os = "linux")]
fn install(file: &Path, _dir: &Path, log: &Path) -> Result<()> {
    system::apt_install(file, log)
}

#[cfg(windows)]
fn install(file: &Path, dir: &Path, log: &Path) -> Result<()> {
    system::run_setup(file, &dir.join("setup.log"), log)
}

/// Start or stop the agent's service.
fn service(start: bool, log: &Path) {
    // A version that never started was started again and again by systemd, which may then refuse a start
    // ("too quickly"): that count goes first.
    #[cfg(target_os = "linux")]
    if start {
        let _ = std::process::Command::new("systemctl").args(["reset-failed", "portlight-agent.service"]).status();
    }
    #[cfg(target_os = "linux")]
    let done = std::process::Command::new("systemctl")
        .args([if start { "start" } else { "stop" }, "portlight-agent.service"])
        .status();
    #[cfg(windows)]
    let done = std::process::Command::new("net").args([if start { "start" } else { "stop" }, crate::win::SERVICE]).status();
    let word = if start { "started" } else { "stopped" };
    match done {
        Ok(s) if s.success() => system::log_line(log, &format!("the service {word}")),
        Ok(s) => system::log_line(log, &format!("the service not {word} ({s})")),
        Err(e) => system::log_line(log, &format!("the service not {word}: {e}")),
    }
}

/// Whether a new version may go in now: no one uses the computer through this agent, and no one has for 5
/// minutes, neither in a way this process counts (`idle`) nor elsewhere (`elsewhere_seen`, last seen then).
fn free_to_update(busy_elsewhere: bool, elsewhere_seen: Option<Instant>, idle: Option<Duration>, now: Instant) -> bool {
    !busy_elsewhere
        && elsewhere_seen.is_none_or(|t| now.saturating_duration_since(t) >= IDLE)
        && idle.is_some_and(|d| d >= IDLE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_viewer_that_just_left_holds_the_update_five_minutes() {
        let now = Instant::now() + Duration::from_secs(3600);
        let never = Some(Duration::MAX);
        // No one, ever: at once.
        assert!(free_to_update(false, None, never, now));
        // A viewer of the helper now, or one seen a minute ago (the round after it left): not yet.
        assert!(!free_to_update(true, Some(now), never, now));
        assert!(!free_to_update(false, Some(now - Duration::from_secs(60)), never, now));
        // Seen last 5 minutes ago: now.
        assert!(free_to_update(false, Some(now - IDLE), never, now));
        // This process's own uses still count: a command 2 minutes ago, or one running.
        assert!(!free_to_update(false, None, Some(Duration::from_secs(120)), now));
        assert!(!free_to_update(false, None, None, now));
    }

    #[test]
    fn the_new_agent_must_be_back_as_it_was() {
        let dir = std::env::temp_dir().join(format!("pl-agent-update-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let write = |v: serde_json::Value| std::fs::write(dir.join("status.json"), v.to_string()).unwrap();
        write(serde_json::json!({"state": "Running", "version": "0.2.0"}));
        assert!(back_in(&dir, "0.2.0", "Running"));
        // Signed out before: its new version waiting for a sign-in is back too.
        write(serde_json::json!({"state": "NeedsLogin", "version": "0.2.0"}));
        assert!(back_in(&dir, "0.2.0", "NeedsLogin"));
        assert_eq!(status(&dir).unwrap()["state"], "NeedsLogin");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn update_now_needs_the_updater() {
        assert!(now().unwrap_err().to_string().contains("does not update itself"));
        assert!(pending().is_none());
    }
}
