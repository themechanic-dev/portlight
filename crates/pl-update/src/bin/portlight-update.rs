//! Portlight's updater for the app (his choice 21/11/2026, «Μόνες τους»): run by the system every 15 minutes (a
//! systemd timer on Linux, a scheduled task on Windows), it puts new versions in while Portlight is closed.
//!
//!   portlight-update            one round
//!   portlight-update --status   how it stands

#[cfg(any(target_os = "linux", windows))]
fn main() -> anyhow::Result<()> {
    match std::env::args().nth(1).as_deref() {
        Some("--status") => {
            print!("{}", std::fs::read_to_string(pl_update::app::state_file()).unwrap_or_else(|_| "no state yet\n".into()));
            Ok(())
        }
        Some("--version") => {
            println!("portlight-update {}", pl_update::VERSION);
            Ok(())
        }
        None | Some("--round") => pl_update::app::run_once(),
        Some(other) => anyhow::bail!("unknown option {other}: portlight-update [--status]"),
    }
}

#[cfg(not(any(target_os = "linux", windows)))]
fn main() {
    eprintln!("portlight-update is for Linux and Windows");
}
