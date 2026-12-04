//! Windows: the private named pipe between `portlight-mcp` and the app (M8, 20/11/2026), in place of the
//! Unix socket of Linux: one line asked, one line answered, as there.
//!
//! Only this user may open it (the pipe's own access list names their account alone), only from this
//! computer, and only one app may serve it (the first instance). The bridge also checks that the app at the
//! other end runs as the same user, so another account cannot stand in for Portlight by taking the name
//! first.

use std::ffi::c_void;
use std::fs::File;
use std::io::{BufRead as _, BufReader, Write as _};
use std::os::windows::ffi::OsStrExt as _;
use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, GetLastError, HANDLE, INVALID_HANDLE_VALUE, LocalFree,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{
    EqualSid, GetTokenInformation, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER, TokenUser,
};
use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeServerProcessId, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
    PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT, WaitNamedPipeW,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
};

const BUFFER: u32 = 64 * 1024;

/// The pipe's name: one per Windows account (its name in it, for people reading a list of pipes).
pub fn name() -> PathBuf {
    let user: String = std::env::var("USERNAME")
        .unwrap_or_default()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c.to_ascii_lowercase() } else { '_' })
        .collect();
    PathBuf::from(format!(r"\\.\pipe\portlight-claude-{user}"))
}

fn wide(p: &Path) -> Vec<u16> {
    p.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
}

/// A handle closed when dropped.
struct Owned(HANDLE);

impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: a handle this module opened and owns.
        unsafe { CloseHandle(self.0) };
    }
}

/// The user of a process's token, as SID bytes.
fn token_user(process: HANDLE) -> Result<Vec<u8>> {
    let mut token: HANDLE = std::ptr::null_mut();
    // SAFETY: plain call; the token handle is closed by `Owned`.
    if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) } == 0 {
        bail!("the process's token: {}", std::io::Error::last_os_error());
    }
    let token = Owned(token);
    let mut size = 0u32;
    // SAFETY: first call only asks for the size.
    unsafe { GetTokenInformation(token.0, TokenUser, std::ptr::null_mut(), 0, &mut size) };
    let mut buf = vec![0u8; size as usize];
    // SAFETY: `buf` holds `size` bytes.
    if unsafe { GetTokenInformation(token.0, TokenUser, buf.as_mut_ptr().cast(), size, &mut size) } == 0 {
        bail!("the token's user: {}", std::io::Error::last_os_error());
    }
    Ok(buf)
}

/// The SID inside a TOKEN_USER buffer from `token_user`.
fn sid_of(token_user: &[u8]) -> *mut c_void {
    // SAFETY: the buffer was filled by GetTokenInformation(TokenUser); the SID points inside it.
    unsafe { (*token_user.as_ptr().cast::<TOKEN_USER>()).User.Sid }
}

/// Security attributes that let only this process's user open the pipe.
struct ThisUserOnly {
    descriptor: PSECURITY_DESCRIPTOR,
}

// SAFETY: the descriptor is read only, by the threads that create pipe instances.
unsafe impl Send for ThisUserOnly {}

impl ThisUserOnly {
    fn new() -> Result<Self> {
        // SAFETY: our own process handle (a pseudo handle, nothing to close).
        let me = token_user(unsafe { GetCurrentProcess() })?;
        let mut text: *mut u16 = std::ptr::null_mut();
        // SAFETY: the SID is valid while `me` lives; the string is freed below.
        if unsafe { ConvertSidToStringSidW(sid_of(&me), &mut text) } == 0 {
            bail!("this user's SID: {}", std::io::Error::last_os_error());
        }
        // SAFETY: a NUL-terminated string from Windows.
        let sid = unsafe {
            let len = (0..).take_while(|&i| *text.add(i) != 0).count();
            String::from_utf16_lossy(std::slice::from_raw_parts(text, len))
        };
        // SAFETY: allocated by ConvertSidToStringSidW.
        unsafe { LocalFree(text.cast()) };
        // Protected (no inherited entries), full access for this user alone.
        let sddl: Vec<u16> = format!("D:P(A;;GA;;;{sid})").encode_utf16().chain(std::iter::once(0)).collect();
        let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        // SAFETY: plain call; the descriptor is freed in Drop.
        if unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl.as_ptr(), SDDL_REVISION_1, &mut descriptor, std::ptr::null_mut())
        } == 0
        {
            bail!("the pipe's access list: {}", std::io::Error::last_os_error());
        }
        Ok(Self { descriptor })
    }

    fn attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.descriptor,
            bInheritHandle: 0,
        }
    }
}

impl Drop for ThisUserOnly {
    fn drop(&mut self) {
        // SAFETY: allocated by ConvertStringSecurityDescriptorToSecurityDescriptorW.
        unsafe { LocalFree(self.descriptor.cast()) };
    }
}

