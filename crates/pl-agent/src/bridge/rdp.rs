//! The bridge's RDP client (M11, his choice of 23/11/2026: «Στη γέφυρα»): a computer of this network without the
//! agent (Windows' own Remote Desktop, GNOME's) reached with its own user name and password (NLA), its certificate
//! held against the fingerprint the owner confirmed. IronRDP decodes its pictures; `console` sends them on to the
//! app as H.264, and the app's keys and mouse go to it as RDP input, as they came.
//!
//! Measured first (`M11-ΧΩΡΙΣ-ΒΟΗΘΟ-ΜΕΤΡΗΣΗ.md`): Windows 11 Pro wants NLA by default; with this IronRDP it sends
//! its classic bitmaps, decoded right (its sign-in screen, 1920×1080, first picture after 1.1 s).
//!
//! Its sound and clipboard come too (his choice of 25/11/2026, «Και τα τρία»; `M11-ΗΧΟΣ-ΠΡΟΧΕΙΡΟ-ΜΕΤΡΗΣΗ.md`): the
//! static channels `rdpsnd` (with `rdpdr`, without devices: IronRDP's own client and FreeRDP open the two together
//! for Windows to send sound) and `cliprdr`, see `sound` and `clip`.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use ironrdp_cliprdr::backend::CliprdrBackend;
use ironrdp_connector::{ClientConnector, ConnectionResult, Credentials, DesktopSize, ServerName};
use ironrdp_pdu::gcc::KeyboardType;
use ironrdp_pdu::input::fast_path::{FastPathInputEvent, KeyboardFlags};
use ironrdp_pdu::input::mouse::{MousePdu, PointerFlags};
use ironrdp_pdu::input::mouse_x::{MouseXPdu, PointerXFlags};
use ironrdp_pdu::rdp::capability_sets::MajorPlatformType;
use ironrdp_pdu::rdp::client_info::{PerformanceFlags, TimezoneInfo};
use ironrdp_rdpsnd::client::RdpsndClientHandler;
use ironrdp_server::{KeyboardEvent, MouseEvent};
use ironrdp_tokio::TokioFramed;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::{DigitallySignedStruct, SignatureScheme, pki_types};
use tokio::sync::mpsc::UnboundedSender;

use super::{clip, net, pve};
use crate::server::Inject;

/// Remote Desktop's port.
pub const PORT: u16 = 3389;
/// The longest a computer may take to let us in.
const TIMEOUT: Duration = Duration::from_secs(20);

pub type Tls = tokio_rustls::client::TlsStream<tokio::net::TcpStream>;

/// What a connection carries besides the screen: the computer's sound, its clipboard.
#[derive(Default)]
pub struct Channels {
    pub sound: Option<Box<dyn RdpsndClientHandler>>,
    pub clipboard: Option<Box<dyn CliprdrBackend>>,
}

/// A computer reached: its connection, and what RDP settled.
pub struct Connected {
    pub framed: TokioFramed<Tls>,
    pub result: ConnectionResult,
}

/// No Kerberos: NLA with the computer's own user name and password (NTLM) needs no authentication server.
struct NoNetwork;

impl ironrdp_async::NetworkClient for NoNetwork {
    async fn send(&mut self, _request: &ironrdp_connector::sspi::generator::NetworkRequest)
                  -> ironrdp_connector::ConnectorResult<Vec<u8>> {
        Err(ironrdp_connector::general_err!("no Kerberos: the bridge signs in with a user name and password"))
    }
}

/// The certificate a computer shows: kept, and held against `pinned` (its SHA-256) when there is one.
#[derive(Debug)]
struct Catch {
    pinned: Option<[u8; 32]>,
    seen: Mutex<Option<Vec<u8>>>,
}

