//! The Windows service (SYSTEM, session 0): the tailnet, the "who are you" answer, and the helper in the
//! console session (`session`), started again whenever that session changes or the helper ends.

use std::ffi::OsString;
use std::path::Path;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};
use pl_tailnet::Tailnet;
use qrcode::QrCode;
use qrcode::render::unicode::Dense1x2;
use serde_json::{Value, json};
use windows_service::service::{
    ServiceAccess, ServiceControl, ServiceControlAccept, ServiceErrorControl, ServiceExitCode, ServiceInfo,
    ServiceStartType, ServiceState, ServiceStatus, ServiceType,
};
use windows_service::service_control_handler::{self, ServiceControlHandlerResult};
use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};
use windows_service::{define_windows_service, service_dispatcher};

use super::{HELPER_RDP_PORT, SERVICE, machine_hostname, os_name, state_dir, sys, tsnet_lib};

const STATUS_FILE: &str = "status.json";

define_windows_service!(ffi_service_main, service_main);

/// Started by the service manager (`--service`).
pub fn dispatch() -> Result<()> {
    service_dispatcher::start(SERVICE, ffi_service_main).context("service dispatcher (start it as a service)")?;
    Ok(())
}

fn service_main(_args: Vec<OsString>) {
    let dir = state_dir();
    let _ = sys::private_dir(&dir);
    let _ = sys::log_to(&dir.join("service.log"));
    if let Err(e) = run_service() {
        eprintln!("[service] stopped: {e:#}");
    }
}

fn run_service() -> Result<()> {
    let (stop_tx, stop_rx) = std::sync::mpsc::channel();
    let handle = service_control_handler::register(SERVICE, move |control| match control {
        ServiceControl::Stop | ServiceControl::Shutdown => {
            let _ = stop_tx.send(());
            ServiceControlHandlerResult::NoError
        }
        ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
        _ => ServiceControlHandlerResult::NotImplemented,
    })?;
    let status = |state, accept| ServiceStatus {
        service_type: ServiceType::OWN_PROCESS,
        current_state: state,
        controls_accepted: accept,
        exit_code: ServiceExitCode::Win32(0),
        checkpoint: 0,
        wait_hint: Duration::from_secs(10),
        process_id: None,
    };
    handle.set_service_status(status(ServiceState::Running, ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN))?;
    let result = run(stop_rx);
    handle.set_service_status(status(ServiceState::Stopped, ServiceControlAccept::empty()))?;
    result
}

/// The service's work in this console, until Ctrl+C (tests: an Administrator's console is not SYSTEM, so the
/// helper cannot be started in the session; the tailnet and the answers work).
pub fn run_in_console() -> Result<()> {
    let (_tx, rx) = std::sync::mpsc::channel();
    run(rx)
}

fn node_name() -> String {
    format!("portlight-{}", machine_hostname())
}

/// How the service stands, with its version (the updater waits for the new one in it).
fn write_status(dir: &Path, mut v: Value) {
    v["version"] = json!(pl_proto::VERSION);
    let tmp = dir.join(format!("{STATUS_FILE}.tmp"));
    if std::fs::write(&tmp, v.to_string()).is_ok() {
        let _ = std::fs::rename(&tmp, dir.join(STATUS_FILE));
    }
}

