//! A Proxmox VE server through its API, with an API token, as the Proxmox Controller does it (measured on PVE
//! 9.1): its guests, starting and stopping them, and their consoles (`vncproxy`, then the console's WebSocket
//! with the same token).
//!
//! Proxmox makes its own certificate, signed by no authority anyone knows. The owner confirms its SHA-256
//! fingerprint once, against the one the server's own page shows; after that, every connection is checked
//! against it ("pinned"), and nothing, not even the token, goes to a server that shows another one.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, anyhow, bail};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::{DigitallySignedStruct, SignatureScheme, pki_types};
use serde_json::{Value, json};

/// Proxmox's port.
pub const PORT: u16 = 8006;

/// What the token must be allowed, for the owner's help.
pub const NEEDS: &str = "VM.Audit, VM.Console and VM.PowerMgmt on /vms";

/// What the verifier says when the certificate is another one (found again in the error, for the owner).
const NOT_CONFIRMED: &str = "the server's certificate is not the one confirmed";

// --- the certificate -------------------------------------------------------------------------------------

pub fn sha256(der: &[u8]) -> [u8; 32] {
    ring::digest::digest(&ring::digest::SHA256, der).as_ref().try_into().expect("32 bytes")
}

/// "AB:CD:…", as Proxmox shows it.
pub fn format_fingerprint(sha: &[u8; 32]) -> String {
    sha.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(":")
}

/// A fingerprint as the owner may paste it (with or without colons, any case).
pub fn parse_fingerprint(text: &str) -> Result<[u8; 32]> {
    let hex: String = text.chars().filter(|c| !matches!(c, ':' | ' ' | '-')).collect();
    if hex.len() != 64 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        bail!("a SHA-256 fingerprint is 64 hexadecimal digits (\"AB:CD:…\")");
    }
    let mut out = [0u8; 32];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).expect("hex digits");
    }
    Ok(out)
}

/// Takes only the certificate with this fingerprint (`Some`), or any one, telling which (`None`: to show it to
/// the owner). The server's signature is checked either way: the connection is with the holder of that key.
#[derive(Debug)]
struct Pinned {
    sha256: Option<[u8; 32]>,
    seen: Arc<Mutex<Option<[u8; 32]>>>,
}

impl ServerCertVerifier for Pinned {
    fn verify_server_cert(&self, end_entity: &pki_types::CertificateDer<'_>, _: &[pki_types::CertificateDer<'_>],
                          _: &pki_types::ServerName<'_>, _: &[u8], _: pki_types::UnixTime)
                          -> Result<ServerCertVerified, rustls::Error> {
        let got = sha256(end_entity.as_ref());
        *self.seen.lock().unwrap() = Some(got);
        match self.sha256 {
            Some(want) if want != got => Err(rustls::Error::General(NOT_CONFIRMED.to_owned())),
            _ => Ok(ServerCertVerified::assertion()),
        }
    }

    fn verify_tls12_signature(&self, message: &[u8], cert: &pki_types::CertificateDer<'_>, dss: &DigitallySignedStruct)
                              -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &provider().signature_verification_algorithms)
    }

    fn verify_tls13_signature(&self, message: &[u8], cert: &pki_types::CertificateDer<'_>, dss: &DigitallySignedStruct)
                              -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &provider().signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        provider().signature_verification_algorithms.supported_schemes()
    }
}

fn provider() -> rustls::crypto::CryptoProvider {
    rustls::crypto::ring::default_provider()
}

fn tls_config(sha256: Option<[u8; 32]>, seen: Arc<Mutex<Option<[u8; 32]>>>) -> Result<rustls::ClientConfig> {
    Ok(rustls::ClientConfig::builder_with_provider(Arc::new(provider()))
        .with_safe_default_protocol_versions()?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(Pinned { sha256, seen }))
        .with_no_client_auth())
}

/// The fingerprint of the certificate the server at `addr` shows (`name`: what it is called, for TLS).
pub fn fetch_fingerprint(addr: std::net::SocketAddr, name: &str) -> Result<String> {
    let seen = Arc::new(Mutex::new(None));
    let cfg = Arc::new(tls_config(None, Arc::clone(&seen))?);
    let server_name = pki_types::ServerName::try_from(name.to_owned()).map_err(|e| anyhow!("{name}: {e}"))?;
    let mut tcp = std::net::TcpStream::connect_timeout(&addr, Duration::from_secs(5)).with_context(|| format!("reach {addr}"))?;
    tcp.set_read_timeout(Some(Duration::from_secs(8)))?;
    tcp.set_write_timeout(Some(Duration::from_secs(8)))?;
    let mut conn = rustls::ClientConnection::new(cfg, server_name)?;
    while conn.is_handshaking() {
        conn.complete_io(&mut tcp).with_context(|| format!("TLS with {addr}"))?;
    }
    let sha = seen.lock().unwrap().context("the server showed no certificate")?;
    Ok(format_fingerprint(&sha))
}