impl ServerCertVerifier for Catch {
    fn verify_server_cert(&self, end_entity: &pki_types::CertificateDer<'_>, _: &[pki_types::CertificateDer<'_>],
                          _: &pki_types::ServerName<'_>, _: &[u8], _: pki_types::UnixTime)
                          -> Result<ServerCertVerified, rustls::Error> {
        *self.seen.lock().unwrap() = Some(end_entity.to_vec());
        match &self.pinned {
            Some(p) if pve::sha256(end_entity) != *p => Err(rustls::Error::General(
                "this computer's certificate is not the one you confirmed (it changed, or this is another computer)".into(),
            )),
            _ => Ok(ServerCertVerified::assertion()),
        }
    }

    fn verify_tls12_signature(&self, message: &[u8], cert: &pki_types::CertificateDer<'_>, dss: &DigitallySignedStruct)
                              -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss,
                                               &rustls::crypto::ring::default_provider().signature_verification_algorithms)
    }

    fn verify_tls13_signature(&self, message: &[u8], cert: &pki_types::CertificateDer<'_>, dss: &DigitallySignedStruct)
                              -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss,
                                               &rustls::crypto::ring::default_provider().signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        rustls::crypto::ring::default_provider().signature_verification_algorithms.supported_schemes()
    }
}

fn config(username: &str, password: &str, domain: &str, width: u16, height: u16, sound: bool) -> ironrdp_connector::Config {
    ironrdp_connector::Config {
        desktop_size: DesktopSize { width, height },
        desktop_scale_factor: 0,
        enable_tls: true,
        // NLA when there is a user name (Windows wants it by default); else the computer's own sign-in screen.
        enable_credssp: !username.is_empty(),
        credentials: Credentials::UsernamePassword { username: username.to_owned(), password: password.to_owned() },
        domain: (!domain.is_empty()).then(|| domain.to_owned()),
        client_build: 0,
        client_name: "portlight".to_owned(),
        keyboard_type: KeyboardType::IbmEnhanced,
        keyboard_subtype: 0,
        keyboard_functional_keys_count: 12,
        keyboard_layout: 0,
        ime_file_name: String::new(),
        bitmap: None,
        dig_product_id: String::new(),
        client_dir: String::new(),
        alternate_shell: String::new(),
        work_dir: String::new(),
        platform: MajorPlatformType::UNIX,
        hardware_id: None,
        request_data: None,
        autologon: false,
        // Without it the computer is told to play nothing to us (INFO_NOAUDIOPLAYBACK).
        enable_audio_playback: sound,
        performance_flags: PerformanceFlags::default(),
        license_cache: None,
        timezone_info: TimezoneInfo::default(),
        compression_type: None,
        enable_server_pointer: true,
        pointer_software_rendering: false,
        multitransport_flags: None,
    }
}

/// The address of a computer of this network (never one outside it), with its port.
fn reach(address: &str) -> Result<(String, std::net::SocketAddr)> {
    let (host, port) = net::split_address(address, PORT)?;
    let addr = net::on_own_network(&host, port)?;
    Ok((host, addr))
}

