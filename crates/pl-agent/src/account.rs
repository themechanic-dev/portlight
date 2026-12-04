//! This computer's place in the tailnet, from the command line (M5; his choice of 19/11/2026: the link, plus a
//! QR code to scan with a phone, plus a command that shows them again):
//!
//!   sudo portlight-agent sign-in    the sign-in link and its QR code, or "already in your tailnet as NAME"
//!   sudo portlight-agent sign-out   this computer leaves the tailnet (the service then waits for a new sign-in)
//!
//! The service writes how it stands to STATE_DIR/status.json (see `write_status`); `sign-in` reads it. Both
//! need root: the state folder is root's alone (it holds this computer's tailnet keys).

use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};
use qrcode::QrCode;
use qrcode::render::unicode::Dense1x2;
use serde_json::{Value, json};

use pl_tailnet as tailnet;

pub const STATUS_FILE: &str = "status.json";
pub const SIGN_IN_FILE: &str = "sign-in-url";
const SERVICE: &str = "portlight-agent.service";

/// What the service tells the commands: {"state": "NeedsLogin", "url": …} or {"state": "Running", "name": …,
/// "ips": […]}, with its version (the updater waits for the new one in it). Written whole, then renamed, so a reader never sees half of it.
pub fn write_status(state_dir: &Path, status: &Value) {
    let tmp = state_dir.join(format!("{STATUS_FILE}.new"));
    if std::fs::write(&tmp, format!("{status}\n")).is_ok() {
        let _ = std::fs::rename(&tmp, state_dir.join(STATUS_FILE));
    }
}

pub fn needs_login(state_dir: &Path, name: &str, url: &str) {
    let _ = std::fs::write(state_dir.join(SIGN_IN_FILE), format!("{url}\n"));
    write_status(state_dir, &json!({ "state": "NeedsLogin", "name": name, "url": url, "version": pl_proto::VERSION }));
}

pub fn running(state_dir: &Path, name: &str, ips: &Value) {
    // Signed in: an old link would only mislead.
    let _ = std::fs::remove_file(state_dir.join(SIGN_IN_FILE));
    write_status(state_dir, &json!({ "state": "Running", "name": name, "ips": ips, "version": pl_proto::VERSION }));
}

fn read_status(state_dir: &Path) -> Option<Value> {
    serde_json::from_str(&std::fs::read_to_string(state_dir.join(STATUS_FILE)).ok()?).ok()
}

fn is_root() -> bool {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| s.lines().find_map(|l| l.strip_prefix("Uid:").map(|v| v.split_whitespace().nth(1) == Some("0"))))
        .unwrap_or(false)
}

fn need_root(what: &str) -> Result<()> {
    if !is_root() {
        bail!("run it with sudo: sudo portlight-agent {what}");
    }
    Ok(())
}

fn service_active() -> bool {
    Command::new("systemctl").args(["is-active", "--quiet", SERVICE]).status().is_ok_and(|s| s.success())
}

fn systemctl(verb: &str) -> Result<()> {
    let ok = Command::new("systemctl").args([verb, SERVICE]).status().with_context(|| format!("systemctl {verb}"))?;
    if !ok.success() {
        bail!("systemctl {verb} {SERVICE} failed");
    }
    Ok(())
}

/// The QR code of `text` for a dark terminal (light squares around dark ones, as a phone's camera wants them),
/// with its quiet zone: half blocks, two rows a line; on a Linux text console only whole blocks, two wide a module,
/// for its font has no half blocks (29/11/2026, a server's own screen: they came out as «#» and the code did not
/// scan).
pub fn qr(text: &str) -> Result<String> {
    qr_for(text, on_text_console())
}

fn qr_for(text: &str, console: bool) -> Result<String> {
    let code = QrCode::new(text.as_bytes()).map_err(|e| anyhow::anyhow!("QR code: {e}"))?;
    Ok(if console {
        code.render::<&str>().dark_color("  ").light_color("\u{2588}\u{2588}").quiet_zone(true).module_dimensions(1, 1).build()
    } else {
        code.render::<Dense1x2>().dark_color(Dense1x2::Light).light_color(Dense1x2::Dark).quiet_zone(true).build()
    })
}

/// Written to a Linux text console (a server's own screen), not to a terminal program or over SSH.
fn on_text_console() -> bool {
    let tty = std::fs::read_link("/proc/self/fd/1").map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
    let vt = tty.strip_prefix("/dev/tty").is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
    vt || std::env::var("TERM").is_ok_and(|t| t == "linux")
}

fn ips_text(ips: &Value) -> String {
    ips.as_array()
        .map(|a| a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", "))
        .unwrap_or_default()
}

fn show_sign_in(url: &str) -> Result<()> {
    println!();
    println!("Portlight agent: one step left. To add this computer to your tailnet, open this link");
    println!("on any device and sign in to Tailscale, or scan the code with your phone:");
    println!();
    println!("    {url}");
    println!();
    println!("{}", qr(url)?);
    println!("To see this again: sudo portlight-agent sign-in");
    println!();
    Ok(())
}

