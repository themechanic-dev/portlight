//! Small Windows things the agent needs: the system's name, logs, the console session, starting the helper
//! there as SYSTEM, a folder only SYSTEM and Administrators may open.

use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt as _;
use std::path::Path;

use anyhow::{Context as _, Result, bail};
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::Security::{
    DuplicateTokenEx, SecurityImpersonation, SetTokenInformation, TOKEN_ACCESS_MASK, TOKEN_ADJUST_DEFAULT,
    TOKEN_ADJUST_SESSIONID, TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE, TOKEN_QUERY, TokenPrimary, TokenSessionId,
};
use windows::Win32::System::Console::{STD_ERROR_HANDLE, STD_OUTPUT_HANDLE, SetStdHandle};
use windows::Win32::System::Registry::{HKEY_LOCAL_MACHINE, REG_DWORD, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegGetValueW, RegSetKeyValueW};
use windows::Win32::System::RemoteDesktop::WTSGetActiveConsoleSessionId;
use windows::Win32::System::Threading::{
    CREATE_NO_WINDOW, CREATE_UNICODE_ENVIRONMENT, CreateProcessAsUserW, GetCurrentProcess, OpenProcessToken,
    PROCESS_INFORMATION, STARTUPINFOW, TerminateProcess, WaitForSingleObject,
};
use windows::core::{PCWSTR, PWSTR};