/// RDP's start (X.224) and TLS: the connector so far, the TLS connection, the certificate it showed.
async fn begin(addr: std::net::SocketAddr, host: &str, cfg: ironrdp_connector::Config, pinned: Option<[u8; 32]>, channels: Channels)
               -> Result<(ClientConnector, ironrdp_async::ShouldUpgrade, Tls, Vec<u8>)> {
    let tcp = tokio::time::timeout(TIMEOUT, tokio::net::TcpStream::connect(addr)).await
        .with_context(|| format!("{addr} did not answer"))?
        .with_context(|| format!("no Remote Desktop at {addr}"))?;
    let _ = tcp.set_nodelay(true);
    let mut framed = TokioFramed::new(tcp);
    let mut connector = ClientConnector::new(cfg, "0.0.0.0:0".parse()?);
    if let Some(handler) = channels.sound {
        connector = connector
            .with_static_channel(ironrdp_rdpsnd::client::Rdpsnd::new(handler))
            .with_static_channel(ironrdp_rdpdr::Rdpdr::new(Box::new(ironrdp_rdpdr::NoopRdpdrBackend), "portlight".to_owned()));
    }
    if let Some(backend) = channels.clipboard {
        connector = connector.with_static_channel(ironrdp_cliprdr::CliprdrClient::new(backend));
    }
    let should_upgrade = ironrdp_async::connect_begin(&mut framed, &mut connector).await
        .map_err(|e| anyhow::anyhow!("{}", plain(&e.to_string())))?;
    let catch = Arc::new(Catch { pinned, seen: Mutex::new(None) });
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut tls_cfg = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .dangerous()
        .with_custom_certificate_verifier(Arc::clone(&catch) as Arc<dyn ServerCertVerifier>)
        .with_no_client_auth();
    tls_cfg.resumption = rustls::client::Resumption::disabled();
    let name = pki_types::ServerName::try_from(host.to_owned()).unwrap_or_else(|_| pki_types::ServerName::try_from("rdp").expect("a name"));
    let tls = tokio_rustls::TlsConnector::from(Arc::new(tls_cfg)).connect(name, framed.into_inner_no_leftover()).await;
    let cert = catch.seen.lock().unwrap().clone();
    let tls = tls.context("TLS")?;
    Ok((connector, should_upgrade, tls, cert.context("the computer showed no certificate")?))
}

/// The SHA-256 fingerprint of the certificate a computer's Remote Desktop shows ("AB:CD:…"), and "host:port".
pub async fn fingerprint(address: &str) -> Result<(String, String)> {
    let (host, addr) = reach(address)?;
    // NLA asked for too: a computer that wants it refuses a start without it, before showing its certificate.
    let cfg = config("probe", "", "", 1024, 768, false);
    let (_, _, _, cert) = tokio::time::timeout(TIMEOUT, begin(addr, &host, cfg, None, Channels::default())).await
        .context("the computer did not answer")??;
    Ok((pve::format_fingerprint(&pve::sha256(&cert)), format!("{host}:{}", addr.port())))
}

/// Connect to a computer kept here: its certificate checked, signed in (NLA) with its user name and password, with
/// `channels` for its sound and clipboard.
#[allow(clippy::too_many_arguments)]
pub async fn connect(address: &str, fingerprint: &str, username: &str, password: &str, domain: &str, width: u16, height: u16,
                     channels: Channels) -> Result<Connected> {
    let (host, addr) = reach(address)?;
    let pinned = pve::parse_fingerprint(fingerprint)?;
    let cfg = config(username, password, domain, width, height, channels.sound.is_some());
    let connecting = async {
        let (mut connector, should_upgrade, tls, cert) = begin(addr, &host, cfg, Some(pinned), channels).await?;
        let key = public_key(&cert)?;
        let upgraded = ironrdp_async::mark_as_upgraded(should_upgrade, &mut connector);
        let mut framed = TokioFramed::new(tls);
        let result = ironrdp_async::connect_finalize(upgraded, connector, &mut framed, &mut NoNetwork, ServerName::new(host.clone()), key, None)
            .await
            .map_err(|e| anyhow::anyhow!("{}", plain(&e.to_string())))?;
        Ok::<_, anyhow::Error>(Connected { framed, result })
    };
    tokio::time::timeout(TIMEOUT, connecting).await.with_context(|| format!("{host} did not let us in within {} s", TIMEOUT.as_secs()))?
}

/// The certificate's public key, as NLA binds to it.
fn public_key(cert_der: &[u8]) -> Result<Vec<u8>> {
    use x509_cert::der::Decode as _;
    let cert = x509_cert::Certificate::from_der(cert_der).context("the computer's certificate")?;
    Ok(cert.tbs_certificate.subject_public_key_info.subject_public_key.as_bytes().context("no public key in the certificate")?.to_vec())
}