// --- the API ---------------------------------------------------------------------------------------------

/// Percent-encoding for a part of a URL.
pub fn enc(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn check_guest(guest: &str) -> Result<()> {
    if guest != "qemu" && guest != "lxc" {
        bail!("a guest is \"qemu\" or \"lxc\", not {guest:?}");
    }
    Ok(())
}

/// A server, reached at `addr`, with its token and confirmed certificate.
pub struct Api {
    addr: std::net::SocketAddr,
    /// The name it was given by (for TLS, and the Host header).
    host: String,
    auth: String,
    sha256: [u8; 32],
    http: reqwest::blocking::Client,
}

/// A guest of the server.
#[derive(Debug, Clone, PartialEq)]
pub struct Guest {
    pub vmid: u32,
    pub name: String,
    pub node: String,
    /// "qemu" or "lxc".
    pub guest: String,
    /// "running", "stopped", …
    pub status: String,
}

impl Api {
    pub fn new(addr: std::net::SocketAddr, host: &str, token_id: &str, token_secret: &str, fingerprint: &str) -> Result<Self> {
        let sha256 = parse_fingerprint(fingerprint)?;
        if !token_id.contains('!') || token_id.chars().any(|c| c.is_whitespace() || c == '=') {
            bail!("an API token's ID looks like \"user@pam!name\"");
        }
        if token_secret.trim().is_empty() || token_secret.chars().any(char::is_whitespace) {
            bail!("the API token's secret is missing");
        }
        let cfg = tls_config(Some(sha256), Arc::new(Mutex::new(None)))?;
        let http = reqwest::blocking::Client::builder()
            .use_preconfigured_tls(cfg)
            // Reach the very address checked to be on this network, whatever the name resolves to later.
            .resolve(host, addr)
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(20))
            .user_agent(format!("Portlight-agent/{}", pl_proto::VERSION))
            .build()?;
        Ok(Self { addr, host: host.to_owned(), auth: format!("PVEAPIToken={token_id}={}", token_secret.trim()), sha256, http })
    }

    fn url(&self, path: &str) -> String {
        let host = if self.host.contains(':') { format!("[{}]", self.host) } else { self.host.clone() };
        format!("https://{host}:{}/api2/json{path}", self.addr.port())
    }

    fn call(&self, request: reqwest::blocking::RequestBuilder) -> Result<Value> {
        let response = request.header("Authorization", &self.auth).send().map_err(|e| {
            let chain = format!("{:#}", anyhow::Error::from(e));
            if chain.contains(NOT_CONFIRMED) {
                anyhow!("{NOT_CONFIRMED}: it may have been renewed; check its fingerprint again")
            } else {
                anyhow!("could not reach the Proxmox server: {chain}")
            }
        })?;
        let status = response.status();
        let body = response.text().unwrap_or_default();
        let parsed: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
        if !status.is_success() {
            let said = parsed["message"].as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned)
                .or_else(|| status.canonical_reason().map(str::to_owned))
                .unwrap_or_default();
            return Err(match status.as_u16() {
                401 => anyhow!("the API token was not accepted (401): check its ID and secret"),
                403 => anyhow!("the API token may not do this (403 {said}): it needs {NEEDS}"),
                code => anyhow!("Proxmox answered {code}: {said}"),
            });
        }
        Ok(parsed["data"].clone())
    }

    fn get(&self, path: &str) -> Result<Value> {
        self.call(self.http.get(self.url(path)))
    }

    fn post(&self, path: &str, form: &[(&str, &str)]) -> Result<Value> {
        self.call(self.http.post(self.url(path)).form(form))
    }

    /// Proxmox's version ("9.1.1"): the token and the certificate work.
    pub fn version(&self) -> Result<String> {
        let v = self.get("/version")?;
        Ok(v["version"].as_str().unwrap_or("?").to_owned())
    }

    /// The guests the token sees (templates left out), by number.
    pub fn guests(&self) -> Result<Vec<Guest>> {
        let data = self.get("/cluster/resources?type=vm")?;
        let mut out: Vec<Guest> = data
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default()
            .iter()
            .filter(|g| g["template"].as_u64().unwrap_or(0) == 0)
            .filter_map(|g| {
                Some(Guest {
                    vmid: g["vmid"].as_u64()? as u32,
                    name: g["name"].as_str().unwrap_or("").to_owned(),
                    node: g["node"].as_str()?.to_owned(),
                    guest: g["type"].as_str()?.to_owned(),
                    status: g["status"].as_str().unwrap_or("unknown").to_owned(),
                })
            })
            .filter(|g| g.guest == "qemu" || g.guest == "lxc")
            .collect();
        out.sort_by_key(|g| g.vmid);
        Ok(out)
    }

    /// The network cards' MAC addresses in a guest's settings (net0, net1, …), lower case.
    pub fn macs(&self, node: &str, guest: &str, vmid: u32) -> Result<Vec<String>> {
        check_guest(guest)?;
        let config = self.get(&format!("/nodes/{}/{guest}/{vmid}/config", enc(node)))?;
        let mut macs: Vec<(u32, String)> = config
            .as_object()
            .map(|o| {
                o.iter()
                    .filter_map(|(k, v)| {
                        let n: u32 = k.strip_prefix("net")?.parse().ok()?;
                        Some((n, find_mac(v.as_str()?)?))
                    })
                    .collect()
            })
            .unwrap_or_default();
        macs.sort();
        Ok(macs.into_iter().map(|(_, m)| m).collect())
    }

    /// Start, shut down, stop or restart a guest; Proxmox's task for it.
    pub fn power(&self, node: &str, guest: &str, vmid: u32, action: &str) -> Result<String> {
        check_guest(guest)?;
        if !matches!(action, "start" | "shutdown" | "stop" | "reboot") {
            bail!("unknown action {action:?}");
        }
        let task = self.post(&format!("/nodes/{}/{guest}/{vmid}/status/{action}", enc(node)), &[])?;
        Ok(task.as_str().unwrap_or("").to_owned())
    }

    /// A console of a running guest: what its WebSocket is opened with (the path, with the console's own
    /// port and ticket) and the VNC password for it. Proxmox takes the API token here (measured, PVE 9.1).
    pub fn vncproxy(&self, node: &str, guest: &str, vmid: u32) -> Result<(String, String)> {
        check_guest(guest)?;
        let mut form = vec![("websocket", "1")];
        if guest == "qemu" {
            form.push(("generate-password", "1")); // a random password, not the ticket's predictable start
        }
        let data = self.post(&format!("/nodes/{}/{guest}/{vmid}/vncproxy", enc(node)), &form)?;
        let port = match &data["port"] {
            Value::String(s) => s.parse::<u16>().ok(),
            v => v.as_u64().and_then(|p| u16::try_from(p).ok()),
        }
        .context("Proxmox gave the console no port")?;
        let ticket = data["ticket"].as_str().context("Proxmox gave the console no ticket")?;
        let password = data["password"].as_str().filter(|p| !p.is_empty()).unwrap_or(ticket).to_owned();
        let path = format!("/api2/json/nodes/{}/{guest}/{vmid}/vncwebsocket?port={port}&vncticket={}", enc(node), enc(ticket));
        Ok((path, password))
    }

    /// A TLS connection to the server for the console (its certificate checked as for the API), with the
    /// Host and Authorization the WebSocket's opening needs.
    pub async fn console_connection(&self) -> Result<(tokio_rustls::client::TlsStream<tokio::net::TcpStream>, String, String)> {
        let cfg = tls_config(Some(self.sha256), Arc::new(Mutex::new(None)))?;
        let tcp = tokio::time::timeout(Duration::from_secs(5), tokio::net::TcpStream::connect(self.addr))
            .await
            .map_err(|_| anyhow!("{}: no answer", self.addr))?
            .with_context(|| format!("reach {}", self.addr))?;
        tcp.set_nodelay(true)?;
        let name = pki_types::ServerName::try_from(self.host.clone()).map_err(|e| anyhow!("{}: {e}", self.host))?;
        let tls = tokio_rustls::TlsConnector::from(Arc::new(cfg)).connect(name, tcp).await.map_err(|e| {
            if e.to_string().contains(NOT_CONFIRMED) { anyhow!("{NOT_CONFIRMED}: check its fingerprint again") } else { anyhow!("TLS: {e}") }
        })?;
        let host = if self.host.contains(':') { format!("[{}]:{}", self.host, self.addr.port()) } else { format!("{}:{}", self.host, self.addr.port()) };
        Ok((tls, host, self.auth.clone()))
    }
}

