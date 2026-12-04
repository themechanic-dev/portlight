//! TESTS ONLY: the app core without the app. Connects to an agent, decodes every screen as the app would,
//! moves the mouse if asked, prints what it measures every 5 seconds, and at the end writes each screen's
//! picture (and the whole desktop) as PNG.
//!
//!   pl-view --tcp ADDRESS:PORT | --tailnet HOST:PORT [--tsnet-lib FILE] [--state-dir DIR] [--hostname NAME]
//!           [--seconds N] [--png-dir DIR] [--moves "x,y;x,y"] [--mic-at S] [--mute-at S]
//!   The computer's sound plays here (this device's default output); --mic-at turns this device's
//!   microphone on after S seconds, --mute-at mutes the sound after S seconds.
//!   pl-view --leave --tsnet-lib FILE --state-dir DIR    (take a test device out of the tailnet)
//!   pl-view --console AGENT_HOST '{"kind":"proxmox","server":…,"node":…,"guest":"qemu","vmid":N}' …
//!   A console the agent at AGENT_HOST bridges to (M11), through the tailnet.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};
use pl_client::session::{Options, Session, Target};
use pl_client::{input, yuv};

struct Args {
    target: Target,
    tsnet_lib: PathBuf,
    state_dir: PathBuf,
    hostname: String,
    seconds: u64,
    png_dir: Option<PathBuf>,
    moves: Vec<(u16, u16)>,
    leave: bool,
    mic_at: Option<f64>,
    mute_at: Option<f64>,
}

fn parse() -> Result<Args> {
    let mut target = None;
    let mut a = Args {
        target: Target::Tcp(String::new()),
        tsnet_lib: PathBuf::from("libpltsnet.so"),
        state_dir: PathBuf::from("pl-view-state"),
        hostname: "portlight-view-test".into(),
        seconds: 20,
        png_dir: None,
        moves: Vec::new(),
        leave: false,
        mic_at: None,
        mute_at: None,
    };
    let mut it = std::env::args().skip(1);
    while let Some(k) = it.next() {
        if k == "--leave" {
            target = Some(Target::Tailnet(String::new()));
            a.leave = true;
            continue;
        }
        let v = it.next().with_context(|| format!("missing value for {k}"))?;
        match k.as_str() {
            "--tcp" => target = Some(Target::Tcp(v)),
            "--tailnet" => target = Some(Target::Tailnet(v)),
            "--console" => {
                let json = it.next().context("--console AGENT_HOST TARGET_JSON")?;
                target = Some(Target::Console { agent: v, target: serde_json::from_str(&json).context("the console target")? });
            }
            "--tsnet-lib" => a.tsnet_lib = v.into(),
            "--state-dir" => a.state_dir = v.into(),
            "--hostname" => a.hostname = v,
            "--seconds" => a.seconds = v.parse()?,
            "--png-dir" => a.png_dir = Some(v.into()),
            "--mic-at" => a.mic_at = Some(v.parse()?),
            "--mute-at" => a.mute_at = Some(v.parse()?),
            "--moves" => {
                for p in v.split(';').filter(|p| !p.trim().is_empty()) {
                    let (x, y) = p.split_once(',').with_context(|| format!("not x,y: {p}"))?;
                    a.moves.push((x.trim().parse()?, y.trim().parse()?));
                }
            }
            _ => bail!("unknown option {k}"),
        }
    }
    a.target = target.context("--tcp or --tailnet")?;
    Ok(a)
}

