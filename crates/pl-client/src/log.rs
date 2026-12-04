//! The app's log file (03/12/2026, his words: «Log, αρχείο log. Γιατί δεν υπάρχει;»).
//!
//! Everything the app, its core and the tailnet library write to the error output and the standard output goes,
//! a line at a time with the time in front, into `<the app's data>/logs/portlight.log`. Past 5 MB the file starts
//! again; the one before is kept as `portlight.log.1`.
//!
//! Before it, the app's output went wherever its starter had pointed it: nowhere from a menu, and from a terminal
//! that had closed into a pipe that nobody read. There a line of the core failed, `eprintln!` panicked, and the
//! connection's thread died without a word: the tab said "Connecting…" forever (03/12/2026, desktop → VM 100).
//! So the core writes with [`log!`](crate::log!), which never panics, and the output is a pipe of our own that is
//! always read.

use std::fs::{File, OpenOptions};
use std::io::{BufRead as _, BufReader, Write as _};
use std::path::{Path, PathBuf};

/// The file starts again past this size.
pub const LIMIT: u64 = 5 << 20;

/// A line for the log: like `eprintln!`, but a failed write (no reader, disk full) is let go, never a panic.
#[macro_export]
macro_rules! log {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stderr(), $($arg)*);
    }};
}

/// Send this process's error output and standard output into `dir/portlight.log` from now on. Returns the file.
/// Started once; a second call gives the same file.
pub fn start(dir: &Path) -> std::io::Result<PathBuf> {
    static STARTED: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    if let Some(file) = STARTED.get() {
        return Ok(file.clone());
    }
    std::fs::create_dir_all(dir)?;
    let file = dir.join("portlight.log");
    let out = open(&file)?;
    let (reader, terminal) = redirect()?;
    let path = file.clone();
    std::thread::Builder::new().name("pl-log".to_owned()).spawn(move || copy(reader, out, &path, terminal))?;
    let _ = STARTED.set(file.clone());
    log!("---- Portlight started: core {}, process {}", env!("CARGO_PKG_VERSION"), std::process::id());
    Ok(file)
}

/// The log file, appended to; one past the limit is moved aside first.
fn open(file: &Path) -> std::io::Result<File> {
    if std::fs::metadata(file).map(|m| m.len() >= LIMIT).unwrap_or(false) {
        let _ = std::fs::rename(file, old(file));
    }
    OpenOptions::new().create(true).append(true).open(file)
}

fn old(file: &Path) -> PathBuf {
    let mut name = file.as_os_str().to_owned();
    name.push(".1");
    PathBuf::from(name)
}

/// Each line from `from` into the file, with the time; `terminal` gets the lines as they came (a terminal the app
/// was started from). Never stops reading while the program runs: a full pipe would stop every writer.
pub(crate) fn copy(from: impl std::io::Read, mut to: File, path: &Path, mut terminal: Option<File>) {
    let mut lines = BufReader::new(from);
    let mut written = to.metadata().map(|m| m.len()).unwrap_or(0);
    let mut buf = Vec::new();
    loop {
        buf.clear();
        match lines.read_until(b'\n', &mut buf) {
            Ok(0) => return,
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return,
        }
        if let Some(t) = terminal.as_mut()
            && t.write_all(&buf).is_err()
        {
            terminal = None;
        }
        let text = String::from_utf8_lossy(&buf);
        // Control characters out (a NUL in one of tsnet's lines, «[v\0JSON]», made grep take the whole file for
        // a binary one, 03/12/2026, VM 301); a tab stays.
        let text: String = text.trim_end_matches(['\r', '\n']).chars()
            .map(|c| if c.is_control() && c != '\t' { ' ' } else { c })
            .collect();
        let text = text.as_str();
        // The tailnet library writes empty lines between its own.
        if text.trim().is_empty() {
            continue;
        }
        let line = format!("{} {text}\n", stamp(std::time::SystemTime::now()));
        if written + line.len() as u64 > LIMIT
            && let Ok(fresh) = open_again(path)
        {
            to = fresh;
            written = 0;
        }
        if to.write_all(line.as_bytes()).is_ok() {
            written += line.len() as u64;
        }
    }
}

fn open_again(path: &Path) -> std::io::Result<File> {
    let _ = std::fs::rename(path, old(path));
    OpenOptions::new().create(true).append(true).open(path)
}

/// "2026-12-03 16:04:33.123Z": the time in UTC, to the millisecond.
pub(crate) fn stamp(t: std::time::SystemTime) -> String {
    let d = t.duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    let secs = d.as_secs();
    let (days, rest) = ((secs / 86_400) as i64, secs % 86_400);
    // Days to a date (Howard Hinnant's civil_from_days).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02}.{:03}Z", rest / 3600, rest / 60 % 60, rest % 60,
            d.subsec_millis())
}

