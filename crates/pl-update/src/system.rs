//! Putting a version in, on each system: the package through apt (Linux), the setup program silently (Windows);
//! whether a program runs; a program started apart, so that it outlives the one that starts it (the service it
//! updates is stopped on the way).

use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{Context as _, Result, bail};

/// A line in a log file, with the time (UTC).
pub fn log_line(log: &Path, line: &str) {
    use std::io::Write as _;
    let secs = crate::state::now();
    let (h, m, s) = ((secs / 3600) % 24, (secs / 60) % 60, secs % 60);
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(log) {
        let _ = writeln!(f, "{h:02}:{m:02}:{s:02} {line}");
    }
    // Never a panic for an output nobody reads (the app's updater runs inside the app).
    let _ = writeln!(std::io::stderr(), "[update] {line}");
}

/// A command's output into the log; its exit code.
fn run_logged(mut cmd: Command, log: &Path) -> Result<i32> {
    let out = std::fs::OpenOptions::new().create(true).append(true).open(log).with_context(|| format!("{}", log.display()))?;
    let status = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::from(out.try_clone()?))
        .stderr(Stdio::from(out))
        .status()
        .with_context(|| format!("start {cmd:?}"))?;
    Ok(status.code().unwrap_or(-1))
}

// --- Linux -------------------------------------------------------------------------------------------------

/// Whether `exe` is a file of `package` in dpkg's list (an agent run from a build folder for tests is not
/// updated). Only who owns the file: a service the package starts from its own install script runs while dpkg
/// still calls the package half-installed (21/11/2026: the agent never updated itself, so).
#[cfg(target_os = "linux")]
pub fn installed_from_package(package: &str, exe: &Path) -> bool {
    Command::new("dpkg-query")
        .args(["-S", &exe.to_string_lossy()])
        .stdin(Stdio::null())
        .output()
        .is_ok_and(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).starts_with(&format!("{package}:")))
}

/// The package file put in through apt (its dependencies too), waiting up to 5 minutes for another install that
/// holds the lock (the system's own updates).
#[cfg(target_os = "linux")]
pub fn apt_install(file: &Path, log: &Path) -> Result<()> {
    let mut cmd = Command::new("apt-get");
    cmd.args(["install", "-y", "-o", "DPkg::Lock::Timeout=300", "-o", "Dpkg::Options::=--force-confold"])
        .arg(file)
        .env("DEBIAN_FRONTEND", "noninteractive");
    match run_logged(cmd, log)? {
        0 => Ok(()),
        code => bail!("apt-get could not put it in (exit {code}; see {})", log.display()),
    }
}

/// Whether a process runs `exe` (any user's).
#[cfg(target_os = "linux")]
pub fn program_running(exe: &Path) -> bool {
    let deleted = format!("{} (deleted)", exe.display());
    let Ok(dir) = std::fs::read_dir("/proc") else { return false };
    dir.flatten().filter(|e| e.file_name().to_string_lossy().bytes().all(|b| b.is_ascii_digit())).any(|e| {
        std::fs::read_link(e.path().join("exe")).is_ok_and(|p| p == exe || p.to_string_lossy() == deleted)
    })
}

/// `program` started in a systemd unit of its own (`unit`), so it lives on when the service that started it is
/// stopped or restarted.
#[cfg(target_os = "linux")]
pub fn start_apart(unit: &str, program: &Path, args: &[&std::ffi::OsStr]) -> Result<()> {
    let status = Command::new("systemd-run")
        .args(["--unit", unit, "--collect", "--quiet", "--no-block", "--property=Nice=5"])
        .arg(program)
        .args(args)
        .stdin(Stdio::null())
        .status()
        .context("systemd-run")?;
    if !status.success() {
        bail!("systemd-run could not start {unit} ({status})");
    }
    Ok(())
}

// --- Windows -----------------------------------------------------------------------------------------------

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// The setup program, silently, until it ends (its own log in `setup_log`).
#[cfg(windows)]
pub fn run_setup(setup: &Path, setup_log: &Path, log: &Path) -> Result<()> {
    use std::os::windows::process::CommandExt as _;
    let mut cmd = Command::new(setup);
    cmd.args(["/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART", "/SP-"])
        .arg(format!("/LOG={}", setup_log.display()))
        .creation_flags(CREATE_NO_WINDOW);
    match run_logged(cmd, log)? {
        0 => Ok(()),
        code => bail!("the setup program could not put it in (exit {code}; see {})", setup_log.display()),
    }
}

/// Whether a program with this file name runs, in any session ("portlight.exe").
#[cfg(windows)]
pub fn image_running(name: &str) -> bool {
    use std::os::windows::process::CommandExt as _;
    Command::new("tasklist")
        .args(["/FI", &format!("IMAGENAME eq {name}"), "/NH", "/FO", "CSV"])
        .stdin(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).to_lowercase().contains(&format!("\"{}\"", name.to_lowercase())))
}

/// `program` started on its own (no console, its own group, out of any job of ours), so it lives on when the
/// service or task that started it ends.
#[cfg(windows)]
pub fn start_apart(program: &Path, args: &[&std::ffi::OsStr]) -> Result<()> {
    use std::os::windows::process::CommandExt as _;
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
    let start = |flags: u32| {
        Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(flags)
            .spawn()
    };
    let base = DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP;
    // A job that does not let its processes break away refuses the flag: then without it.
    start(base | CREATE_BREAKAWAY_FROM_JOB).or_else(|_| start(base)).with_context(|| format!("start {}", program.display()))?;
    Ok(())
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn this_test_program_is_seen_running() {
        let me = std::fs::read_link("/proc/self/exe").unwrap();
        assert!(program_running(&me));
        assert!(!program_running(Path::new("/nowhere/portlight")));
    }

    #[test]
    fn a_build_folder_program_is_not_from_the_package() {
        assert!(!installed_from_package("portlight-agent", Path::new("/tmp/not-a-package/portlight-agent")));
    }
}