/// The first MAC address in a guest's network setting ("virtio=BC:24:11:…,bridge=vmbr0" for a VM,
/// "name=eth0,…,hwaddr=BC:24:11:…" for a container), lower case.
pub fn find_mac(setting: &str) -> Option<String> {
    setting
        .split([',', '='])
        .map(str::trim)
        .find(|p| p.len() == 17 && p.split(':').count() == 6 && p.split(':').all(|h| h.len() == 2 && h.chars().all(|c| c.is_ascii_hexdigit())))
        .map(str::to_ascii_lowercase)
}

/// Guests' MAC addresses, kept a while (a list asks for each guest's settings).
pub fn macs_cached(api: &Api, server: &str, g: &Guest) -> Vec<String> {
    type Cache = Mutex<HashMap<(String, u32), (Instant, Vec<String>)>>;
    static CACHE: OnceLock<Cache> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    let key = (server.to_owned(), g.vmid);
    if let Some((at, macs)) = cache.lock().unwrap().get(&key)
        && at.elapsed() < Duration::from_secs(600)
    {
        return macs.clone();
    }
    let macs = api.macs(&g.node, &g.guest, g.vmid).unwrap_or_default();
    cache.lock().unwrap().insert(key, (Instant::now(), macs.clone()));
    macs
}