/// Our own pipe in place of the error and standard output; its reading end, and the terminal the app was started
/// from, if it was.
#[cfg(unix)]
fn redirect() -> std::io::Result<(File, Option<File>)> {
    use std::os::fd::FromRawFd as _;
    let mut fds = [0; 2];
    // SAFETY: a two-int array, as pipe2 wants.
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: fd 2 is the process's own; dup gives a new descriptor we own.
    let terminal = unsafe {
        if libc::isatty(2) == 1 {
            let t = libc::fcntl(2, libc::F_DUPFD_CLOEXEC, 3);
            (t >= 0).then(|| File::from_raw_fd(t))
        } else {
            None
        }
    };
    for fd in [1, 2] {
        // SAFETY: our pipe's writing end over the process's standard descriptors (dup2 leaves them inheritable,
        // as they were).
        if unsafe { libc::dup2(fds[1], fd) } < 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    // SAFETY: fds[1] lives on as 1 and 2; fds[0] is ours from here.
    unsafe {
        libc::close(fds[1]);
        Ok((File::from_raw_fd(fds[0]), terminal))
    }
}

/// Windows: the standard handles become our pipe (Rust's own output and libraries loaded after this, such as the
/// tailnet library, use them; a window app has none otherwise).
#[cfg(windows)]
fn redirect() -> std::io::Result<(File, Option<File>)> {
    use std::os::windows::io::FromRawHandle as _;
    use windows_sys::Win32::System::Console::{STD_ERROR_HANDLE, STD_OUTPUT_HANDLE, SetStdHandle};
    use windows_sys::Win32::System::Pipes::CreatePipe;
    let mut read = std::ptr::null_mut();
    let mut write = std::ptr::null_mut();
    // SAFETY: out-pointers to two handles; no security attributes (not inherited by children).
    if unsafe { CreatePipe(&mut read, &mut write, std::ptr::null(), 0) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: our pipe's writing end, kept open for the program's life.
    unsafe {
        if SetStdHandle(STD_ERROR_HANDLE, write) == 0 || SetStdHandle(STD_OUTPUT_HANDLE, write) == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok((File::from_raw_handle(read), None))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_time_is_written_as_a_date() {
        let t = std::time::UNIX_EPOCH + std::time::Duration::from_millis(1_796_309_073_123);
        assert_eq!(stamp(t), "2026-12-03 14:44:33.123Z");
        assert_eq!(stamp(std::time::UNIX_EPOCH), "1970-01-01 00:00:00.000Z");
        // A leap day.
        let leap = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_709_164_800);
        assert_eq!(stamp(leap), "2024-02-29 00:00:00.000Z");
    }

    #[test]
    fn lines_get_the_time_and_empty_ones_are_left_out() {
        let dir = std::env::temp_dir().join(format!("pl-log-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("portlight.log");
        let out = open(&path).unwrap();
        copy(&b"pltsnet: one\n\n   \r\n[session] connected in 812 ms\r\nlast without an end"[..], out, &path, None);
        let text = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 3, "{text}");
        assert!(lines[0].ends_with("Z pltsnet: one"), "{}", lines[0]);
        assert!(lines[1].ends_with("Z [session] connected in 812 ms"), "{}", lines[1]);
        assert!(lines[2].ends_with("Z last without an end"));
        assert_eq!(lines[0].len(), "2026-12-03 16:04:33.123Z pltsnet: one".len());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn control_characters_do_not_reach_the_file() {
        let dir = std::env::temp_dir().join(format!("pl-log-ctl-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("portlight.log");
        let out = open(&path).unwrap();
        copy(&b"pltsnet: [v\0JSON]1{\"Hostinfo\":1}\tend\x1b[0m\n"[..], out, &path, None);
        let bytes = std::fs::read(&path).unwrap();
        assert!(!bytes.iter().any(|&b| b < 0x20 && b != b'\t' && b != b'\n'), "{bytes:?}");
        assert!(String::from_utf8(bytes).unwrap().contains("[v JSON]1{\"Hostinfo\":1}\tend [0m"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_full_file_starts_again_and_keeps_the_one_before() {
        let dir = std::env::temp_dir().join(format!("pl-log-rotate-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("portlight.log");
        std::fs::write(&path, vec![b'x'; LIMIT as usize - 10]).unwrap();
        // At the start: under the limit, appended to.
        let out = open(&path).unwrap();
        copy(&b"a line that does not fit any more\n"[..], out, &path, None);
        let before = std::fs::read(old(&path)).unwrap();
        assert_eq!(before.len(), LIMIT as usize - 10, "the full file is kept whole as .1");
        let now = std::fs::read_to_string(&path).unwrap();
        assert!(now.ends_with("a line that does not fit any more\n") && now.lines().count() == 1, "{now}");
        // At the start again, a file at the limit is moved aside before anything is written.
        std::fs::write(&path, vec![b'y'; LIMIT as usize]).unwrap();
        drop(open(&path).unwrap());
        assert_eq!(std::fs::metadata(&path).unwrap().len(), 0);
        assert_eq!(std::fs::read(old(&path)).unwrap()[0], b'y');
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
