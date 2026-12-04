//! The clipboard of a computer without the agent (his choice of 25/11/2026, «Και τα τρία»): text, both ways, with
//! the bridge between the app and the computer (`M11-ΗΧΟΣ-ΠΡΟΧΕΙΡΟ-ΜΕΤΡΗΣΗ.md`).
//!
//! Two clipboard channels meet here: the app's (the bridge's RDP server is the server of it, `AppSide`) and the
//! computer's (the bridge's RDP client is the client of it, `ComputerSide`). As with the agent's own clipboard, the
//! text goes over at once both ways, so a paste never waits on the network:
//!
//! - the app copied → its text is fetched now, kept here, and offered to the computer; the app's keys wait
//!   (`gate`) until the computer has taken the offer, so a Ctrl+V right after finds the new text;
//! - the computer copied → its text is fetched now, kept here, and offered to the app.
//!
//! The app needs nothing new: its core opens the clipboard channel with every screen.
//!
//! A computer's VNC server (25/11/2026) has no clipboard channel: its side is RFB's own text messages
//! (`Clip::for_vnc`, `computer_copied`), the app's text sent at once, in order before the keys that follow.

use std::sync::{Arc, Mutex};

use ironrdp_cliprdr::backend::{ClipboardMessage, CliprdrBackend, CliprdrBackendFactory};
use ironrdp_cliprdr::pdu::{
    ClipboardFormat, ClipboardFormatId, ClipboardGeneralCapabilityFlags, FileContentsRequest, FileContentsResponse,
    FormatDataRequest, FormatDataResponse, LockDataId, OwnedFormatDataResponse,
};
use ironrdp_server::{ServerEvent, ServerEventSender};
use tokio::sync::mpsc::UnboundedSender;

use super::rfb;
use super::ws::Out;
use crate::paste_gate::PasteGate;

/// More than this is not taken (8 MB of text, 16 MB as UTF-16): a clipboard this big is a mistake, not a copy.
const MAX_TEXT_BYTES: usize = 16 << 20;

/// One console's clipboard, shared by its two sides.
pub struct Clip {
    inner: Mutex<Inner>,
    /// The app's keys wait here while its copy is on its way to the computer.
    pub gate: PasteGate,
}

#[derive(Default)]
struct Inner {
    /// To the app, through the bridge's RDP server.
    to_app: Option<UnboundedSender<ServerEvent>>,
    /// To the computer: the console's loop sends it on the clipboard channel.
    to_computer: Option<UnboundedSender<ClipboardMessage>>,
    /// Or, a VNC server: its connection (RFB's text messages).
    vnc: Option<Out>,
    app_ready: bool,
    computer_ready: bool,
    /// The computer copied something before its channel was ready: fetched once it is.
    fetch_when_ready: bool,
    /// What the app copied, for the computer's paste.
    from_app: Option<String>,
    /// What the computer copied, for the app's paste.
    from_computer: Option<String>,
}

impl Default for Clip {
    fn default() -> Self {
        Self { inner: Mutex::new(Inner::default()), gate: PasteGate::new() }
    }
}

fn text_formats() -> Vec<ClipboardFormat> {
    vec![ClipboardFormat::new(ClipboardFormatId::CF_UNICODETEXT)]
}

fn has_text(formats: &[ClipboardFormat]) -> bool {
    formats.iter().any(|f| f.id == ClipboardFormatId::CF_UNICODETEXT)
}

/// A side's answer to a paste: the text kept for it, or a refusal.
fn answer(request: &FormatDataRequest, kept: Option<String>) -> OwnedFormatDataResponse {
    match kept {
        Some(t) if request.format == ClipboardFormatId::CF_UNICODETEXT => OwnedFormatDataResponse::new_unicode_string(&t),
        _ => OwnedFormatDataResponse::new_error(),
    }
}

/// The text of a side's answer, unless it refused or it is too big.
fn text_of(response: &FormatDataResponse<'_>) -> Option<String> {
    if response.is_error() || response.data().len() > MAX_TEXT_BYTES {
        return None;
    }
    response.to_unicode_string().ok()
}

