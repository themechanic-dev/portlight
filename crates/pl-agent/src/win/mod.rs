//! The agent on Windows (M7, 19/11/2026).
//!
//! The same model the first measurement proved (phase 0, test 5): a service as SYSTEM in session 0, and a
//! helper it starts as SYSTEM inside the console session. Only there can a program see and drive the
//! secure desktop (UAC, the lock and sign-in screens) as well as the user's own, with no permission dialog.
//!
//! - The service (`service`): the tailnet, the "who are you" answer, Claude's work port, the computer's
//!   sound (`audio`), and the helper,
//!   started again in each new console session (sign-in, sign-out, a user switch).
//! - The helper (`session`): the RDP server with the screens (DXGI Desktop Duplication → H.264), keys and
//!   mouse (SendInput) and the clipboard, following the input desktop as it changes.
//!
//!   portlight-agent.exe install | uninstall      the service (the installer's job; for tests)
//!   portlight-agent.exe sign-in | sign-out       the link that adds this computer to your tailnet
//!   portlight-agent.exe run                      the service's work in this console (tests)

mod audio;
mod capture;
mod clipboard;
mod input;
mod service;
mod session;
mod sys;
mod work;

use std::path::PathBuf;

use anyhow::{Result, bail};

/// The Windows service's name.
pub const SERVICE: &str = "PortlightAgent";

/// The helper's RDP server, on 127.0.0.1 only (the service forwards the tailnet's port 3389 to it).
pub const HELPER_RDP_PORT: u16 = 47389;

/// The agent's own folder for its state: the tailnet's keys, the TLS identity, logs (SYSTEM and
/// Administrators only).
pub fn state_dir() -> PathBuf {
    let base = std::env::var_os("ProgramData").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
    base.join("Portlight").join("agent")
}

/// The tailnet library, next to the program.
pub fn tsnet_lib() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(|d| d.join("pltsnet.dll")))
        .unwrap_or_else(|| PathBuf::from("pltsnet.dll"))
}

/// This computer's name, lower case: its whole DNS host name, else COMPUTERNAME (cut at 15 characters).
pub fn machine_hostname() -> String {
    sys::dns_hostname()
        .or_else(|| std::env::var("COMPUTERNAME").ok())
        .map(|s| s.to_lowercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "computer".into())
}

/// "Windows 11 Pro 25H2" from the registry, else "Windows".
pub fn os_name() -> String {
    sys::os_name().unwrap_or_else(|| "Windows".to_owned())
}

pub fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("--service") => service::dispatch(),
        Some("--session") => session::main(&args[1..]),
        Some("--thumbnail") => session::thumbnail_main(&args[1..]),
        Some("--apply-update") => crate::update::apply_main(&args[1..]),
        Some("run") => service::run_in_console(),
        Some("install") => service::install(),
        Some("uninstall") => service::uninstall(),
        Some("sign-in") => service::sign_in(),
        Some("sign-out") => service::sign_out(),
        Some("--version") => {
            println!("portlight-agent {}", pl_proto::VERSION);
            Ok(())
        }
        Some(other) => bail!("unknown command {other}: install, uninstall, sign-in, sign-out, run"),
        None => {
            println!("portlight-agent {}: install | uninstall | sign-in | sign-out | run", pl_proto::VERSION);
            Ok(())
        }
    }
}
