//! The app's updater (his choice 21/11/2026, «Μόνες τους»). The system runs it every 15 minutes, as root or
//! SYSTEM: a systemd timer on Linux, a scheduled task on Windows, which the package and the setup program put in.
//! It reads the feed about every 6 hours, downloads the new version and checks it, and puts it in while Portlight
//! is closed, with no password and no "Yes". The app reads its state file for the line in its Settings
//! ("0.2.1 goes in within 15 minutes after Portlight closes").

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use anyhow::Result;

use crate::{State, Target, fetch, state, system};

const STATE_FILE: &str = "state.json";
const LOG_FILE: &str = "update.log";
/// An install that could not go in is tried again after this.
const RETRY_INSTALL_S: u64 = 6 * 3600;
/// An install that did not end (the setup cut off: a power cut, the computer turned off) may have left the app
/// half new: tried again at once, on the next round with Portlight closed, not 6 hours later (28/11/2026).
const RETRY_UNFINISHED_S: u64 = 0;

/// The updater's folder (readable by everyone: the app reads the state from it).
pub fn dir() -> PathBuf {
    #[cfg(target_os = "linux")]
    {
        PathBuf::from("/var/lib/portlight-update")
    }
    #[cfg(windows)]
    {
        let base = std::env::var_os("ProgramData").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
        base.join("Portlight").join("update")
    }
}

/// Where the app reads how its updates stand.
pub fn state_file() -> PathBuf {
    dir().join(STATE_FILE)
}

#[cfg(target_os = "linux")]
const TARGET: Target = Target::LinuxApp;
#[cfg(windows)]
const TARGET: Target = Target::WindowsApp;

/// The app's own program, next to this updater.
fn app_program() -> PathBuf {
    #[cfg(target_os = "linux")]
    {
        PathBuf::from("/opt/portlight/portlight")
    }
    #[cfg(windows)]
    {
        std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join("portlight.exe"))).unwrap_or_default()
    }
}

/// Whether the app here was put in by the package or the setup program (a build folder is not updated).
fn from_package() -> bool {
    #[cfg(target_os = "linux")]
    {
        system::installed_from_package("portlight", &app_program())
    }
    #[cfg(windows)]
    {
        app_program().parent().is_some_and(|d| d.join("unins000.exe").exists())
    }
}

fn app_running() -> bool {
    #[cfg(target_os = "linux")]
    {
        system::program_running(&app_program())
    }
    #[cfg(windows)]
    {
        system::image_running("portlight.exe")
    }
}