/// Join the tailnet and wait until this node runs (or the service is stopped).
fn join_tailnet(dir: &Path, stop: &Receiver<()>) -> Result<Option<Tailnet>> {
    let tn = Tailnet::load(&tsnet_lib())?;
    let name = node_name();
    let tsdir = dir.join("tailscale");
    std::fs::create_dir_all(&tsdir)?;
    tn.start(&name, &tsdir, false)?;
    let mut said = String::new();
    loop {
        let st = tn.status()?;
        match st["state"].as_str().unwrap_or("") {
            "Running" => {
                write_status(dir, json!({"state": "Running", "name": name, "ips": st["self"]["ips"]}));
                eprintln!("[tailnet] running as {name} {}", st["self"]["ips"]);
                return Ok(Some(tn));
            }
            "NeedsLogin" => {
                let url = st["auth_url"].as_str().unwrap_or("");
                if !url.is_empty() && url != said {
                    said = url.to_owned();
                    write_status(dir, json!({"state": "NeedsLogin", "name": name, "url": url}));
                    eprintln!("[tailnet] sign in to add this computer to your tailnet: portlight-agent sign-in");
                }
            }
            "StartFailed" => bail!("tailnet: {}", st["error"]),
            _ => {}
        }
        match stop.recv_timeout(Duration::from_millis(500)) {
            Ok(()) | Err(RecvTimeoutError::Disconnected) => return Ok(None),
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
}

/// The screens the helper last saw (it writes them, the service gives them in its answer).
fn monitors(dir: &Path) -> Vec<pl_proto::Monitor> {
    std::fs::read(dir.join("monitors.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn run(stop: Receiver<()>) -> Result<()> {
    let dir = state_dir();
    sys::private_dir(&dir)?;
    eprintln!("[service] portlight-agent {} on {}", pl_proto::VERSION, os_name());
    sys::allow_software_sas();
    if let Err(e) = sys::serve_sas() {
        eprintln!("[service] Ctrl+Alt+Del: {e:#}");
    }
    // New versions, by itself (only the agent the setup program installed). Before the tailnet: an agent
    // waiting for a sign-in updates too.
    let exe = std::env::current_exe()?;
    let program_dir = exe.parent().map(Path::to_path_buf).unwrap_or_default();
    crate::update::start(
        crate::update::Updater {
            state_dir: dir.clone(),
            target: pl_update::Target::WindowsAgent,
            program_dir: program_dir.clone(),
            busy_elsewhere: super::session::viewer_connected,
        },
        || std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join("unins000.exe").exists())).unwrap_or(false),
    );

    let Some(tn) = join_tailnet(&dir, &stop)? else { return Ok(()) };

    // "Who are you": the service answers, with the screens the helper wrote down.
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build()?;
    let info = rt.block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))?;
    let info_port = info.local_addr()?.port();
    let info_dir = dir.clone();
    rt.spawn(crate::server::info_server(info, move || pl_proto::AgentInfo {
        hostname: machine_hostname(),
        os: os_name(),
        version: pl_proto::VERSION.to_owned(),
        monitors: monitors(&info_dir),
        // The sound, not the microphone (none to Windows); the copy of the shared shortcuts.
        features: {
            let mut f = vec![
                pl_proto::FEATURE_WORK.to_owned(),
                pl_proto::FEATURE_FILES.to_owned(),
                pl_proto::FEATURE_THUMBNAIL.to_owned(),
                pl_proto::FEATURE_RECORDING.to_owned(),
                pl_proto::FEATURE_SOUND.to_owned(),
            ];
            if crate::sync::ready() {
                f.push(pl_proto::FEATURE_SYNC.to_owned());
            }
            if crate::bridge::ready() {
                f.push(pl_proto::FEATURE_BRIDGE.to_owned());
            }
            f
        },
        update: crate::update::pending(),
        nics: crate::bridge::nics(),
        // The helper (the session's process) keeps the viewer file in the same folder.
        viewer_age_ms: crate::server::viewer_age_ms(&info_dir),
    }));
    let work_port = super::work::start()?;
    let audio_port = super::audio::start()?;
    let sync_port = crate::sync::start_tcp(dir.join(crate::sync::FILE))?;
    // The bridge (M11): only this service's own tailnet forwarder may connect to its console port.
    let console_port = crate::bridge::start_tcp(&dir, |peer, port| super::session::owner_pid(peer, port) == Some(std::process::id()))?;
    for (what, port, local) in [
        ("RDP", pl_proto::AGENT_RDP_PORT, format!("127.0.0.1:{HELPER_RDP_PORT}")),
        ("who-are-you", pl_proto::AGENT_INFO_PORT, format!("127.0.0.1:{info_port}")),
        ("work", pl_proto::AGENT_WORK_PORT, format!("127.0.0.1:{work_port}")),
        ("audio", pl_proto::AGENT_AUDIO_PORT, format!("127.0.0.1:{audio_port}")),
        ("sync", pl_proto::AGENT_SYNC_PORT, format!("127.0.0.1:{sync_port}")),
        ("console", pl_proto::AGENT_CONSOLE_PORT, format!("127.0.0.1:{console_port}")),
    ] {
        match tn.forward_from_tailnet(port, &local, true) {
            Ok(r) if r["ok"] == true => eprintln!("[tailnet] {what} on tailnet port {port}"),
            Ok(r) => eprintln!("[tailnet] {what} forward failed: {r}"),
            Err(e) => eprintln!("[tailnet] {what} forward failed: {e:#}"),
        }
    }

    // The helper, in the console session, started again when that changes or it ends.
    let me = std::process::id();
    let mut helper: Option<(u32, sys::Child)> = None;
    loop {
        let session = sys::console_session();
        let alive = helper.as_ref().is_some_and(|(s, c)| *s == session && c.running());
        if !alive && session != u32::MAX {
            if let Some((old, child)) = helper.take() {
                child.kill();
                child.wait(2000);
                eprintln!("[service] helper of session {old} ended");
            }
            let line = format!("\"{}\" --session {me}", exe.display());
            match sys::spawn_in_session(session, &line, &dir) {
                Ok(child) => {
                    eprintln!("[service] helper started in session {session} (pid {})", child.pid);
                    helper = Some((session, child));
                }
                Err(e) => eprintln!("[service] helper in session {session}: {e:#}"),
            }
        }
        match stop.recv_timeout(Duration::from_secs(1)) {
            Ok(()) | Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
    if let Some((_, child)) = helper.take() {
        child.kill();
    }
    eprintln!("[service] stopped");
    Ok(())
}

// --- installing, signing in ----------------------------------------------------------------------------

/// Register the service (automatic start, as SYSTEM) and start it. The installer does this; for tests.
pub fn install() -> Result<()> {
    let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT | ServiceManagerAccess::CREATE_SERVICE)
        .context("open the service manager (run as administrator)")?;
    let info = ServiceInfo {
        name: SERVICE.into(),
        display_name: "Portlight agent".into(),
        service_type: ServiceType::OWN_PROCESS,
        start_type: ServiceStartType::AutoStart,
        error_control: ServiceErrorControl::Normal,
        executable_path: std::env::current_exe()?,
        launch_arguments: vec!["--service".into()],
        dependencies: vec![],
        account_name: None, // LocalSystem
        account_password: None,
    };
    let service = manager.create_service(&info, ServiceAccess::CHANGE_CONFIG | ServiceAccess::START)?;
    service.set_description("Remote access to this computer through your tailnet (Portlight).")?;
    service.start::<&str>(&[])?;
    println!("Portlight agent: installed and started.");
    sign_in()
}

pub fn uninstall() -> Result<()> {
    let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)?;
    let service = manager.open_service(SERVICE, ServiceAccess::STOP | ServiceAccess::DELETE | ServiceAccess::QUERY_STATUS)?;
    if service.query_status()?.current_state != ServiceState::Stopped {
        let _ = service.stop();
    }
    service.delete()?;
    println!("Portlight agent: removed (its state stays in {}).", state_dir().display());
    Ok(())
}

