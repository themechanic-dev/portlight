//! The helper in the console session (`--session SERVICE_PID`), as SYSTEM: the RDP server with the screens,
//! keys and mouse. It follows the input desktop, so the viewer sees and uses UAC and the sign-in screen too.
//! Only the service may connect to it (its tailnet forwarder): the owner of each local connection is checked.

use std::cell::Cell;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use ironrdp_server::{DisplayUpdate, RGBAPointer, RdpServer};
use windows::Win32::NetworkManagement::IpHelper::{GetExtendedTcpTable, MIB_TCPTABLE_OWNER_PID, TCP_TABLE_OWNER_PID_ALL};
use windows::Win32::Networking::WinSock::AF_INET;
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, DESKTOP_ACCESS_FLAGS, DESKTOP_CONTROL_FLAGS, GetUserObjectInformationW, HDESK, OpenInputDesktop,
    SetThreadDesktop, UOI_NAME,
};

use super::capture::{Capture, Lost, PointerShape};
use super::input::WinInject;
use super::{HELPER_RDP_PORT, state_dir, sys};
use crate::server::{Display, Factory, Inject, InputHandler, Pipeline, Place, Shared, info_monitors, tls_identity};

const FPS: u32 = 30;
const BITRATE_MBPS: u32 = 8;

thread_local! {
    /// This thread's desktop, when `follow_input_desktop` set it.
    static DESKTOP: Cell<isize> = const { Cell::new(0) };
}

/// Put this thread on the desktop that takes input now (Default, or Winlogon for UAC, lock and sign-in).
/// True when it changed; `name` keeps the last one's name.
pub fn follow_input_desktop(name: &mut String) -> Result<bool> {
    const GENERIC_ALL: u32 = 0x1000_0000;
    // SAFETY: desktop handles we open and close; the name buffer and its size are given.
    unsafe {
        let desk = OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_ACCESS_FLAGS(GENERIC_ALL)).context("OpenInputDesktop")?;
        let mut buf = [0u16; 128];
        let mut needed = 0u32;
        let ok = GetUserObjectInformationW(windows::Win32::Foundation::HANDLE(desk.0), UOI_NAME,
                                           Some(buf.as_mut_ptr().cast()), (buf.len() * 2) as u32, Some(&mut needed));
        let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let now = if ok.is_ok() { String::from_utf16_lossy(&buf[..n]) } else { "?".to_owned() };
        if now == *name {
            let _ = CloseDesktop(desk);
            return Ok(false);
        }
        SetThreadDesktop(desk).context("SetThreadDesktop")?;
        let old = DESKTOP.with(|d| d.replace(desk.0 as isize));
        if old != 0 {
            let _ = CloseDesktop(HDESK(old as *mut _));
        }
        *name = now;
        Ok(true)
    }
}

/// `--thumbnail MAX_W MAX_H OUT` (M13): one small picture of the screens as they are now, taken in the console
/// session as SYSTEM (as the helper is) and written to OUT as the work port's answer. The service starts it for
/// each thumbnail and reads OUT: the screens are on this side, not the service's, and the helper keeps serving
/// the viewer, if any, untouched.
pub fn thumbnail_main(args: &[String]) -> Result<()> {
    let [w, h, out] = args else { anyhow::bail!("--thumbnail MAX_W MAX_H OUT") };
    let (max_w, max_h): (u32, u32) = (w.parse()?, h.parse()?);
    let mut desktop = String::new();
    follow_input_desktop(&mut desktop)?;
    let mut cap = Capture::open()?;
    let places = cap.places();
    let mut shots = Vec::new();
    for (i, place) in places.iter().enumerate() {
        // The first look after opening gives the screen as it is; a little patience for a slow one.
        for _ in 0..3 {
            if cap.poll(i, 500)? || cap.latest(i).is_some() {
                break;
            }
        }
        if let Some(f) = cap.latest(i) {
            shots.push((*place, f.clone()));
        }
    }
    let reply = crate::thumbnail::reply(&shots, max_w, max_h)?;
    std::fs::write(out, serde_json::to_vec(&reply)?)?;
    Ok(())
}

/// Which process opened a local connection from `peer` to our port (GetExtendedTcpTable).
pub fn owner_pid(peer: SocketAddr, local_port: u16) -> Option<u32> {
    let SocketAddr::V4(p) = peer else { return None };
    // SAFETY: the table is read into a buffer of the size Windows asks for.
    unsafe {
        let mut size = 0u32;
        let _ = GetExtendedTcpTable(None, &mut size, false, AF_INET.0 as u32, TCP_TABLE_OWNER_PID_ALL, 0);
        let mut buf = vec![0u8; size as usize + 4096];
        size = buf.len() as u32;
        if GetExtendedTcpTable(Some(buf.as_mut_ptr().cast()), &mut size, false, AF_INET.0 as u32, TCP_TABLE_OWNER_PID_ALL, 0) != 0 {
            return None;
        }
        let table = &*(buf.as_ptr() as *const MIB_TCPTABLE_OWNER_PID);
        let rows = std::slice::from_raw_parts(table.table.as_ptr(), table.dwNumEntries as usize);
        rows.iter()
            .find(|r| {
                u16::from_be(r.dwLocalPort as u16) == p.port() && u16::from_be(r.dwRemotePort as u16) == local_port
            })
            .map(|r| r.dwOwningPid)
    }
}