impl Clip {
    /// `to_computer`: where the computer's side sends (the console's loop).
    pub fn new(to_computer: UnboundedSender<ClipboardMessage>) -> Arc<Self> {
        let clip = Self::default();
        clip.inner.lock().unwrap().to_computer = Some(to_computer);
        Arc::new(clip)
    }

    /// A VNC server's side: its clipboard is there from the start.
    pub fn for_vnc(out: Out) -> Arc<Self> {
        let clip = Self::default();
        {
            let mut i = clip.inner.lock().unwrap();
            i.vnc = Some(out);
            i.computer_ready = true;
        }
        Arc::new(clip)
    }

    /// Something was copied on the VNC server: kept, and offered to the app.
    pub fn computer_copied(&self, text: String) {
        let offer = {
            let mut i = self.inner.lock().unwrap();
            i.from_computer = Some(text);
            i.app_ready
        };
        if offer {
            self.to_app(ClipboardMessage::SendInitiateCopy(text_formats()));
        }
    }

    fn to_app(&self, message: ClipboardMessage) {
        if let Some(s) = self.inner.lock().unwrap().to_app.as_ref() {
            let _ = s.send(ServerEvent::Clipboard(message));
        }
    }

    fn to_computer(&self, message: ClipboardMessage) {
        if let Some(s) = self.inner.lock().unwrap().to_computer.as_ref() {
            let _ = s.send(message);
        }
    }
}

/// `Arc<Clip>` behind the Debug the backend traits ask for.
struct Handle(Arc<Clip>);

impl std::fmt::Debug for Handle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("clipboard")
    }
}

// --- the app's side: the bridge's RDP server is the clipboard's server -------------------------------------------

/// Builds the app's side of the clipboard (one per console: its RDP server is its own).
pub struct AppSide(pub Arc<Clip>);

impl ServerEventSender for AppSide {
    fn set_sender(&mut self, sender: UnboundedSender<ServerEvent>) {
        self.0.inner.lock().unwrap().to_app = Some(sender);
    }
}

impl CliprdrBackendFactory for AppSide {
    fn build_cliprdr_backend(&self) -> Box<dyn CliprdrBackend> {
        Box::new(AppBackend(Handle(Arc::clone(&self.0))))
    }
}

impl ironrdp_server::CliprdrServerFactory for AppSide {}

#[derive(Debug)]
struct AppBackend(Handle);

impl CliprdrBackend for AppBackend {
    fn temporary_directory(&self) -> &str {
        "/tmp"
    }

    fn client_capabilities(&self) -> ClipboardGeneralCapabilityFlags {
        ClipboardGeneralCapabilityFlags::USE_LONG_FORMAT_NAMES
    }

    /// The app's channel is ready: what the computer copied before is offered now.
    fn on_ready(&mut self) {
        let clip = &self.0.0;
        let offer = {
            let mut i = clip.inner.lock().unwrap();
            i.app_ready = true;
            i.from_computer.is_some()
        };
        if offer {
            clip.to_app(ClipboardMessage::SendInitiateCopy(text_formats()));
        }
    }

    fn on_request_format_list(&mut self) {
        let clip = &self.0.0;
        if clip.inner.lock().unwrap().from_computer.is_some() {
            clip.to_app(ClipboardMessage::SendInitiateCopy(text_formats()));
        }
    }

    fn on_process_negotiated_capabilities(&mut self, _capabilities: ClipboardGeneralCapabilityFlags) {}

    /// The app copied something: its text is fetched at once, and its keys wait for it.
    fn on_remote_copy(&mut self, available_formats: &[ClipboardFormat]) {
        if has_text(available_formats) {
            let clip = &self.0.0;
            clip.gate.close();
            clip.to_app(ClipboardMessage::SendInitiatePaste(ClipboardFormatId::CF_UNICODETEXT));
        }
    }

    /// The app pastes: what the computer copied.
    fn on_format_data_request(&mut self, request: FormatDataRequest) {
        let clip = &self.0.0;
        let kept = clip.inner.lock().unwrap().from_computer.clone();
        clip.to_app(ClipboardMessage::SendFormatData(answer(&request, kept)));
    }