/// IronRDP's words, made the owner's: a wrong password or a computer that wants NLA.
fn plain(e: &str) -> String {
    let l = e.to_ascii_lowercase();
    if l.contains("logon") || l.contains("0x8009030c") || l.contains("logon_denied") || l.contains("access denied") {
        "the user name or password is not right for this computer".into()
    } else if l.contains("requires enhanced rdp security with credssp") || l.contains("hybrid") {
        "this computer wants a user name and password (NLA)".into()
    } else {
        e.to_owned()
    }
}

/// The app's keys and mouse, to the computer: RDP to RDP, as they came. A key waits while the app's copy is on its
/// way to the computer's clipboard (the app sends its clipboard, then Ctrl+V: the paste must find the new text).
pub struct RdpInject {
    pub tx: UnboundedSender<FastPathInputEvent>,
    pub at: (u16, u16),
    pub clip: Arc<clip::Clip>,
}

impl Inject for RdpInject {
    fn key(&mut self, event: KeyboardEvent) {
        let waited = self.clip.gate.wait();
        if waited > Duration::from_millis(1) {
            eprintln!("[bridge] a key waited {} ms for the app's copy", waited.as_millis());
        }
        let ext = |e: bool| if e { KeyboardFlags::EXTENDED } else { KeyboardFlags::empty() };
        let ev = match event {
            KeyboardEvent::Pressed { code, extended } => FastPathInputEvent::KeyboardEvent(ext(extended), code),
            KeyboardEvent::Released { code, extended } => FastPathInputEvent::KeyboardEvent(KeyboardFlags::RELEASE | ext(extended), code),
            KeyboardEvent::UnicodePressed(u) => FastPathInputEvent::UnicodeKeyboardEvent(KeyboardFlags::empty(), u),
            KeyboardEvent::UnicodeReleased(u) => FastPathInputEvent::UnicodeKeyboardEvent(KeyboardFlags::RELEASE, u),
            KeyboardEvent::Synchronize(flags) => FastPathInputEvent::SyncEvent(flags),
        };
        let _ = self.tx.send(ev);
    }

    fn mouse(&mut self, event: MouseEvent) {
        // The back and forward buttons go on to the computer as RDP's extended mouse event (they were dropped).
        let side = match event {
            MouseEvent::Button4Pressed => Some(PointerXFlags::BUTTON1 | PointerXFlags::DOWN),
            MouseEvent::Button4Released => Some(PointerXFlags::BUTTON1),
            MouseEvent::Button5Pressed => Some(PointerXFlags::BUTTON2 | PointerXFlags::DOWN),
            MouseEvent::Button5Released => Some(PointerXFlags::BUTTON2),
            _ => None,
        };
        if let Some(flags) = side {
            let _ = self.tx.send(FastPathInputEvent::MouseEventEx(MouseXPdu { flags, x_position: self.at.0, y_position: self.at.1 }));
            return;
        }
        let (flags, units) = match event {
            MouseEvent::Move { x, y } => {
                self.at = (x, y);
                (PointerFlags::MOVE, 0)
            }
            MouseEvent::LeftPressed => (PointerFlags::LEFT_BUTTON | PointerFlags::DOWN, 0),
            MouseEvent::LeftReleased => (PointerFlags::LEFT_BUTTON, 0),
            MouseEvent::RightPressed => (PointerFlags::RIGHT_BUTTON | PointerFlags::DOWN, 0),
            MouseEvent::RightReleased => (PointerFlags::RIGHT_BUTTON, 0),
            MouseEvent::MiddlePressed => (PointerFlags::MIDDLE_BUTTON_OR_WHEEL | PointerFlags::DOWN, 0),
            MouseEvent::MiddleReleased => (PointerFlags::MIDDLE_BUTTON_OR_WHEEL, 0),
            MouseEvent::VerticalScroll { value } => (PointerFlags::VERTICAL_WHEEL, value.clamp(-255, 255)),
            MouseEvent::Scroll { y, .. } => (PointerFlags::VERTICAL_WHEEL, (y.signum() * 120) as i16),
            MouseEvent::Button4Pressed | MouseEvent::Button4Released | MouseEvent::Button5Pressed
            | MouseEvent::Button5Released | MouseEvent::RelMove { .. } => return,
        };
        if flags.contains(PointerFlags::VERTICAL_WHEEL) && units == 0 {
            return;
        }
        let _ = self.tx.send(FastPathInputEvent::MouseEvent(MousePdu {
            flags,
            number_of_wheel_rotation_units: units,
            x_position: self.at.0,
            y_position: self.at.1,
        }));
    }
}