pub fn wide(s: &str) -> Vec<u16> {
    std::ffi::OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

fn reg_string(key: &str, value: &str) -> Option<String> {
    let (k, v) = (wide(key), wide(value));
    let mut buf = vec![0u16; 256];
    let mut len = (buf.len() * 2) as u32;
    // SAFETY: the buffer and its length in bytes are given; the key and value names are NUL-terminated.
    let r = unsafe {
        RegGetValueW(HKEY_LOCAL_MACHINE, PCWSTR(k.as_ptr()), PCWSTR(v.as_ptr()), RRF_RT_REG_SZ, None,
                     Some(buf.as_mut_ptr().cast::<c_void>()), Some(&mut len))
    };
    if r.0 != 0 {
        return None;
    }
    let n = (len as usize / 2).saturating_sub(1);
    Some(String::from_utf16_lossy(&buf[..n.min(buf.len())]))
}

/// This computer's whole name (its DNS host name). COMPUTERNAME keeps only the first 15 characters (the
/// NetBIOS name): "WORKSHOP-LAPTOP1" came out as "WORKSHOP-LAPTOP" (measured 20/11/2026 on VM 304).
pub fn dns_hostname() -> Option<String> {
    use windows::Win32::System::SystemInformation::{ComputerNamePhysicalDnsHostname, GetComputerNameExW};
    let mut size = 0u32;
    // SAFETY: the first call only asks for the size (with the NUL), failing with ERROR_MORE_DATA.
    let _ = unsafe { GetComputerNameExW(ComputerNamePhysicalDnsHostname, None, &mut size) };
    if size == 0 {
        return None;
    }
    let mut buf = vec![0u16; size as usize];
    // SAFETY: `buf` holds `size` characters; on success `size` becomes the name's length (without the NUL).
    unsafe { GetComputerNameExW(ComputerNamePhysicalDnsHostname, Some(PWSTR(buf.as_mut_ptr())), &mut size) }.ok()?;
    let name = String::from_utf16_lossy(&buf[..(size as usize).min(buf.len())]);
    (!name.is_empty()).then_some(name)
}

/// "Windows 11 Pro 25H2". The registry still says "Windows 10" on Windows 11: the build number tells.
pub fn os_name() -> Option<String> {
    const KEY: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";
    let mut name = reg_string(KEY, "ProductName")?;
    let build: u32 = reg_string(KEY, "CurrentBuildNumber").and_then(|b| b.parse().ok()).unwrap_or(0);
    if build >= 22000 {
        name = name.replace("Windows 10", "Windows 11");
    }
    if let Some(v) = reg_string(KEY, "DisplayVersion") {
        name = format!("{name} {v}");
    }
    Some(name)
}

/// From now on, this program's error output (and standard output) goes to `file`: a service has no console.
/// The file starts again when it has grown past 5 MB.
pub fn log_to(file: &Path) -> Result<()> {
    use std::os::windows::io::IntoRawHandle as _;
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let big = std::fs::metadata(file).map(|m| m.len() > 5 << 20).unwrap_or(false);
    let f = std::fs::OpenOptions::new().create(true).append(!big).write(true).truncate(big).open(file)
        .with_context(|| format!("{}", file.display()))?;
    let h = HANDLE(f.into_raw_handle());
    // SAFETY: the handle stays open for the program's life (it was taken out of the File).
    unsafe {
        SetStdHandle(STD_ERROR_HANDLE, h)?;
        SetStdHandle(STD_OUTPUT_HANDLE, h)?;
    }
    Ok(())
}

/// The session on the computer's own screen and keyboard (u32::MAX when there is none, for a moment while
/// sessions change).
pub fn console_session() -> u32 {
    // SAFETY: no arguments.
    unsafe { WTSGetActiveConsoleSessionId() }
}

/// A process started by `spawn_in_session`.
pub struct Child {
    process: HANDLE,
    pub pid: u32,
}

// SAFETY: a process handle may be used from any thread.
unsafe impl Send for Child {}

impl Child {
    pub fn running(&self) -> bool {
        // SAFETY: our own process handle.
        unsafe { WaitForSingleObject(self.process, 0) == WAIT_TIMEOUT }
    }

    pub fn wait(&self, ms: u32) -> bool {
        // SAFETY: our own process handle.
        unsafe { WaitForSingleObject(self.process, ms) == WAIT_OBJECT_0 }
    }

    pub fn kill(&self) {
        // SAFETY: our own process handle.
        unsafe {
            let _ = TerminateProcess(self.process, 1);
        }
    }
}

impl Drop for Child {
    fn drop(&mut self) {
        // SAFETY: closed once.
        unsafe {
            let _ = CloseHandle(self.process);
        }
    }
}

/// Start `command_line` as SYSTEM (this service's own identity) inside `session`, on its interactive window
/// station: the RustDesk/AnyDesk pattern, which phase 0 measured (test 5, 18/11/2026).
pub fn spawn_in_session(session: u32, command_line: &str, dir: &Path) -> Result<Child> {
    // SAFETY: Win32 calls with handles we own and close; strings are NUL-terminated and outlive the calls.
    unsafe {
        let mut token = HANDLE::default();
        let access = TOKEN_ACCESS_MASK(
            TOKEN_ASSIGN_PRIMARY.0 | TOKEN_DUPLICATE.0 | TOKEN_QUERY.0 | TOKEN_ADJUST_DEFAULT.0 | TOKEN_ADJUST_SESSIONID.0,
        );
        OpenProcessToken(GetCurrentProcess(), access, &mut token).context("OpenProcessToken")?;
        let mut dup = HANDLE::default();
        let r = DuplicateTokenEx(token, TOKEN_ACCESS_MASK(0x0200_0000), None, SecurityImpersonation, TokenPrimary, &mut dup);
        let _ = CloseHandle(token);
        r.context("DuplicateTokenEx")?;
        let set = SetTokenInformation(dup, TokenSessionId, (&session as *const u32).cast::<c_void>(), 4);
        if let Err(e) = set {
            let _ = CloseHandle(dup);
            bail!("SetTokenInformation(session {session}): {e}");
        }
        let mut desktop = wide(r"winsta0\default");
        let si = STARTUPINFOW {
            cb: std::mem::size_of::<STARTUPINFOW>() as u32,
            lpDesktop: PWSTR(desktop.as_mut_ptr()),
            ..Default::default()
        };
        let mut cmd = wide(command_line);
        let cwd = wide(&dir.display().to_string());
        let mut pi = PROCESS_INFORMATION::default();
        let r = CreateProcessAsUserW(Some(dup), PCWSTR::null(), Some(PWSTR(cmd.as_mut_ptr())), None, None, false,
                                     CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT, None, PCWSTR(cwd.as_ptr()), &si, &mut pi);
        let _ = CloseHandle(dup);
        r.context("CreateProcessAsUserW")?;
        let _ = CloseHandle(pi.hThread);
        Ok(Child { process: pi.hProcess, pid: pi.dwProcessId })
    }
}

/// `dir` made, and opened only to SYSTEM and Administrators (ProgramData lets every user read by default:
/// the tailnet's keys live here).
pub fn private_dir(dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    let out = std::process::Command::new("icacls")
        .arg(dir)
        .args(["/inheritance:r", "/grant:r", "*S-1-5-18:(OI)(CI)F", "/grant:r", "*S-1-5-32-544:(OI)(CI)F"])
        .output()
        .context("icacls")?;
    if !out.status.success() {
        bail!("icacls {}: {}", dir.display(), String::from_utf8_lossy(&out.stdout));
    }
    Ok(())
}

// --- Ctrl+Alt+Del ---------------------------------------------------------------------------------------

/// The event the helper sets to ask the service for Ctrl+Alt+Del (only a service may send it).
pub const SAS_EVENT: &str = r"Global\PortlightAgentSAS";

const POLICIES: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System";

/// Windows sends a software Ctrl+Alt+Del only when its policy allows it: "Services" (1) at least. Set when
/// it says none (0, or missing); a stricter or wider choice the owner made is kept.
pub fn allow_software_sas() {
    let (k, v) = (wide(POLICIES), wide("SoftwareSASGeneration"));
    let mut now = 0u32;
    let mut len = 4u32;
    // SAFETY: a DWORD and its size; NUL-terminated names.
    let r = unsafe {
        RegGetValueW(HKEY_LOCAL_MACHINE, PCWSTR(k.as_ptr()), PCWSTR(v.as_ptr()), RRF_RT_REG_DWORD, None,
                     Some((&mut now as *mut u32).cast::<c_void>()), Some(&mut len))
    };
    if r.0 == 0 && now != 0 {
        return;
    }
    let one = 1u32;
    // SAFETY: as above.
    let w = unsafe {
        RegSetKeyValueW(HKEY_LOCAL_MACHINE, PCWSTR(k.as_ptr()), PCWSTR(v.as_ptr()), REG_DWORD.0,
                        Some((&one as *const u32).cast::<c_void>()), 4)
    };
    eprintln!("[service] software Ctrl+Alt+Del allowed for services: {}", if w.0 == 0 { "ok" } else { "failed" });
}

/// Ctrl+Alt+Del (sas.dll's SendSAS): from the service.
pub fn send_sas() {
    type SendSas = unsafe extern "system" fn(as_user: i32);
    // SAFETY: sas.dll's SendSAS(BOOL), loaded and called once.
    unsafe {
        match libloading::Library::new("sas.dll") {
            Ok(lib) => match lib.get::<SendSas>(b"SendSAS") {
                Ok(f) => {
                    f(0);
                    eprintln!("[service] Ctrl+Alt+Del sent");
                }
                Err(e) => eprintln!("[service] SendSAS: {e}"),
            },
            Err(e) => eprintln!("[service] sas.dll: {e}"),
        }
    }
}

/// The service's side: Ctrl+Alt+Del whenever the helper sets the event.
pub fn serve_sas() -> Result<()> {
    use windows::Win32::System::Threading::{CreateEventW, INFINITE};
    let name = wide(SAS_EVENT);
    // SAFETY: a named auto-reset event, kept open for the service's life.
    let event = unsafe { CreateEventW(None, false, false, PCWSTR(name.as_ptr())) }.context("CreateEventW")?;
    let raw = event.0 as isize;
    std::thread::Builder::new().name("sas".into()).spawn(move || loop {
        // SAFETY: the event handle stays open (never closed).
        if unsafe { WaitForSingleObject(HANDLE(raw as *mut c_void), INFINITE) } == WAIT_OBJECT_0 {
            send_sas();
        } else {
            std::thread::sleep(std::time::Duration::from_secs(1));
        }
    })?;
    Ok(())
}

/// The helper's side: ask the service for Ctrl+Alt+Del.
pub fn ask_for_sas() -> bool {
    use windows::Win32::System::Threading::{EVENT_MODIFY_STATE, OpenEventW, SetEvent};
    let name = wide(SAS_EVENT);
    // SAFETY: open, set and close a named event.
    unsafe {
        match OpenEventW(EVENT_MODIFY_STATE, false, PCWSTR(name.as_ptr())) {
            Ok(h) => {
                let ok = SetEvent(h).is_ok();
                let _ = CloseHandle(h);
                ok
            }
            Err(e) => {
                eprintln!("[input] the service's Ctrl+Alt+Del: {e}");
                false
            }
        }
    }
}