    /// The app's text came: kept, and offered to the computer (the keys go on once it took the offer).
    fn on_format_data_response(&mut self, response: FormatDataResponse<'_>) {
        let clip = &self.0.0;
        let Some(t) = text_of(&response) else {
            clip.gate.open();
            return;
        };
        let (offer, vnc) = {
            let mut i = clip.inner.lock().unwrap();
            i.from_app = Some(t.clone());
            (i.computer_ready, i.vnc.clone())
        };
        if let Some(out) = vnc {
            // Before any key that follows, on the same connection: the paste finds it.
            out.send(&rfb::client_cut_text(&t));
            clip.gate.open();
        } else if offer {
            clip.to_computer(ClipboardMessage::SendInitiateCopy(text_formats()));
        } else {
            // Not ready yet: it is offered once the computer asks what this side holds.
            clip.gate.open();
        }
    }

    fn on_file_contents_request(&mut self, _request: FileContentsRequest) {}

    fn on_file_contents_response(&mut self, _response: FileContentsResponse<'_>) {}

    fn on_lock(&mut self, _data_id: LockDataId) {}

    fn on_unlock(&mut self, _data_id: LockDataId) {}
}

ironrdp_core::impl_as_any!(AppBackend);

// --- the computer's side: the bridge's RDP client is the clipboard's client --------------------------------------

/// The computer's side of the clipboard, for `rdp::Channels`.
pub fn computer_side(clip: &Arc<Clip>) -> Box<dyn CliprdrBackend> {
    Box::new(ComputerBackend(Handle(Arc::clone(clip))))
}

#[derive(Debug)]
struct ComputerBackend(Handle);

impl CliprdrBackend for ComputerBackend {
    fn temporary_directory(&self) -> &str {
        "/tmp"
    }

    fn client_capabilities(&self) -> ClipboardGeneralCapabilityFlags {
        ClipboardGeneralCapabilityFlags::USE_LONG_FORMAT_NAMES
    }

    /// The computer took this side's first list: the channel is ready (and its earlier copy is fetched now).
    fn on_ready(&mut self) {
        let clip = &self.0.0;
        let fetch = {
            let mut i = clip.inner.lock().unwrap();
            i.computer_ready = true;
            std::mem::take(&mut i.fetch_when_ready)
        };
        if fetch {
            clip.to_computer(ClipboardMessage::SendInitiatePaste(ClipboardFormatId::CF_UNICODETEXT));
        }
    }

    /// The computer asks what this side holds (at the start): the app's text, or nothing.
    fn on_request_format_list(&mut self) {
        let clip = &self.0.0;
        let formats = if clip.inner.lock().unwrap().from_app.is_some() { text_formats() } else { Vec::new() };
        clip.to_computer(ClipboardMessage::SendInitiateCopy(formats));
    }

    /// The computer took (or refused) the offer of the app's text: the app's keys go on.
    fn on_format_list_response(&mut self, _ok: bool) {
        self.0.0.gate.open();
    }

    fn on_process_negotiated_capabilities(&mut self, _capabilities: ClipboardGeneralCapabilityFlags) {}

    /// The computer copied something: its text is fetched at once (once the channel is ready: asking before is
    /// refused, see the app core's clipboard).
    fn on_remote_copy(&mut self, available_formats: &[ClipboardFormat]) {
        let clip = &self.0.0;
        if !has_text(available_formats) {
            // Something else (a picture, files): the text copied before is no longer what it holds.
            clip.inner.lock().unwrap().from_computer = None;
            return;
        }
        let ready = {
            let mut i = clip.inner.lock().unwrap();
            i.fetch_when_ready = !i.computer_ready;
            i.computer_ready
        };
        if ready {
            clip.to_computer(ClipboardMessage::SendInitiatePaste(ClipboardFormatId::CF_UNICODETEXT));
        }
    }