/// The computer's pointer (RGBA, top row first) as the console's picture keeps it (BGRA).
pub fn pointer_bgra(rgba: &[u8]) -> Vec<u8> {
    let mut v = rgba.to_vec();
    for px in v.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
    }
    v
}

/// What a computer kept here must have before it is tried. Without a user name there is no NLA: the computer's
/// own sign-in screen shows (Windows wants NLA unless it was turned off there, and says so).
pub fn check(kind: &str, address: &str) -> Result<()> {
    if kind != "rdp" {
        bail!("a computer without the agent is reached by Remote Desktop (\"rdp\") or VNC (\"vnc\"), not \"{kind}\"");
    }
    if address.trim().is_empty() {
        bail!("no address");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_and_the_mouse_go_on_as_they_came() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut i = RdpInject { tx, at: (0, 0), clip: Arc::new(clip::Clip::default()) };
        i.key(KeyboardEvent::Pressed { code: 0x1E, extended: false });
        i.key(KeyboardEvent::Released { code: 0x48, extended: true });
        i.mouse(MouseEvent::Move { x: 10, y: 20 });
        i.mouse(MouseEvent::LeftPressed);
        i.mouse(MouseEvent::VerticalScroll { value: -120 });
        i.mouse(MouseEvent::VerticalScroll { value: 0 });
        match rx.try_recv().unwrap() {
            FastPathInputEvent::KeyboardEvent(f, 0x1E) => assert!(f.is_empty()),
            other => panic!("{other:?}"),
        }
        match rx.try_recv().unwrap() {
            FastPathInputEvent::KeyboardEvent(f, 0x48) => assert_eq!(f, KeyboardFlags::RELEASE | KeyboardFlags::EXTENDED),
            other => panic!("{other:?}"),
        }
        let mouse = |e| match e {
            FastPathInputEvent::MouseEvent(m) => (m.flags, m.number_of_wheel_rotation_units, m.x_position, m.y_position),
            other => panic!("{other:?}"),
        };
        assert_eq!(mouse(rx.try_recv().unwrap()), (PointerFlags::MOVE, 0, 10, 20));
        assert_eq!(mouse(rx.try_recv().unwrap()), (PointerFlags::LEFT_BUTTON | PointerFlags::DOWN, 0, 10, 20));
        assert_eq!(mouse(rx.try_recv().unwrap()), (PointerFlags::VERTICAL_WHEEL, -120, 10, 20));
        assert!(rx.try_recv().is_err(), "no wheel event for no turn");
    }

    #[test]
    fn errors_are_said_plainly() {
        assert_eq!(plain("CredSSP: SEC_E_LOGON_DENIED (0x8009030C)"), "the user name or password is not right for this computer");
        assert_eq!(plain("negotiation failure: server requires Enhanced RDP Security with CredSSP"),
                   "this computer wants a user name and password (NLA)");
        assert!(check("ssh", "a").is_err() && check("rdp", " ").is_err() && check("rdp", "a").is_ok());
        assert_eq!(pointer_bgra(&[1, 2, 3, 4]), [3, 2, 1, 4]);
    }
}