/// A guest as the app gets it.
pub fn guest_json(g: &Guest, macs: &[String]) -> Value {
    json!({"vmid": g.vmid, "name": g.name, "node": g.node, "guest": g.guest, "status": g.status, "macs": macs})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprints_read_as_the_owner_pastes_them() {
        let sha = sha256(b"certificate");
        let shown = format_fingerprint(&sha);
        assert_eq!(shown.len(), 95);
        assert_eq!(parse_fingerprint(&shown).unwrap(), sha);
        assert_eq!(parse_fingerprint(&shown.replace(':', "").to_lowercase()).unwrap(), sha);
        assert!(parse_fingerprint("AB:CD").is_err());
    }

    #[test]
    fn macs_are_found_in_the_network_settings() {
        assert_eq!(find_mac("virtio=BC:24:11:0A:0B:0C,bridge=vmbr0,firewall=1").as_deref(), Some("bc:24:11:0a:0b:0c"));
        assert_eq!(find_mac("name=eth0,bridge=vmbr0,hwaddr=BC:24:11:AA:BB:CC,ip=dhcp,type=veth").as_deref(),
                   Some("bc:24:11:aa:bb:cc"));
        assert_eq!(find_mac("bridge=vmbr0"), None);
    }

    #[test]
    fn url_parts_are_encoded() {
        assert_eq!(enc("PVEVNC:6A1B+c/d="), "PVEVNC%3A6A1B%2Bc%2Fd%3D");
        assert_eq!(enc("pve-1"), "pve-1");
    }

    #[test]
    fn a_token_must_look_like_one() {
        let addr: std::net::SocketAddr = "192.0.2.1:8006".parse().unwrap();
        let fp = format_fingerprint(&sha256(b"x"));
        assert!(Api::new(addr, "192.0.2.1", "root@pam", "s", &fp).is_err());
        assert!(Api::new(addr, "192.0.2.1", "root@pam!portlight", "", &fp).is_err());
        assert!(Api::new(addr, "192.0.2.1", "root@pam!portlight", "1234-abcd", &fp).is_ok());
    }

    /// A server with a certificate of its own: its fingerprint is read, and a pinned connection takes only it.
    #[test]
    fn only_the_confirmed_certificate_is_taken() {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let cert = rcgen::generate_simple_self_signed(vec!["localhost".to_owned()]).unwrap();
        let der = cert.cert.der().clone();
        let key = pki_types::PrivateKeyDer::Pkcs8(cert.signing_key.serialize_der().into());
        let server_cfg = Arc::new(
            rustls::ServerConfig::builder_with_provider(Arc::new(provider()))
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_no_client_auth()
                .with_single_cert(vec![der.clone()], key)
                .unwrap(),
        );
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for s in listener.incoming().take(2) {
                let Ok(mut s) = s else { continue };
                let mut conn = rustls::ServerConnection::new(Arc::clone(&server_cfg)).unwrap();
                let _ = conn.complete_io(&mut s);
                let _ = conn.complete_io(&mut s);
            }
        });
        let fp = fetch_fingerprint(addr, "localhost").unwrap();
        assert_eq!(fp, format_fingerprint(&sha256(der.as_ref())));

        // A pinned TLS client with another fingerprint refuses the server.
        let other = tls_config(Some(sha256(b"another")), Arc::new(Mutex::new(None))).unwrap();
        let mut tcp = std::net::TcpStream::connect(addr).unwrap();
        tcp.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut conn = rustls::ClientConnection::new(Arc::new(other), pki_types::ServerName::try_from("localhost").unwrap()).unwrap();
        let mut failed = None;
        while conn.is_handshaking() {
            if let Err(e) = conn.complete_io(&mut tcp) {
                failed = Some(e.to_string());
                break;
            }
        }
        assert!(failed.unwrap_or_default().contains(NOT_CONFIRMED));
    }
}