    /// The computer pastes: what the app copied.
    fn on_format_data_request(&mut self, request: FormatDataRequest) {
        let clip = &self.0.0;
        let kept = clip.inner.lock().unwrap().from_app.clone();
        clip.to_computer(ClipboardMessage::SendFormatData(answer(&request, kept)));
    }

    /// The computer's text came: kept, and offered to the app.
    fn on_format_data_response(&mut self, response: FormatDataResponse<'_>) {
        let clip = &self.0.0;
        let Some(t) = text_of(&response) else { return };
        let offer = {
            let mut i = clip.inner.lock().unwrap();
            i.from_computer = Some(t);
            i.app_ready
        };
        if offer {
            clip.to_app(ClipboardMessage::SendInitiateCopy(text_formats()));
        }
    }

    fn on_file_contents_request(&mut self, _request: FileContentsRequest) {}

    fn on_file_contents_response(&mut self, _response: FileContentsResponse<'_>) {}

    fn on_lock(&mut self, _data_id: LockDataId) {}

    fn on_unlock(&mut self, _data_id: LockDataId) {}
}

ironrdp_core::impl_as_any!(ComputerBackend);

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

    use super::*;

    struct Sides {
        clip: Arc<Clip>,
        app: Box<dyn CliprdrBackend>,
        computer: Box<dyn CliprdrBackend>,
        to_app: UnboundedReceiver<ServerEvent>,
        to_computer: UnboundedReceiver<ClipboardMessage>,
    }

    fn sides() -> Sides {
        let (tx, to_computer) = unbounded_channel();
        let clip = Clip::new(tx);
        let mut factory = AppSide(Arc::clone(&clip));
        let (tx, to_app) = unbounded_channel();
        factory.set_sender(tx);
        let app = factory.build_cliprdr_backend();
        let computer = computer_side(&clip);
        Sides { clip, app, computer, to_app, to_computer }
    }

    fn app_message(s: &mut Sides) -> ClipboardMessage {
        match s.to_app.try_recv() {
            Ok(ServerEvent::Clipboard(m)) => m,
            Ok(_) => panic!("not a clipboard event"),
            Err(e) => panic!("nothing for the app: {e}"),
        }
    }

    fn data_text(m: ClipboardMessage) -> String {
        match m {
            ClipboardMessage::SendFormatData(d) => d.to_unicode_string().unwrap(),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_apps_copy_goes_to_the_computer_and_keys_wait_for_it() {
        let mut s = sides();
        // The computer's channel starts: this side holds nothing yet.
        s.computer.on_request_format_list();
        assert!(matches!(s.to_computer.try_recv(), Ok(ClipboardMessage::SendInitiateCopy(f)) if f.is_empty()));
        s.computer.on_ready();
        s.app.on_ready();

        // The app copied: its text is asked for at once, and the gate closes.
        s.app.on_remote_copy(&text_formats());
        assert!(matches!(app_message(&mut s), ClipboardMessage::SendInitiatePaste(f) if f == ClipboardFormatId::CF_UNICODETEXT));
        let start = std::time::Instant::now();
        s.app.on_format_data_response(OwnedFormatDataResponse::new_unicode_string("Γεια σου, Windows"));
        assert!(matches!(s.to_computer.try_recv(), Ok(ClipboardMessage::SendInitiateCopy(f)) if has_text(&f)));
        // Until the computer takes the offer, a key waits.
        let clip = Arc::clone(&s.clip);
        let opener = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            clip.gate.open();
        });
        let waited = s.clip.gate.wait();
        opener.join().unwrap();
        assert!(waited >= Duration::from_millis(40) && start.elapsed() < Duration::from_millis(700), "{waited:?}");

        // The computer pastes: it gets the app's text.
        s.computer.on_format_data_request(FormatDataRequest { format: ClipboardFormatId::CF_UNICODETEXT });
        assert_eq!(data_text(s.to_computer.try_recv().unwrap()), "Γεια σου, Windows");
        // Taking the offer opens the gate.
        s.clip.gate.close();
        s.computer.on_format_list_response(true);
        assert!(s.clip.gate.wait() < Duration::from_millis(5));
    }