fn qr(text: &str) -> Result<String> {
    let code = QrCode::new(text.as_bytes()).map_err(|e| anyhow::anyhow!("QR code: {e}"))?;
    Ok(code.render::<Dense1x2>().dark_color(Dense1x2::Light).light_color(Dense1x2::Dark).quiet_zone(true).build())
}

/// The link (and QR code) that adds this computer to the tailnet, or where it is already.
pub fn sign_in() -> Result<()> {
    let until = Instant::now() + Duration::from_secs(20);
    loop {
        let st: Option<Value> =
            std::fs::read(state_dir().join(STATUS_FILE)).ok().and_then(|b| serde_json::from_slice(&b).ok());
        match st.as_ref().and_then(|s| s["state"].as_str()) {
            Some("Running") => {
                let st = st.unwrap_or_default();
                println!("Portlight agent: this computer is in your tailnet as {} ({}).", st["name"].as_str().unwrap_or("?"), st["ips"]);
                return Ok(());
            }
            Some("NeedsLogin") => {
                let url = st.as_ref().and_then(|s| s["url"].as_str()).unwrap_or_default().to_owned();
                println!("\nPortlight agent: one step left. To add this computer to your tailnet, open this link");
                println!("on any device and sign in to Tailscale, or scan the code with your phone:\n\n    {url}\n");
                println!("{}", qr(&url)?);
                return Ok(());
            }
            _ => {}
        }
        if Instant::now() >= until {
            println!("Portlight agent: still starting. Try again in a moment: portlight-agent sign-in");
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(300));
    }
}

/// `sign-out`: the service stops, this computer leaves the tailnet with its own keys, and the service starts
/// again, waiting for a new sign-in.
pub fn sign_out() -> Result<()> {
    let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)
        .context("open the service manager (run as administrator)")?;
    let service = manager.open_service(SERVICE, ServiceAccess::STOP | ServiceAccess::START | ServiceAccess::QUERY_STATUS)?;
    let was_running = service.query_status()?.current_state != ServiceState::Stopped;
    if was_running {
        service.stop()?;
        for _ in 0..50 {
            if service.query_status()?.current_state == ServiceState::Stopped {
                break;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }
    let result = (|| -> Result<()> {
        let dir = state_dir();
        pl_tailnet::quiet();
        let tn = Tailnet::load(&tsnet_lib())?;
        tn.start(&node_name(), &dir.join("tailscale"), false)?;
        let until = Instant::now() + Duration::from_secs(20);
        while Instant::now() < until {
            match tn.status()?["state"].as_str().unwrap_or("") {
                "Running" | "NeedsLogin" => break,
                _ => std::thread::sleep(Duration::from_millis(300)),
            }
        }
        let r = tn.logout()?;
        if r["ok"] == false {
            bail!("{}", r["error"]);
        }
        let _ = std::fs::remove_file(dir.join(STATUS_FILE));
        Ok(())
    })();
    if was_running {
        service.start::<&str>(&[])?;
    }
    result?;
    println!("Portlight agent: this computer has left your tailnet.\nTo add it again: portlight-agent sign-in");
    Ok(())
}
