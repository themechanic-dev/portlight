//! Portlight agent.
//!
//! Linux: a system service (root) that captures the screens from DRM/KMS, encodes them as H.264, serves them
//! over RDP/EGFX, and takes keyboard and mouse through uinput. Windows (M7): a service as SYSTEM with a helper
//! in the user's session (DXGI, SendInput), so the sign-in screen and UAC work too. Reachable only through
//! the tailnet; no permission dialog, so it works with nobody at the computer.

mod bridge;
mod busy;
mod encoder;
mod frame;
mod paste_gate;
mod server;
mod sync;
mod thumbnail;
mod update;

#[cfg(target_os = "linux")]
mod account;
#[cfg(target_os = "linux")]
mod audio;
#[cfg(target_os = "linux")]
mod capture;
#[cfg(target_os = "linux")]
mod clipboard;
#[cfg(target_os = "linux")]
mod gpu;
#[cfg(target_os = "linux")]
mod input;
#[cfg(target_os = "linux")]
mod layout;
#[cfg(target_os = "linux")]
mod linux_main;
#[cfg(target_os = "linux")]
mod memory;
#[cfg(target_os = "linux")]
mod pointer;
#[cfg(target_os = "linux")]
mod rdp;
#[cfg(target_os = "linux")]
mod turn;
#[cfg(target_os = "linux")]
mod vgpu;
#[cfg(target_os = "linux")]
mod work;

#[cfg(windows)]
mod win;

#[cfg(target_os = "linux")]
pub use linux_main::{machine_hostname, os_name};

#[cfg(target_os = "linux")]
fn main() -> anyhow::Result<()> {
    linux_main::main()
}

#[cfg(windows)]
fn main() -> anyhow::Result<()> {
    win::main()
}