/// One round (the timer's or the task's).
pub fn run_once() -> Result<()> {
    let dir = dir();
    std::fs::create_dir_all(&dir)?;
    let (path, log) = (dir.join(STATE_FILE), dir.join(LOG_FILE));
    let mut st = State::load(&path);
    let now = state::now();
    let before = std::mem::replace(&mut st.running, crate::VERSION.to_owned());
    // This round runs the version the last one put in (Windows: the setup went on after that round ended).
    if st.state == "installing" && before != crate::VERSION {
        system::log_line(&log, &format!("{}: in", crate::VERSION));
        st.installed = Some(crate::VERSION.to_owned());
        st.installed_at = now;
        st.state = "up-to-date".into();
    }
    // A version that went in but did not change this program (a wrong package): never again, or it would go in
    // every 15 minutes (seen 21/11/2026 with a test package).
    if let Some(v) = st.installed.clone()
        && crate::feed::newer(&v, crate::VERSION)
        && before == crate::VERSION
        && !st.bad.contains(&v)
    {
        system::log_line(&log, &format!("{v}: it went in, but this is still {}: not tried again", crate::VERSION));
        st.bad.push(v);
    }
    if !from_package() {
        st.state = "not-from-package".into();
        st.waiting_for = None;
        return st.save(&path);
    }
    if st.due(now) {
        match fetch::feed(crate::FEED_URL) {
            Ok(feed) => st.read_ok(feed, now),
            Err(e) => {
                system::log_line(&log, &format!("the feed: {e:#}"));
                st.read_failed(format!("{e:#}"), now);
            }
        }
    }
    let wanted = st.wanted(crate::VERSION).and_then(|f| f.file(TARGET).map(|file| (f.version.clone(), file.clone())));
    let Some((version, file)) = wanted else {
        st.state = st.idle().into();
        st.waiting_for = None;
        drop_staged(&mut st);
        return st.save(&path);
    };
    // The setup started by an earlier round still works (Windows): it is left alone.
    if st.installing(&version, now) {
        return st.save(&path);
    }
    if st.state == "installing" {
        system::log_line(&log, &format!("{version}: the install did not end in {} minutes", state::INSTALL_TAKES_S / 60));
        st.state = "error".into();
        st.error = Some("The last install did not end.".into());
        st.retry_after = now + RETRY_UNFINISHED_S;
    }
    let staged = st.staged_version.as_deref() == Some(version.as_str()) && st.staged.as_ref().is_some_and(|p| Path::new(p).exists());
    if !staged {
        drop_staged(&mut st);
        st.state = "downloading".into();
        st.save(&path)?;
        system::log_line(&log, &format!("{version}: downloading {}", file.url));
        match fetch::download(&file, &dir, |_, _| {}, &AtomicBool::new(false)) {
            Ok(got) => {
                st.staged = Some(got.display().to_string());
                st.staged_version = Some(version.clone());
                system::log_line(&log, &format!("{version}: downloaded, its SHA-256 checked"));
            }
            Err(e) => {
                system::log_line(&log, &format!("{version}: {e:#}"));
                st.state = "error".into();
                st.error = Some(format!("{e:#}"));
                return st.save(&path);
            }
        }
    }
    st.state = "ready".into();
    if now < st.retry_after {
        return st.save(&path);
    }
    if app_running() {
        st.waiting_for = Some("Portlight to close".into());
        return st.save(&path);
    }
    st.waiting_for = None;
    st.state = "installing".into();
    st.installing_at = now;
    st.save(&path)?;
    system::log_line(&log, &format!("{version}: putting it in (Portlight is closed)"));
    let staged_file = PathBuf::from(st.staged.clone().unwrap_or_default());
    match install(&staged_file, &dir, &log) {
        Ok(true) => {
            system::log_line(&log, &format!("{version}: in"));
            st.installed = Some(version);
            st.installed_at = now;
            st.state = "up-to-date".into();
            st.error = None;
            drop_staged(&mut st);
        }
        // Windows: the setup goes on after this round (it replaces this program too); the next round sees it.
        Ok(false) => {}
        Err(e) => {
            system::log_line(&log, &format!("{version}: {e:#}"));
            st.state = "error".into();
            st.error = Some(format!("{e:#}"));
            st.retry_after = now + RETRY_INSTALL_S;
        }
    }
    st.save(&path)
}

fn drop_staged(st: &mut State) {
    if let Some(p) = st.staged.take() {
        let _ = std::fs::remove_file(p);
    }
    st.staged_version = None;
}

/// Put `file` in: Ok(true) when it is in, Ok(false) when it goes on by itself.
#[cfg(target_os = "linux")]
fn install(file: &Path, _dir: &Path, log: &Path) -> Result<bool> {
    system::apt_install(file, log)?;
    Ok(true)
}

/// Windows: the setup program started apart, since it replaces this updater too.
#[cfg(windows)]
fn install(file: &Path, dir: &Path, _log: &Path) -> Result<bool> {
    let setup_log = dir.join("setup.log");
    let args = [
        std::ffi::OsStr::new("/VERYSILENT"),
        std::ffi::OsStr::new("/SUPPRESSMSGBOXES"),
        std::ffi::OsStr::new("/NORESTART"),
        std::ffi::OsStr::new("/SP-"),
    ];
    let log_arg = std::ffi::OsString::from(format!("/LOG={}", setup_log.display()));
    let mut all: Vec<&std::ffi::OsStr> = args.to_vec();
    all.push(&log_arg);
    system::start_apart(file, &all)?;
    Ok(false)
}