/// Whether a viewer is connected to the helper's RDP port now (the service does not see the helper's
/// connections; the updater waits while one is there).
pub fn viewer_connected() -> bool {
    const ESTABLISHED: u32 = 5; // MIB_TCP_STATE_ESTAB
    // SAFETY: the table is read into a buffer of the size Windows asks for.
    unsafe {
        let mut size = 0u32;
        let _ = GetExtendedTcpTable(None, &mut size, false, AF_INET.0 as u32, TCP_TABLE_OWNER_PID_ALL, 0);
        let mut buf = vec![0u8; size as usize + 4096];
        size = buf.len() as u32;
        if GetExtendedTcpTable(Some(buf.as_mut_ptr().cast()), &mut size, false, AF_INET.0 as u32, TCP_TABLE_OWNER_PID_ALL, 0) != 0 {
            return false;
        }
        let table = &*(buf.as_ptr() as *const MIB_TCPTABLE_OWNER_PID);
        let rows = std::slice::from_raw_parts(table.table.as_ptr(), table.dwNumEntries as usize);
        rows.iter().any(|r| r.dwState == ESTABLISHED && u16::from_be(r.dwLocalPort as u16) == HELPER_RDP_PORT)
    }
}

pub fn main(args: &[String]) -> Result<()> {
    let service_pid: u32 = args.first().and_then(|a| a.parse().ok()).context("--session SERVICE_PID")?;
    let dir = state_dir();
    let _ = sys::log_to(&dir.join("session.log"));
    // When the current viewer connected, for the service's "who are you" (`server::viewer_age_ms`).
    crate::server::viewer_file_in(&dir);
    eprintln!("[session] helper {} for service {service_pid}", std::process::id());
    let _ = rustls::crypto::ring::default_provider().install_default();
    let acceptor = tls_identity(&dir)?.make_acceptor()?;
    let shared = Arc::new(Shared::default());
    *shared.desktop.lock().unwrap() = (1920, 1080);
    let inject: Arc<Mutex<Box<dyn Inject>>> = Arc::new(Mutex::new(Box::new(WinInject::new())));

    let loop_shared = Arc::clone(&shared);
    std::thread::Builder::new().name("capture".into()).spawn(move || frame_loop(&loop_shared, &dir))?;

    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build()?;
    rt.block_on(async {
        // The port may still be held for a moment by the helper of the session before.
        let listener = loop {
            match tokio::net::TcpListener::bind(("127.0.0.1", HELPER_RDP_PORT)).await {
                Ok(l) => break l,
                Err(e) => {
                    eprintln!("[session] port {HELPER_RDP_PORT}: {e}; again in a second");
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            }
        };
        eprintln!("[rdp] listening on 127.0.0.1:{HELPER_RDP_PORT}");
        let accept = || async {
            loop {
                let (stream, peer) = listener.accept().await?;
                let owner = owner_pid(peer, HELPER_RDP_PORT);
                if owner != Some(service_pid) {
                    eprintln!("[rdp] refused {peer}: from process {owner:?}, not the agent's tailnet forwarder");
                    continue;
                }
                stream.set_nodelay(true)?;
                eprintln!("[rdp] connection from {peer}");
                return anyhow::Ok(stream);
            }
        };
        let server = || {
            RdpServer::builder()
                .with_addr(([127, 0, 0, 1], HELPER_RDP_PORT))
                .with_tls(acceptor.clone())
                .with_input_handler(InputHandler::start(Arc::clone(&inject), Arc::clone(&shared)))
                .with_display_handler(Display { shared: Arc::clone(&shared) })
                .with_display_suppressed_handle(Arc::clone(&shared.suppressed))
                .with_gfx_factory(Some(Box::new(Factory { shared: Arc::clone(&shared) })))
                .with_cliprdr_factory(Some(Box::new(super::clipboard::Factory)))
                .build()
        };
        crate::server::serve_connections(Arc::clone(&shared), accept, server).await
    })
}

/// Pictures to the viewer, following the input desktop; the screens written down for the service's answer.
fn frame_loop(shared: &Shared, dir: &std::path::Path) {
    let period = Duration::from_secs_f64(1.0 / f64::from(FPS));
    let mut pipeline = Pipeline::new(FPS, BITRATE_MBPS);
    let mut desktop = String::new();
    let mut capture: Option<Capture> = None;
    let mut places: Vec<Place> = Vec::new();
    let mut pointer_sent: Option<(Option<PointerShape>, bool)> = None;
    let mut failures = 0u32;
    let mut next = Instant::now();
    let mut recording_checked: Option<Instant> = None;
    loop {
        // The viewer records (M14): the service keeps a file whose time says when the app last said so.
        if recording_checked.is_none_or(|t| t.elapsed() >= Duration::from_secs(1)) {
            recording_checked = Some(Instant::now());
            let age = std::fs::metadata(dir.join("recording")).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
            *shared.recording_until.lock().unwrap() = age
                .filter(|a| *a < crate::server::RECORDING_LEASE)
                .map(|a| Instant::now() + (crate::server::RECORDING_LEASE - a));
        }
        next += period;
        let now = Instant::now();
        if next > now {
            std::thread::sleep(next - now);
        } else {
            next = now;
        }
        match follow_input_desktop(&mut desktop) {
            Ok(true) => {
                eprintln!("[capture] input desktop: {desktop}");
                capture = None;
            }
            Ok(false) => {}
            Err(e) => {
                eprintln!("[capture] {e:#}");
                std::thread::sleep(Duration::from_millis(500));
                continue;
            }
        }
        if capture.is_none() {
            match Capture::open() {
                Ok(c) => {
                    eprintln!("[capture] {}", c.describe());
                    let now = c.places();
                    if now != places {
                        places = now;
                        let monitors = info_monitors(&places);
                        *shared.monitors.lock().unwrap() = monitors.clone();
                        let _ = std::fs::write(dir.join("monitors.json"), serde_json::to_vec(&monitors).unwrap_or_default());
                    }
                    capture = Some(c);
                }
                Err(e) => {
                    eprintln!("[capture] {e:#}");
                    std::thread::sleep(Duration::from_millis(500));
                    continue;
                }
            }
        }
        let Some(cap) = capture.as_mut() else { continue };
        // A new viewer, or new screens: every screen's newest picture goes again (and the pointer).
        let mut fresh = false;
        match pipeline.sync(shared, &places, || fresh = true) {
            Ok(true) => {}
            Ok(false) => {
                // Nobody watching: keep the pictures fresh, so a viewer gets them at once.
                for i in 0..cap.len() {
                    if let Err(e) = cap.poll(i, 0)
                        && e.downcast_ref::<Lost>().is_some()
                    {
                        capture = None;
                        break;
                    }
                }
                continue;
            }
            Err(e) => {
                eprintln!("[rdp] {e:#}");
                continue;
            }
        }
        for i in 0..cap.len() {
            if pipeline.backpressure(shared) {
                break;
            }
            let new = match cap.poll(i, 0) {
                Ok(n) => n,
                Err(e) if e.downcast_ref::<Lost>().is_some() => {
                    eprintln!("[capture] {e}: opened again");
                    capture = None;
                    break;
                }
                Err(e) => {
                    // Anything else, more than a few times in a row: open the screens again.
                    failures += 1;
                    if failures == 1 || failures % 30 == 0 {
                        eprintln!("[capture] {e:#}");
                    }
                    if failures >= 10 {
                        failures = 0;
                        capture = None;
                        break;
                    }
                    continue;
                }
            };
            failures = 0;
            // While the viewer records, pictures go regularly too, and when the pointer moves (M14).
            if (new || fresh || pipeline.wants(shared, i))
                && let Some(f) = cap.latest(i)
                && let Err(e) = pipeline.send(shared, i, f.clone(), |_| None)
            {
                eprintln!("[rdp] {e:#}");
            }
        }
        if fresh {
            pointer_sent = None;
        }
        if let Some(cap) = capture.as_ref() {
            let now = (cap.pointer.clone(), cap.pointer_visible);
            if pointer_sent.as_ref() != Some(&now) {
                let update = match (&now.0, now.1) {
                    (_, false) => Some(DisplayUpdate::HidePointer),
                    (Some(p), true) => Some(DisplayUpdate::RGBAPointer(RGBAPointer {
                        cache_index: 0,
                        width: p.width,
                        height: p.height,
                        hot_x: p.hot.0,
                        hot_y: p.hot.1,
                        data: p.bgra_bottom_up.clone(),
                    })),
                    (None, true) => None,
                };
                if let Some(u) = update {
                    shared.send_updates(vec![u]);
                }
                pointer_sent = Some(now);
            }
            // A recording draws the pointer into the pictures (M14): its shape where it is now.
            if shared.recording() {
                let mut at = windows::Win32::Foundation::POINT::default();
                // SAFETY: a plain call filling `at`.
                let shown = cap.pointer_visible && unsafe { windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut at) }.is_ok();
                shared.set_cursor(match (&cap.pointer, shown) {
                    (Some(p), true) => {
                        let (w, h) = (u32::from(p.width), u32::from(p.height));
                        let row = w as usize * 4;
                        let mut bgra = Vec::with_capacity(row * h as usize);
                        for y in (0..h as usize).rev() {
                            bgra.extend_from_slice(p.bgra_bottom_up.get(y * row..(y + 1) * row).unwrap_or(&[]));
                        }
                        let origin = cap.origin();
                        Some((at.x - i32::from(p.hot.0) - origin.0, at.y - i32::from(p.hot.1) - origin.1, w, h, bgra, false))
                    }
                    _ => None,
                });
            }
        }
        pipeline.log_stats();
    }
}
