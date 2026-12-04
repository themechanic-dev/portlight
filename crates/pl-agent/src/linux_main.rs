//! The agent's start on Linux: options, the tailnet, the RDP side; `sign-in` and `sign-out`.

use crate::{account, audio, capture, clipboard, layout, rdp, work};
use pl_tailnet as tailnet;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context as _, Result, bail};

/// What the agent starts its helpers (sound, clipboard) from: the very program that runs, not its file by
/// name. An update that replaces or removes the file while the agent runs then changes nothing: the helper is
/// always the agent's own version (21/11/2026: with the file gone, `current_exe()` named "… (deleted)", and the
/// viewers had no sound and no clipboard).
pub const OWN_PROGRAM: &str = "/proc/self/exe";

struct Args {
    state_dir: PathBuf,
    tsnet_lib: PathBuf,
    card: PathBuf,
    fps: u32,
    bitrate_mbps: u32,
    no_tailnet: bool,
    lan_test: Option<SocketAddr>,
    hostname: Option<String>,
    ephemeral: bool,
    gpu_copy: bool,
    gpu_check: bool,
    gpu_save: Option<PathBuf>,
    thumbnail_check: Option<u32>,
}

const HELP: &str = "portlight-agent [options]
  sudo portlight-agent sign-in    the link (and QR code) that adds this computer to your tailnet
  sudo portlight-agent sign-out   this computer leaves your tailnet

options:
  --state-dir DIR        state (default /var/lib/portlight-agent)
  --tsnet-lib FILE       libpltsnet.so (default: ../lib/libpltsnet.so next to the binary, then /usr/lib/portlight)
  --card DEV             DRM device (default: the first /dev/dri/cardN with a screen)
  --fps N                frames per second (default 30)
  --bitrate-mbps N       per screen (default 8)
  --hostname NAME        name in the tailnet (default portlight-<hostname>)
  --no-tailnet           do not join the tailnet (tests)
  --lan-test ADDR:PORT   TESTS ONLY: also accept plain connections on this address (the sound on PORT+3)
  --ephemeral            TESTS ONLY: a temporary tailnet device, taken out when the agent stops
  --gpu-copy             TESTS ONLY: every screen through the graphics card, even plain buffers
  --gpu-check            TESTS ONLY: read each screen both ways (and as a card without modifiers), compare them byte by byte, and stop
  --gpu-check-save DIR   TESTS ONLY: with --gpu-check, also write each screen's copy by the card (DIR/NAME.ppm)
  --thumbnail-check N    TESTS ONLY: take N pictures of all the screens as the computers' list asks for them (each
                         through a card of its own), and fail if the agent's memory or open files grow with them
  --version";

fn default_tsnet_lib() -> PathBuf {
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent() {
            let p = dir.join("../lib/libpltsnet.so");
            if p.exists() {
                return p;
            }
        }
    PathBuf::from("/usr/lib/portlight/libpltsnet.so")
}

fn parse(it: impl Iterator<Item = String>) -> Result<Args> {
    let mut a = Args {
        state_dir: PathBuf::from("/var/lib/portlight-agent"),
        tsnet_lib: default_tsnet_lib(),
        card: PathBuf::new(),
        fps: 30,
        bitrate_mbps: 8,
        no_tailnet: false,
        lan_test: None,
        hostname: None,
        ephemeral: false,
        gpu_copy: false,
        gpu_check: false,
        gpu_save: None,
        thumbnail_check: None,
    };
    let mut card = None;
    let mut it = it;
    while let Some(k) = it.next() {
        let mut val = || it.next().with_context(|| format!("missing value for {k}"));
        match k.as_str() {
            "--version" => {
                println!("portlight-agent {}", pl_proto::VERSION);
                std::process::exit(0);
            }
            "--help" | "-h" => {
                println!("{HELP}");
                std::process::exit(0);
            }
            "--state-dir" => a.state_dir = val()?.into(),
            "--tsnet-lib" => a.tsnet_lib = val()?.into(),
            "--card" => card = Some(val()?.into()),
            "--fps" => a.fps = val()?.parse()?,
            "--bitrate-mbps" => a.bitrate_mbps = val()?.parse()?,
            "--hostname" => a.hostname = Some(val()?),
            "--no-tailnet" => a.no_tailnet = true,
            "--lan-test" => a.lan_test = Some(val()?.parse()?),
            "--ephemeral" => a.ephemeral = true,
            "--gpu-copy" => a.gpu_copy = true,
            "--gpu-check" => a.gpu_check = true,
            "--gpu-check-save" => a.gpu_save = Some(val()?.into()),
            "--thumbnail-check" => a.thumbnail_check = Some(val()?.parse()?),
            _ => bail!("unknown option {k}\n{HELP}"),
        }
    }
    a.card = card.unwrap_or_else(capture::find_card);
    Ok(a)
}