/// Join the tailnet as a temporary device (it leaves the tailnet on its own soon after the test).
fn join(args: &Args) -> Result<Arc<pl_tailnet::Tailnet>> {
    let tn = Arc::new(pl_tailnet::Tailnet::load(&args.tsnet_lib)?);
    std::fs::create_dir_all(&args.state_dir)?;
    tn.start(&args.hostname, &args.state_dir, true)?;
    let mut said = String::new();
    let started = Instant::now();
    loop {
        let st = tn.status()?;
        match st["state"].as_str().unwrap_or("") {
            "Running" => {
                eprintln!("[view] in the tailnet as {}", args.hostname);
                return Ok(tn);
            }
            "NeedsLogin" => {
                let url = st["auth_url"].as_str().unwrap_or("").to_owned();
                if !url.is_empty() && url != said {
                    let file = args.state_dir.join("sign-in-url");
                    std::fs::write(&file, format!("{url}\n"))?;
                    eprintln!("[view] sign-in needed: see {}", file.display());
                    said = url;
                }
            }
            "StartFailed" => bail!("tailnet: {}", st["error"]),
            _ => {}
        }
        if started.elapsed() > Duration::from_secs(600) {
            bail!("not in the tailnet after 10 minutes");
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

fn main() -> Result<()> {
    let args = parse()?;
    let tailnet = match &args.target {
        Target::Tailnet(_) | Target::Console { .. } => Some(join(&args)?),
        Target::Tcp(_) => None,
    };
    if args.leave {
        eprintln!("[view] leaving the tailnet: {}", tailnet.expect("joined").logout()?);
        return Ok(());
    }
    let t0 = Instant::now();
    let session = Session::open(args.target.clone(), tailnet.clone(), Options::default());
    let shared = Arc::clone(session.shared());
    let started = Instant::now();
    let mut window = Instant::now();
    let mut moved = 0usize;
    let mut connected_at = None;
    let mut closed = None;
    let mut audio_set = (false, false);
    while started.elapsed() < Duration::from_secs(args.seconds) && closed.is_none() {
        for e in shared.events.take() {
            match e["event"].as_str().unwrap_or("") {
                "connected" => {
                    connected_at = Some(Instant::now());
                    eprintln!("[view] connected in {:.0} ms: {}x{}", t0.elapsed().as_secs_f64() * 1000.0, e["width"], e["height"]);
                }
                "screens" => eprintln!("[view] screens {}x{}: {}", e["width"], e["height"], e["screens"]),
                "closed" => closed = Some(e),
                "pointer_position" | "pointer" => {}
                _ => eprintln!("[view] {e}"),
            }
        }
        if let Some(at) = connected_at {
            let t = at.elapsed().as_secs_f64();
            let audio = shared.audio.lock().unwrap().clone();
            if let Some(a) = audio {
                let mic = args.mic_at.is_some_and(|m| t >= m);
                let muted = args.mute_at.is_some_and(|m| t >= m);
                if (mic, muted) != audio_set {
                    audio_set = (mic, muted);
                    eprintln!("[view] {t:.1}s sound {}, microphone {}", if muted { "muted" } else { "on" }, if mic { "on" } else { "off" });
                    a.set(!muted, mic);
                }
            }
            if moved < args.moves.len() && t > 3.0 + 2.5 * moved as f64 {
                let (x, y) = args.moves[moved];
                moved += 1;
                eprintln!("[view] {t:.1}s move {moved}: mouse to {x},{y}");
                session.input(vec![input::mouse_move(x, y)]);
            }
        }
        if window.elapsed() >= Duration::from_secs(5) {
            let secs = window.elapsed().as_secs_f64();
            window = Instant::now();
            let st = shared.take_stats();
            let each: Vec<String> = st["screens"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|s| {
                    format!("{}: {:.1} pictures/s, decode {:.1} ms (worst {:.1}){}", s["surface"],
                            s["pictures"].as_f64().unwrap_or(0.0) / secs, s["decode_ms"].as_f64().unwrap_or(0.0),
                            s["worst_ms"].as_f64().unwrap_or(0.0),
                            if s["failed"].as_u64().unwrap_or(0) > 0 { format!(", {} FAILED", s["failed"]) } else { String::new() })
                })
                .collect();
            eprintln!("[view] {:.2} Mbit/s in | {}", st["bytes_in"].as_f64().unwrap_or(0.0) * 8.0 / secs / 1e6, each.join(" | "));
            if !st["audio"].is_null() {
                eprintln!("[view] sound: {}", st["audio"]);
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    if let Some(e) = &closed {
        eprintln!("[view] session closed: {e}");
    }
    if let Some(dir) = &args.png_dir {
        save_pictures(&shared, dir)?;
    }
    if let Some(e) = closed {
        bail!("session closed: {e}");
    }
    session.close();
    std::thread::sleep(Duration::from_millis(300));
    // A test device leaves the tailnet at once, rather than waiting to be forgotten.
    if let Some(tn) = &tailnet {
        eprintln!("[view] leaving the tailnet: {}", tn.logout()?);
    }
    eprintln!("[view] done");
    Ok(())
}

/// Each screen's newest picture, and the whole desktop with every screen at its place.
fn save_pictures(shared: &pl_client::session::Shared, dir: &std::path::Path) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    let (dw, dh) = shared.screens.desktop_size();
    let mut desktop = vec![0u8; dw as usize * dh as usize * 3];
    for place in shared.screens.places() {
        let Some(screen) = shared.screens.get(place.surface) else { continue };
        let Some((w, h, rgb)) = screen.with_shown(|p, _, _| (p.width, p.height, yuv::to_rgb(p))) else {
            eprintln!("[view] screen {}: no picture", place.surface);
            continue;
        };
        let file = dir.join(format!("screen-{}.png", place.surface));
        png_rgb(&file, w, h, &rgb)?;
        for row in 0..h.min(dh.saturating_sub(place.y)) as usize {
            let n = w.min(dw.saturating_sub(place.x)) as usize * 3;
            let d = ((place.y as usize + row) * dw as usize + place.x as usize) * 3;
            desktop[d..d + n].copy_from_slice(&rgb[row * w as usize * 3..row * w as usize * 3 + n]);
        }
        eprintln!("[view] wrote {} ({w}x{h} at {},{})", file.display(), place.x, place.y);
    }
    if dw == 0 || dh == 0 {
        eprintln!("[view] no screens: no desktop picture");
        return Ok(());
    }
    let file = dir.join("desktop.png");
    png_rgb(&file, dw, dh, &desktop)?;
    eprintln!("[view] wrote {} ({dw}x{dh})", file.display());
    Ok(())
}

fn png_rgb(file: &std::path::Path, w: u32, h: u32, rgb: &[u8]) -> Result<()> {
    std::fs::write(file, pl_client::pngenc::rgb(w, h, rgb)?)?;
    Ok(())
}
