//! The bridge (M11, Phase 4; his choices of 22/11/2026: «Γέφυρα πρώτα», «Στον βοηθό-γέφυρα»): an agent as the
//! owner's way into its own network, for what has no agent of its own. From a phone at work, through the agent
//! at home:
//!
//! - **Proxmox servers**, kept here (address, API token, the certificate's confirmed fingerprint): their guests,
//!   starting and stopping them, and their **consoles**, as Portlight screens (`console`);
//! - **Wake-on-LAN** for the computers of this network;
//! - **computers without the agent** (his choice of 23/11/2026, «Στη γέφυρα»): their own Remote Desktop, signed in
//!   with their own user name and password kept here, as Portlight screens too (`rdp`, `console`), with their
//!   sound and clipboard (25/11/2026, `sound`, `clip`); or their own VNC server, with its password (25/11/2026,
//!   `vnc`).
//!
//! Only the owner's devices reach it (the tailnet ports let in no one else), and it reaches only private
//! addresses: never a door to the internet. The tokens stay in the agent's state folder (root's or SYSTEM's
//! alone) and never go back to an app.

mod clip;
mod console;
mod net;
mod pve;
mod rdp;
mod rfb;
mod sound;
mod vnc;
mod ws;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use anyhow::{Context as _, Result, bail};
use pl_proto::{WorkReply, WorkRequest};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub use net::nics;

/// Linux: the console socket, next to the work and sync sockets (a folder only root may open).
#[cfg(target_os = "linux")]
pub const SOCKET: &str = "/run/portlight-agent/console.sock";

/// What the bridge keeps, in the agent's state folder.
const FILE: &str = "bridge.json";

static STATE_DIR: OnceLock<PathBuf> = OnceLock::new();
static READY: AtomicBool = AtomicBool::new(false);
/// One change at a time to what is kept.
static KEPT: Mutex<()> = Mutex::new(());

/// Whether the console port listens (the agent then says "bridge" in its info).
pub fn ready() -> bool {
    READY.load(Ordering::Relaxed)
}

/// A Proxmox server kept here.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Server {
    id: String,
    /// As the owner gave it ("192.168.0.10" or "pve.lan:8006").
    address: String,
    token_id: String,
    token_secret: String,
    /// "AB:CD:…", as Proxmox shows it.
    fingerprint: String,
    /// Its nodes' names, as last seen.
    #[serde(default)]
    name: String,
    #[serde(default)]
    added: u64,
}

/// A computer without the agent kept here: its Remote Desktop, with its own user name and password; or its VNC
/// server, with its VNC password (no user name, no certificate).
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Remote {
    id: String,
    /// "rdp" or "vnc".
    kind: String,
    address: String,
    username: String,
    password: String,
    #[serde(default)]
    domain: String,
    /// Its certificate's, as the owner confirmed it.
    fingerprint: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    added: u64,
}