/// The system's own name for itself ("Ubuntu 26.04 LTS"), else "Linux".
pub fn os_name() -> String {
    std::fs::read_to_string("/etc/os-release")
        .ok()
        .and_then(|t| {
            t.lines()
                .find_map(|l| l.strip_prefix("PRETTY_NAME=").map(|v| v.trim_matches('"').to_owned()))
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Linux".to_owned())
}

pub fn machine_hostname() -> String {
    std::fs::read_to_string("/etc/hostname")
        .map(|s| s.trim().to_lowercase())
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "computer".into())
}

/// This computer's name in the tailnet: --hostname, else `portlight-` and its own name.
fn node_name(args: &Args) -> String {
    args.hostname.clone().unwrap_or_else(|| format!("portlight-{}", machine_hostname()))
}

/// Whether this agent is the one the package installed (an agent run from a build folder for tests is not).
fn from_package() -> bool {
    let program = std::path::Path::new("/usr/bin/portlight-agent");
    std::fs::read_link(OWN_PROGRAM).is_ok_and(|p| p == program)
        && pl_update::system::installed_from_package("portlight-agent", program)
}

/// Join the tailnet and wait until this node runs; prints the sign-in link when needed.
fn join_tailnet(args: &Args) -> Result<tailnet::Tailnet> {
    let tn = tailnet::Tailnet::load(&args.tsnet_lib)?;
    let name = node_name(args);
    let dir = args.state_dir.join("tailscale");
    std::fs::create_dir_all(&dir)?;
    tn.start(&name, &dir, args.ephemeral)?;
    let mut said_url = String::new();
    loop {
        let st = tn.status()?;
        match st["state"].as_str().unwrap_or("") {
            "Running" => {
                account::running(&args.state_dir, &name, &st["self"]["ips"]);
                eprintln!("[tailnet] running as {name} {}", st["self"]["ips"]);
                return Ok(tn);
            }
            "NeedsLogin" => {
                let url = st["auth_url"].as_str().unwrap_or("");
                if !url.is_empty() && url != said_url {
                    said_url = url.to_owned();
                    account::needs_login(&args.state_dir, &name, url);
                    eprintln!("[tailnet] sign in to add this computer to your tailnet: sudo portlight-agent sign-in");
                }
            }
            "StartFailed" => bail!("tailnet: {}", st["error"]),
            _ => {}
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

pub fn main() -> Result<()> {
    // The clipboard helper: the agent itself again, as the user on the screen (see `clipboard`).
    if std::env::args().nth(1).as_deref() == Some("--clipboard-helper") {
        return clipboard::helper_main();
    }
    // The audio helper: the same, for the user's sound (see `audio`).
    if std::env::args().nth(1).as_deref() == Some("--audio-helper") {
        return audio::helper_main();
    }
    // A copy of the agent that puts its new version in, started apart (see `update`).
    if std::env::args().nth(1).as_deref() == Some("--apply-update") {
        return crate::update::apply_main(&std::env::args().skip(2).collect::<Vec<_>>());
    }
    let mut argv = std::env::args().skip(1).peekable();
    let command = match argv.peek().map(String::as_str) {
        Some(c @ ("sign-in" | "sign-out")) => Some(c.to_owned()),
        _ => None,
    };
    if let Some(command) = command {
        argv.next();
        let args = parse(argv)?;
        return match command.as_str() {
            "sign-in" => account::sign_in(&args.state_dir, Duration::from_secs(20)),
            _ => account::sign_out(&args.state_dir, &args.tsnet_lib, &node_name(&args)),
        };
    }
    let args = parse(argv)?;
    eprintln!("portlight-agent {} on {}", pl_proto::VERSION, args.card.display());
    if args.gpu_check {
        return gpu_check(&args.card, args.gpu_save.as_deref());
    }
    if let Some(n) = args.thumbnail_check {
        return thumbnail_check(&args.card, n);
    }
    // Freed memory back to the system while no one uses the agent (see `memory`).
    crate::memory::start();

    // New versions, by itself (only the service the package installed). Before the tailnet: an agent waiting
    // for a sign-in updates too.
    if !args.no_tailnet && !args.ephemeral {
        crate::update::start(
            crate::update::Updater {
                state_dir: args.state_dir.clone(),
                target: pl_update::Target::LinuxAgent,
                program_dir: PathBuf::from("/usr"),
                busy_elsewhere: || false,
            },
            from_package,
        );
    }
    let tailnet = if args.no_tailnet { None } else { Some(join_tailnet(&args)?) };
    // Claude's commands and files (M6): only through the tailnet, so only with it.
    let work = tailnet.as_ref().and_then(|_| {
        let path = std::path::Path::new(work::SOCKET);
        work::start(path).map_err(|e| eprintln!("[work] not started: {e:#}")).ok().map(|_| path)
    });
    // TESTS ONLY: the sound on the local network too, next to the RDP port (its port + 3).
    if let Some(addr) = args.lan_test {
        let audio_addr = SocketAddr::new(addr.ip(), addr.port() + 3);
        if let Err(e) = audio::start_lan(audio_addr) {
            eprintln!("[audio] test mode: {e:#}");
        }
    }
    // The computer's sound and the app's microphone: also only through the tailnet.
    let audio = tailnet.as_ref().and_then(|_| {
        let path = std::path::Path::new(audio::SOCKET);
        audio::start(path).map_err(|e| eprintln!("[audio] not started: {e:#}")).ok().map(|_| path)
    });
    // The copy of the owner's shared shortcuts: through the tailnet only, too.
    let sync = tailnet.as_ref().and_then(|_| {
        let path = std::path::Path::new(crate::sync::SOCKET);
        crate::sync::start_unix(path, args.state_dir.join(crate::sync::FILE))
            .map_err(|e| eprintln!("[sync] not started: {e:#}"))
            .ok()
            .map(|_| path)
    });

    // The bridge (M11): Proxmox servers kept here, their consoles, Wake-on-LAN. Through the tailnet only.
    let bridge = tailnet.as_ref().and_then(|_| {
        let path = std::path::Path::new(crate::bridge::SOCKET);
        crate::bridge::start_unix(path, &args.state_dir)
            .map_err(|e| eprintln!("[bridge] not started: {e:#}"))
            .ok()
            .map(|_| path)
    });

    let opts = rdp::Options {
        card: args.card.clone(),
        fps: args.fps,
        bitrate_mbps: args.bitrate_mbps,
        state_dir: args.state_dir.clone(),
        gpu_copy: args.gpu_copy,
    };
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    rt.block_on(async {
        let serve = rdp::serve(opts, args.lan_test, |rdp_port, info_port| {
            if let Some(tn) = &tailnet {
                let mut forwards = vec![
                    ("RDP", pl_proto::AGENT_RDP_PORT, format!("127.0.0.1:{rdp_port}")),
                    ("who-are-you", pl_proto::AGENT_INFO_PORT, format!("127.0.0.1:{info_port}")),
                ];
                if let Some(path) = work {
                    forwards.push(("work", pl_proto::AGENT_WORK_PORT, format!("unix:{}", path.display())));
                }
                if let Some(path) = audio {
                    forwards.push(("audio", pl_proto::AGENT_AUDIO_PORT, format!("unix:{}", path.display())));
                }
                if let Some(path) = sync {
                    forwards.push(("sync", pl_proto::AGENT_SYNC_PORT, format!("unix:{}", path.display())));
                }
                if let Some(path) = bridge {
                    forwards.push(("console", pl_proto::AGENT_CONSOLE_PORT, format!("unix:{}", path.display())));
                }
                for (what, tailnet_port, local) in forwards {
                    match tn.forward_from_tailnet(tailnet_port, &local, true) {
                        Ok(r) if r["ok"] == true => eprintln!("[tailnet] {what} on tailnet port {tailnet_port}"),
                        Ok(r) => eprintln!("[tailnet] {what} forward failed: {r}"),
                        Err(e) => eprintln!("[tailnet] {what} forward failed: {e:#}"),
                    }
                }
            }
        });
        tokio::select! {
            r = serve => r,
            r = stop_signal(), if args.ephemeral => {
                r?;
                if let Some(tn) = &tailnet {
                    eprintln!("[tailnet] leaving the tailnet: {}", tn.logout()?);
                }
                Ok(())
            }
        }
    })
}

/// The computers' list asks each agent for a picture of its screens every few seconds, and each picture opens the
/// card anew (`rdp::thumbnail`). 03/12/2026: on NVIDIA each one left its EGL context behind, ~4.5 GB an hour. Here
/// `n` such pictures, then the agent's memory, its mappings of the NVIDIA device and its open files, against
/// those after the first five (the drivers' own start-up is not a leak). For tests (`--thumbnail-check N`).
fn thumbnail_check(card: &std::path::Path, n: u32) -> Result<()> {
    fn measure() -> (u64, usize, usize) {
        let rss = std::fs::read_to_string("/proc/self/status").ok()
            .and_then(|s| s.lines().find(|l| l.starts_with("VmRSS:"))
                .and_then(|l| l.split_whitespace().nth(1)?.parse().ok()))
            .unwrap_or(0);
        let nvidia = std::fs::read_to_string("/proc/self/maps").map(|m| m.lines().filter(|l| l.contains("/dev/nvidia")).count())
            .unwrap_or(0);
        let fds = std::fs::read_dir("/proc/self/fd").map(|d| d.count()).unwrap_or(0);
        (rss, nvidia, fds)
    }
    let take = |i: u32| -> Result<usize> {
        let c = capture::Card::open(card, false)?;
        let screens = c.screens()?;
        let mut got = 0;
        for s in &screens {
            if c.grab(s).with_context(|| format!("picture {i}"))?.is_some() {
                got += 1;
            }
        }
        Ok(got)
    };
    let warm = 5.min(n);
    for i in 0..warm {
        take(i)?;
    }
    let (rss0, nv0, fd0) = measure();
    let started = std::time::Instant::now();
    let mut screens = 0;
    for i in warm..n {
        screens = take(i)?;
    }
    let (rss1, nv1, fd1) = measure();
    let each = started.elapsed().as_secs_f64() * 1000.0 / f64::from((n - warm).max(1));
    eprintln!("[thumbnail-check] {} pictures of {screens} screen(s), {each:.0} ms each: memory {} -> {} MB, NVIDIA \
               mappings {nv0} -> {nv1}, open files {fd0} -> {fd1}", n - warm, rss0 / 1024, rss1 / 1024);
    // A leak of one context a picture is megabytes a picture: 64 MB over the whole run is not one.
    if rss1 > rss0 + 64 * 1024 || nv1 > nv0 + 4 || fd1 > fd0 + 4 {
        bail!("the agent grows with each picture of its screens");
    }
    eprintln!("[thumbnail-check] PASS");
    Ok(())
}

/// Each screen read by the processor and through the graphics card, compared byte by byte (the fourth byte,
/// X, left out), with how long the card's copy takes. For tests (`--gpu-check`). Where the processor cannot
/// read the buffer at all (NVIDIA: tiled and not mappable), both reads go through the card and say nothing
/// of each other: `save` then writes the card's copies (PPM) to be held against the compositor's own
/// screenshot, with the layout printed to find each screen in it. Each screen is also read as a real card's
/// whose layout the kernel does not tell (AMD before Vega: through the card, without a modifier).
fn gpu_check(card: &std::path::Path, save: Option<&std::path::Path>) -> Result<()> {
    let by_cpu = capture::Card::open(card, false)?;
    let by_gpu = capture::Card::open(card, true)?;
    let untold = capture::Card::open(card, false)?.into_untold();
    let mut screens = by_cpu.screens()?;
    let layout = layout::current();
    let from_compositor = layout::place(&mut screens, layout.as_ref());
    eprintln!("[gpu-check] {}", rdp::describe(&screens, from_compositor));
    if let Some(dir) = save {
        std::fs::create_dir_all(dir)?;
    }
    for (n, s) in screens.iter().enumerate() {
        let cpu = by_cpu.grab(s);
        let processor_read = !by_cpu.through_card();
        let mut times = Vec::new();
        let mut gpu = None;
        for _ in 0..10 {
            let t = std::time::Instant::now();
            gpu = Some(by_gpu.grab(s));
            times.push(t.elapsed().as_secs_f64() * 1000.0);
        }
        times.sort_by(f64::total_cmp);
        let name = s.output.map(|o| o.name()).unwrap_or_else(|| format!("screen-{n}"));
        let without_modifier = untold.grab(s);
        match (cpu, gpu.expect("ten tries")) {
            (Ok(Some(c)), Ok(Some(g))) => {
                let how = if processor_read { "processor vs card" } else { "card vs card (the processor cannot read it)" };
                eprintln!("[gpu-check] screen {n} {name} {}x{}: {how}: {} of {} pixels differ; the card's copy \
                           {:.1} ms (median of 10)", c.width, c.height, differ(&c, &g),
                          c.width as usize * c.height as usize, times[times.len() / 2]);
                match without_modifier {
                    Ok(Some(u)) => eprintln!("[gpu-check] screen {n} {name}: as a card that does not tell its layout \
                                              (through the card{}, no modifier): {} pixels differ",
                                             if untold.through_card() { "" } else { " NOT" }, differ(&c, &u)),
                    other => eprintln!("[gpu-check] screen {n} {name}: as a card that does not tell its layout: {:?}",
                                       other.map(|f| f.is_some())),
                }
                if let Some(dir) = save {
                    let file = dir.join(format!("{name}.ppm"));
                    write_ppm(&file, &g)?;
                    eprintln!("[gpu-check] wrote {}", file.display());
                }
            }
            (c, g) => eprintln!("[gpu-check] screen {n} {name}: processor {:?}, card {:?}",
                                c.map(|f| f.is_some()), g.map(|f| f.is_some())),
        }
    }
    Ok(())
}

/// How many pixels of two pictures of one size differ (the fourth byte, X, left out), for tests.
fn differ(a: &capture::Frame, b: &capture::Frame) -> usize {
    let mut n = 0;
    for y in 0..a.height as usize {
        for x in 0..a.width as usize {
            let pa = &a.data[y * a.stride + x * 4..y * a.stride + x * 4 + 3];
            let pb = &b.data[y * b.stride + x * 4..y * b.stride + x * 4 + 3];
            if pa != pb {
                n += 1;
            }
        }
    }
    n
}

/// A frame (B G R X) as a binary PPM (R G B), for tests.
fn write_ppm(file: &std::path::Path, f: &capture::Frame) -> Result<()> {
    let mut out = format!("P6\n{} {}\n255\n", f.width, f.height).into_bytes();
    out.reserve(f.width as usize * f.height as usize * 3);
    for y in 0..f.height as usize {
        for p in f.data[y * f.stride..y * f.stride + f.width as usize * 4].as_chunks::<4>().0 {
            out.extend_from_slice(&[p[2], p[1], p[0]]);
        }
    }
    std::fs::write(file, out).with_context(|| format!("write {}", file.display()))
}

/// SIGTERM or SIGINT.
async fn stop_signal() -> Result<()> {
    use tokio::signal::unix::{SignalKind, signal};
    let mut term = signal(SignalKind::terminate())?;
    let mut int = signal(SignalKind::interrupt())?;
    tokio::select! {
        _ = term.recv() => {}
        _ = int.recv() => {}
    }
    Ok(())
}