fn instance(name: &[u16], security: &ThisUserOnly, first: bool) -> std::io::Result<HANDLE> {
    let attributes = security.attributes();
    let open_mode = PIPE_ACCESS_DUPLEX | if first { FILE_FLAG_FIRST_PIPE_INSTANCE } else { 0 };
    // SAFETY: plain call with a NUL-terminated name and valid attributes.
    let h = unsafe {
        CreateNamedPipeW(
            name.as_ptr(),
            open_mode,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            PIPE_UNLIMITED_INSTANCES,
            BUFFER,
            BUFFER,
            0,
            &attributes,
        )
    };
    if h == INVALID_HANDLE_VALUE { Err(std::io::Error::last_os_error()) } else { Ok(h) }
}

/// Serve the pipe: each connection on a thread of its own, one line in and `answer`'s line out.
pub fn serve(path: &Path, answer: Arc<dyn Fn(&str) -> String + Send + Sync>) -> Result<()> {
    let name = wide(path);
    let security = ThisUserOnly::new()?;
    let first = instance(&name, &security, true)
        .with_context(|| format!("another Portlight answers Claude already ({})", path.display()))?;
    // A handle is a plain number to Windows: it goes to the listening thread as one.
    let first = first as usize;
    std::thread::Builder::new().name("claude".into()).spawn(move || {
        let mut next = Some(first as HANDLE);
        loop {
            let h = match next.take() {
                Some(h) => h,
                None => match instance(&name, &security, false) {
                    Ok(h) => h,
                    Err(e) => {
                        log!("[claude] pipe: {e}");
                        std::thread::sleep(Duration::from_secs(1));
                        continue;
                    }
                },
            };
            // SAFETY: a pipe handle of ours; blocks until a client comes.
            let connected = unsafe { ConnectNamedPipe(h, std::ptr::null_mut()) } != 0
                || unsafe { GetLastError() } == ERROR_PIPE_CONNECTED;
            if !connected {
                // SAFETY: ours, not used again.
                unsafe { CloseHandle(h) };
                continue;
            }
            // SAFETY: the handle is ours; the File owns and closes it.
            let conn = unsafe { File::from_raw_handle(h) };
            let answer = Arc::clone(&answer);
            let _ = std::thread::Builder::new().name("claude-request".into()).spawn(move || {
                let mut line = String::new();
                let Ok(read_half) = conn.try_clone() else { return };
                if BufReader::new(read_half).read_line(&mut line).unwrap_or(0) == 0 {
                    return;
                }
                let mut conn = conn;
                let _ = writeln!(conn, "{}", answer(&line));
                let _ = conn.flush();
            });
        }
    })?;
    Ok(())
}

/// The bridge's end: open the pipe (waiting a little while it is busy), check that the app at the other end
/// runs as this same user, send one line, read one line back.
pub fn ask(path: &Path, line: &str, timeout: Duration) -> std::io::Result<String> {
    let name = wide(path);
    let started = Instant::now();
    let conn = loop {
        match std::fs::OpenOptions::new().read(true).write(true).open(path) {
            Ok(f) => break f,
            Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) && started.elapsed() < Duration::from_secs(5) => {
                // SAFETY: plain call with a NUL-terminated name.
                unsafe { WaitNamedPipeW(name.as_ptr(), 1000) };
            }
            Err(e) => return Err(e),
        }
    };
    same_user_serves(&conn).map_err(|e| std::io::Error::new(std::io::ErrorKind::PermissionDenied, e.to_string()))?;
    let mut writer = conn.try_clone()?;
    writer.write_all(line.as_bytes())?;
    writer.write_all(b"\n")?;
    writer.flush()?;
    // Reads block: the answer comes on a thread, and the bridge waits for it at most `timeout`.
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut answer = String::new();
        let r = BufReader::new(conn).read_line(&mut answer).map(|_| answer);
        let _ = tx.send(r);
    });
    rx.recv_timeout(timeout)
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "no answer in time"))?
}

fn same_user_serves(conn: &File) -> Result<()> {
    let mut pid = 0u32;
    // SAFETY: a pipe handle of ours.
    if unsafe { GetNamedPipeServerProcessId(conn.as_raw_handle(), &mut pid) } == 0 {
        bail!("who serves the pipe: {}", std::io::Error::last_os_error());
    }
    // SAFETY: plain call; the handle is closed by `Owned`.
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if process.is_null() {
        bail!("the app's process: {}", std::io::Error::last_os_error());
    }
    let process = Owned(process);
    let theirs = token_user(process.0)?;
    // SAFETY: our own process handle (a pseudo handle).
    let mine = token_user(unsafe { GetCurrentProcess() })?;
    // SAFETY: both SIDs are valid while the buffers live.
    if unsafe { EqualSid(sid_of(&theirs), sid_of(&mine)) } == 0 {
        bail!("the program at the other end of Portlight's pipe runs as another user");
    }
    Ok(())
}