impl Remote {
    fn title(&self) -> &str {
        if self.name.is_empty() { &self.address } else { &self.name }
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Kept {
    #[serde(default)]
    proxmox: Vec<Server>,
    #[serde(default)]
    remote: Vec<Remote>,
}

fn file() -> Result<PathBuf> {
    STATE_DIR.get().map(|d| d.join(FILE)).context("the bridge has not started")
}

fn load() -> Kept {
    file().ok().and_then(|f| std::fs::read(f).ok()).and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn save(kept: &Kept) -> Result<()> {
    let f = file()?;
    let tmp = f.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(kept)?)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
    }
    std::fs::rename(&tmp, &f)?;
    Ok(())
}

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn new_id() -> String {
    use ring::rand::SecureRandom as _;
    let mut b = [0u8; 6];
    let _ = ring::rand::SystemRandom::new().fill(&mut b);
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn api(address: &str, token_id: &str, token_secret: &str, fingerprint: &str) -> Result<pve::Api> {
    let (host, port) = net::split_address(address, pve::PORT)?;
    let addr = net::on_own_network(&host, port)?;
    pve::Api::new(addr, &host, token_id, token_secret, fingerprint)
}

/// The API of a Proxmox server kept here.
fn api_of(server: &str) -> Result<pve::Api> {
    let kept = load();
    let s = kept.proxmox.iter().find(|s| s.id == server).with_context(|| format!("no Proxmox server {server} on this bridge"))?;
    api(&s.address, &s.token_id, &s.token_secret, &s.fingerprint)
}

/// A computer without the agent kept here.
fn remote_of(id: &str) -> Result<Remote> {
    load().remote.into_iter().find(|r| r.id == id).with_context(|| format!("no computer {id} on this bridge"))
}

/// A computer as the app gets it: never its password.
fn remote_json(r: &Remote) -> Value {
    json!({
        "id": r.id, "kind": r.kind, "address": r.address, "name": r.title(), "username": r.username,
        "domain": r.domain, "fingerprint": r.fingerprint, "added": r.added,
    })
}

/// An async step of the bridge's RDP client, from a request's thread.
fn block<T>(f: impl std::future::Future<Output = Result<T>>) -> Result<T> {
    tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(f)
}

/// Its nodes' names, from its guests.
fn nodes_of(guests: &[pve::Guest]) -> String {
    let mut nodes: Vec<&str> = guests.iter().map(|g| g.node.as_str()).collect();
    nodes.sort_unstable();
    nodes.dedup();
    nodes.join(", ")
}

/// A server as the app gets it: never its secret.
fn server_json(s: &Server, guests: Result<Vec<Value>>) -> Value {
    let mut v = json!({
        "id": s.id, "address": s.address, "name": if s.name.is_empty() { &s.address } else { &s.name },
        "token_id": s.token_id, "fingerprint": s.fingerprint,
    });
    match guests {
        Ok(g) => v["guests"] = Value::Array(g),
        Err(e) => v["error"] = Value::String(format!("{e:#}")),
    }
    v
}

/// A server's guests, each with its MAC addresses (to know a guest that has an agent of its own).
fn guests_json(api: &pve::Api, id: &str, guests: &[pve::Guest]) -> Vec<Value> {
    guests.iter().map(|g| pve::guest_json(g, &pve::macs_cached(api, id, g))).collect()
}

fn reply(data: Value) -> WorkReply {
    WorkReply { ok: true, data: Some(data), ..WorkReply::default() }
}

/// Whether a work request is the bridge's.
pub fn is_bridge(r: &WorkRequest) -> bool {
    matches!(r, WorkRequest::Fingerprint { .. } | WorkRequest::ProxmoxAdd { .. } | WorkRequest::ProxmoxRemove { .. }
        | WorkRequest::ProxmoxList | WorkRequest::ProxmoxPower { .. } | WorkRequest::Wake { .. }
        | WorkRequest::RdpFingerprint { .. } | WorkRequest::RemoteAdd { .. } | WorkRequest::RemoteRemove { .. }
        | WorkRequest::RemoteList)
}

/// A bridge request from the owner's app (through the work port).
pub fn request(r: WorkRequest) -> Result<WorkReply> {
    if !ready() {
        bail!("this agent is not a bridge (it is not in the tailnet)");
    }
    match r {
        WorkRequest::Fingerprint { address } => {
            let (host, port) = net::split_address(&address, pve::PORT)?;
            let addr = net::on_own_network(&host, port)?;
            let fingerprint = pve::fetch_fingerprint(addr, &host)?;
            eprintln!("[bridge] the certificate of {host}:{port}: {fingerprint}");
            Ok(reply(json!({"fingerprint": fingerprint, "address": format!("{host}:{port}")})))
        }
        WorkRequest::ProxmoxAdd { address, token_id, token_secret, fingerprint } => {
            let fingerprint = pve::format_fingerprint(&pve::parse_fingerprint(&fingerprint)?);
            let (token_id, token_secret) = (token_id.trim().to_owned(), token_secret.trim().to_owned());
            let api = api(&address, &token_id, &token_secret, &fingerprint)?;
            let version = api.version()?;
            let guests = api.guests()?;
            let _one = KEPT.lock().unwrap();
            let mut kept = load();
            let id = kept.proxmox.iter().find(|s| s.address == address.trim()).map(|s| s.id.clone()).unwrap_or_else(new_id);
            kept.proxmox.retain(|s| s.id != id);
            let server = Server {
                id: id.clone(),
                address: address.trim().to_owned(),
                token_id,
                token_secret,
                fingerprint,
                name: nodes_of(&guests),
                added: now(),
            };
            kept.proxmox.push(server.clone());
            save(&kept)?;
            eprintln!("[bridge] Proxmox {version} at {} kept ({} guests seen)", server.address, guests.len());
            let mut v = server_json(&server, Ok(guests_json(&api, &id, &guests)));
            v["version"] = Value::String(version);
            if guests.is_empty() {
                v["warning"] = Value::String(format!("The token sees no guests: it needs {}.", pve::NEEDS));
            }
            Ok(reply(v))
        }
        WorkRequest::ProxmoxRemove { server } => {
            let _one = KEPT.lock().unwrap();
            let mut kept = load();
            let before = kept.proxmox.len();
            kept.proxmox.retain(|s| s.id != server);
            if kept.proxmox.len() == before {
                bail!("no Proxmox server {server} on this bridge");
            }
            save(&kept)?;
            eprintln!("[bridge] Proxmox server {server} forgotten");
            Ok(reply(json!({})))
        }
        WorkRequest::ProxmoxList => {
            let kept = load().proxmox;
            // Each server at the same time: one that does not answer does not hold up the others.
            let servers: Vec<Value> = std::thread::scope(|scope| {
                let each: Vec<_> = kept
                    .iter()
                    .map(|s| {
                        scope.spawn(move || {
                            let listed = api(&s.address, &s.token_id, &s.token_secret, &s.fingerprint)
                                .and_then(|a| a.guests().map(|g| (a, g)));
                            match listed {
                                Ok((a, g)) => {
                                    let mut s = s.clone();
                                    s.name = nodes_of(&g);
                                    server_json(&s, Ok(guests_json(&a, &s.id, &g)))
                                }
                                Err(e) => server_json(s, Err(e)),
                            }
                        })
                    })
                    .collect();
                each.into_iter().map(|h| h.join().unwrap_or(Value::Null)).collect()
            });
            Ok(reply(json!({"servers": servers})))
        }
        WorkRequest::ProxmoxPower { server, node, guest, vmid, action } => {
            let task = api_of(&server)?.power(&node, &guest, vmid, &action)?;
            eprintln!("[bridge] {action} {guest} {vmid} on {node}: {task}");
            Ok(reply(json!({"task": task})))
        }
        WorkRequest::Wake { mac } => {
            let sent = net::wake(&mac)?;
            eprintln!("[bridge] wake-up for {mac} sent ({sent} times)");
            Ok(reply(json!({"sent": sent})))
        }
        WorkRequest::RdpFingerprint { address } => {
            let (fingerprint, at) = block(rdp::fingerprint(&address))?;
            eprintln!("[bridge] the Remote Desktop certificate of {at}: {fingerprint}");
            Ok(reply(json!({"fingerprint": fingerprint, "address": at})))
        }
        WorkRequest::RemoteAdd { kind, address, username, password, domain, fingerprint, name } => {
            let (address, username, domain) = (address.trim().to_owned(), username.trim().to_owned(), domain.trim().to_owned());
            let fingerprint = if kind == "vnc" {
                if address.is_empty() {
                    bail!("no address");
                }
                // Tried first: it answers, and takes the password (or wants none).
                let opened = block(vnc::open(&address, &password))?;
                opened.writer.abort();
                String::new()
            } else {
                rdp::check(&kind, &address)?;
                let fingerprint = pve::format_fingerprint(&pve::parse_fingerprint(&fingerprint)?);
                // Tried first: the certificate is the one confirmed, the user name and password are taken.
                let connected = block(rdp::connect(&address, &fingerprint, &username, &password, &domain, 1024, 768, rdp::Channels::default()))?;
                drop(connected);
                fingerprint
            };
            let _one = KEPT.lock().unwrap();
            let mut kept = load();
            let id = kept.remote.iter().find(|r| r.address == address).map(|r| r.id.clone()).unwrap_or_else(new_id);
            kept.remote.retain(|r| r.id != id);
            let remote = Remote { id, kind, address, username, password, domain, fingerprint, name: name.trim().to_owned(), added: now() };
            kept.remote.push(remote.clone());
            save(&kept)?;
            let how = if remote.kind == "vnc" {
                if remote.password.is_empty() { "VNC, no password".to_owned() } else { "VNC, with its password".to_owned() }
            } else {
                format!("signed in as {}", remote.username)
            };
            eprintln!("[bridge] computer {} kept ({}, {how})", remote.title(), remote.address);
            Ok(reply(remote_json(&remote)))
        }
        WorkRequest::RemoteRemove { computer } => {
            let _one = KEPT.lock().unwrap();
            let mut kept = load();
            let before = kept.remote.len();
            kept.remote.retain(|r| r.id != computer);
            if kept.remote.len() == before {
                bail!("no computer {computer} on this bridge");
            }
            save(&kept)?;
            eprintln!("[bridge] computer {computer} forgotten");
            Ok(reply(json!({})))
        }
        WorkRequest::RemoteList => {
            let computers: Vec<Value> = load().remote.iter().map(remote_json).collect();
            Ok(reply(json!({"computers": computers})))
        }
        other => bail!("not a bridge request: {other:?}"),
    }
}

/// Linux: the bridge's state in `state_dir`, its console port on `path` (made only root's).
#[cfg(target_os = "linux")]
pub fn start_unix(path: &Path, state_dir: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    use std::os::unix::net::UnixListener;
    let _ = STATE_DIR.set(state_dir.to_owned());
    let dir = path.parent().context("the socket's folder")?;
    std::fs::create_dir_all(dir)?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    let _ = std::fs::remove_file(path);
    let listener = UnixListener::bind(path).with_context(|| format!("listen on {}", path.display()))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    let state_dir = state_dir.to_owned();
    std::thread::Builder::new().name("bridge".into()).spawn(move || {
        for conn in listener.incoming() {
            let Ok(c) = conn else {
                std::thread::sleep(std::time::Duration::from_millis(200));
                continue;
            };
            let state_dir = state_dir.clone();
            let _ = std::thread::Builder::new().name("console".into()).spawn(move || {
                console::serve(c, |c| {
                    c.set_nonblocking(true)?;
                    Ok(Box::new(tokio::net::UnixStream::from_std(c)?))
                }, state_dir);
            });
        }
    })?;
    READY.store(true, Ordering::Relaxed);
    eprintln!("[bridge] consoles on {}", path.display());
    Ok(())
}

/// Windows: the bridge's state in `state_dir`, its console port on 127.0.0.1 (the tailnet forward is its only
/// door: `allowed` checks each connection comes from it).
#[cfg_attr(not(windows), allow(dead_code))]
pub fn start_tcp(state_dir: &Path, allowed: fn(std::net::SocketAddr, u16) -> bool) -> Result<u16> {
    let _ = STATE_DIR.set(state_dir.to_owned());
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    let state_dir = state_dir.to_owned();
    std::thread::Builder::new().name("bridge".into()).spawn(move || {
        for conn in listener.incoming() {
            let Ok(c) = conn else {
                std::thread::sleep(std::time::Duration::from_millis(200));
                continue;
            };
            match c.peer_addr() {
                Ok(peer) if allowed(peer, port) => {}
                other => {
                    eprintln!("[bridge] refused {other:?}: not this agent's tailnet forwarder");
                    continue;
                }
            }
            let _ = c.set_nodelay(true);
            let state_dir = state_dir.clone();
            let _ = std::thread::Builder::new().name("console".into()).spawn(move || {
                console::serve(c, |c| {
                    c.set_nonblocking(true)?;
                    Ok(Box::new(tokio::net::TcpStream::from_std(c)?))
                }, state_dir);
            });
        }
    })?;
    READY.store(true, Ordering::Relaxed);
    eprintln!("[bridge] consoles on 127.0.0.1:{port}");
    Ok(port)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_server_goes_to_the_app_without_its_secret() {
        let s = Server {
            id: "a1".into(),
            address: "192.0.2.80".into(),
            token_id: "root@pam!portlight".into(),
            token_secret: "very-secret".into(),
            fingerprint: "AB".into(),
            name: String::new(),
            added: 0,
        };
        let v = server_json(&s, Ok(vec![json!({"vmid": 100})]));
        assert!(!v.to_string().contains("very-secret"));
        assert_eq!(v["name"], "192.0.2.80");
        assert_eq!(v["guests"][0]["vmid"], 100);
        let e = server_json(&s, Err(anyhow::anyhow!("no answer")));
        assert_eq!(e["error"], "no answer");
        assert!(is_bridge(&WorkRequest::ProxmoxList) && !is_bridge(&WorkRequest::Update));
        assert!(is_bridge(&WorkRequest::RemoteList));
        let r = Remote {
            id: "b2".into(), kind: "rdp".into(), address: "192.0.2.9".into(), username: "user".into(),
            password: "very-secret".into(), domain: String::new(), fingerprint: "AB".into(), name: String::new(), added: 0,
        };
        let v = remote_json(&r);
        assert!(!v.to_string().contains("very-secret"));
        assert_eq!((v["name"].as_str(), v["username"].as_str()), (Some("192.0.2.9"), Some("user")));
    }

    #[test]
    fn nodes_are_named_once_each() {
        let g = |node: &str| pve::Guest { vmid: 1, name: String::new(), node: node.into(), guest: "qemu".into(), status: "running".into() };
        assert_eq!(nodes_of(&[g("pve2"), g("pve"), g("pve2")]), "pve, pve2");
    }
}