/// `sign-in`: how this computer stands, waiting up to `wait` for the service to know.
pub fn sign_in(state_dir: &Path, wait: Duration) -> Result<()> {
    need_root("sign-in")?;
    let until = Instant::now() + wait;
    loop {
        if !service_active() {
            bail!("the Portlight agent is not running. Start it: sudo systemctl start portlight-agent");
        }
        if let Some(st) = read_status(state_dir) {
            match st["state"].as_str() {
                Some("Running") => {
                    println!(
                        "Portlight agent: this computer is in your tailnet as {} ({}).",
                        st["name"].as_str().unwrap_or("?"),
                        ips_text(&st["ips"])
                    );
                    return Ok(());
                }
                Some("NeedsLogin") if st["url"].as_str().is_some_and(|u| !u.is_empty()) => {
                    return show_sign_in(st["url"].as_str().unwrap_or_default());
                }
                _ => {}
            }
        }
        if Instant::now() >= until {
            println!("Portlight agent: still starting. Try again in a moment: sudo portlight-agent sign-in");
            println!("(what it is doing: journalctl -u portlight-agent)");
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(300));
    }
}

/// `sign-out`: the service stops, this computer leaves the tailnet with its own keys, and the service starts
/// again, waiting for a new sign-in (or stays stopped, if it was).
pub fn sign_out(state_dir: &Path, tsnet_lib: &Path, name: &str) -> Result<()> {
    need_root("sign-out")?;
    let was_running = service_active();
    if was_running {
        systemctl("stop")?;
    }
    let result = (|| -> Result<bool> {
        let dir = state_dir.join("tailscale");
        if !dir.exists() {
            return Ok(false);
        }
        tailnet::quiet();
        let tn = tailnet::Tailnet::load(tsnet_lib)?;
        tn.start(name, &dir, false)?;
        let until = Instant::now() + Duration::from_secs(30);
        loop {
            let st = tn.status()?;
            match st["state"].as_str().unwrap_or("") {
                "Running" => {
                    let r = tn.logout()?;
                    if r["ok"] == false {
                        bail!("leaving the tailnet failed: {}", r["error"]);
                    }
                    return Ok(true);
                }
                "NeedsLogin" => return Ok(false),
                "StartFailed" => bail!("tailnet: {}", st["error"]),
                _ if Instant::now() >= until => bail!("the tailnet did not answer within 30 s; try again"),
                _ => std::thread::sleep(Duration::from_millis(300)),
            }
        }
    })();
    let _ = std::fs::remove_file(state_dir.join(STATUS_FILE));
    let _ = std::fs::remove_file(state_dir.join(SIGN_IN_FILE));
    let left = result?;
    if left {
        println!("Portlight agent: this computer has left your tailnet.");
    } else {
        println!("Portlight agent: this computer was not in a tailnet.");
    }
    if was_running {
        systemctl("start")?;
        println!("To add it again: sudo portlight-agent sign-in");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_qr_code_is_square_with_its_quiet_zone() {
        let q = qr_for("https://login.tailscale.com/a/0123456789abcdef", false).unwrap();
        let lines: Vec<&str> = q.lines().collect();
        let width = lines[0].chars().count();
        assert!(width >= 25 + 8, "a version 2+ code with 4 modules of quiet zone each side: {width}");
        assert!(lines.iter().all(|l| l.chars().count() == width));
        // Two rows a line: about half as many lines as columns.
        assert!((lines.len() as i64 - (width as i64 + 1) / 2).abs() <= 1, "{} lines, {width} wide", lines.len());
    }

    #[test]
    fn on_a_text_console_the_code_is_whole_blocks_two_wide() {
        let q = qr_for("https://login.tailscale.com/a/0123456789abcdef", true).unwrap();
        let lines: Vec<&str> = q.lines().collect();
        let width = lines[0].chars().count();
        assert!(lines.iter().all(|l| l.chars().count() == width));
        assert!(q.chars().all(|c| c == ' ' || c == '\u{2588}' || c == '\n'), "only spaces and whole blocks");
        // One row of modules a line, each module two columns: twice as many columns as lines.
        assert_eq!(width, lines.len() * 2, "{} lines, {width} wide", lines.len());
        assert!(lines.len() <= 48, "fits a server's 1024x768 console: {} lines", lines.len());
    }

    #[test]
    fn the_status_is_written_whole_and_the_link_goes_once_signed_in() {
        let dir = std::env::temp_dir().join(format!("pl-account-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        needs_login(&dir, "portlight-x", "https://login.tailscale.com/a/abc");
        assert_eq!(read_status(&dir).unwrap()["state"], "NeedsLogin");
        assert!(dir.join(SIGN_IN_FILE).exists());
        running(&dir, "portlight-x", &json!(["100.64.0.1"]));
        let st = read_status(&dir).unwrap();
        assert_eq!(st["state"], "Running");
        assert_eq!(ips_text(&st["ips"]), "100.64.0.1");
        assert!(!dir.join(SIGN_IN_FILE).exists());
        assert!(!dir.join(format!("{STATUS_FILE}.new")).exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