    #[test]
    fn the_computers_copy_goes_to_the_app() {
        let mut s = sides();
        // Copied on the computer before its channel was ready: fetched once it is.
        s.computer.on_remote_copy(&text_formats());
        assert!(s.to_computer.try_recv().is_err(), "nothing asked before the channel is ready");
        s.computer.on_ready();
        assert!(matches!(s.to_computer.try_recv(), Ok(ClipboardMessage::SendInitiatePaste(_))));
        // Its text came before the app was ready: offered when it is.
        s.computer.on_format_data_response(OwnedFormatDataResponse::new_unicode_string("from Windows"));
        assert!(s.to_app.try_recv().is_err());
        s.app.on_ready();
        assert!(matches!(app_message(&mut s), ClipboardMessage::SendInitiateCopy(f) if has_text(&f)));
        // The app pastes it.
        s.app.on_format_data_request(FormatDataRequest { format: ClipboardFormatId::CF_UNICODETEXT });
        assert_eq!(data_text(app_message(&mut s)), "from Windows");
        // A picture copied on the computer: no text for the app any more.
        s.computer.on_remote_copy(&[ClipboardFormat::new(ClipboardFormatId::CF_DIB)]);
        s.app.on_format_data_request(FormatDataRequest { format: ClipboardFormatId::CF_UNICODETEXT });
        assert!(matches!(app_message(&mut s), ClipboardMessage::SendFormatData(d) if d.is_error()));
    }

    #[test]
    fn a_vnc_servers_clipboard_goes_both_ways() {
        let (tx, mut wire) = unbounded_channel();
        let clip = Clip::for_vnc(Out::plain(tx));
        let mut factory = AppSide(Arc::clone(&clip));
        let (tx, mut to_app) = unbounded_channel();
        factory.set_sender(tx);
        let mut app = factory.build_cliprdr_backend();
        // Copied there before the app was ready: offered once it is.
        clip.computer_copied("from VNC".into());
        assert!(to_app.try_recv().is_err());
        app.on_ready();
        assert!(matches!(to_app.try_recv(), Ok(ServerEvent::Clipboard(ClipboardMessage::SendInitiateCopy(f))) if has_text(&f)));
        app.on_format_data_request(FormatDataRequest { format: ClipboardFormatId::CF_UNICODETEXT });
        match to_app.try_recv() {
            Ok(ServerEvent::Clipboard(ClipboardMessage::SendFormatData(d))) => assert_eq!(d.to_unicode_string().unwrap(), "from VNC"),
            _ => panic!("no text for the app"),
        }
        // The app copied: its text is asked for, the keys wait, then it goes to the server as RFB text.
        app.on_remote_copy(&text_formats());
        assert!(matches!(to_app.try_recv(), Ok(ServerEvent::Clipboard(ClipboardMessage::SendInitiatePaste(_)))));
        app.on_format_data_response(OwnedFormatDataResponse::new_unicode_string("a\r\nb"));
        assert_eq!(wire.try_recv().unwrap(), rfb::client_cut_text("a\nb"));
        assert!(clip.gate.wait() < Duration::from_millis(5));
    }

    #[test]
    fn a_copy_before_the_computer_is_ready_waits_for_its_first_question() {
        let mut s = sides();
        s.app.on_ready();
        s.app.on_remote_copy(&text_formats());
        let _ = app_message(&mut s);
        s.app.on_format_data_response(OwnedFormatDataResponse::new_unicode_string("early"));
        // Nothing to wait for: the keys go on.
        assert!(s.clip.gate.wait() < Duration::from_millis(5));
        assert!(s.to_computer.try_recv().is_err());
        // The computer asks what this side holds: the app's text.
        s.computer.on_request_format_list();
        assert!(matches!(s.to_computer.try_recv(), Ok(ClipboardMessage::SendInitiateCopy(f)) if has_text(&f)));
        // A refused answer from the app opens the gate too.
        s.app.on_remote_copy(&text_formats());
        let _ = app_message(&mut s);
        s.app.on_format_data_response(OwnedFormatDataResponse::new_error());
        assert!(s.clip.gate.wait() < Duration::from_millis(5));
    }
}
