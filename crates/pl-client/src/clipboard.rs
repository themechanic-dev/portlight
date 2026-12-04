//! The shared clipboard, the app's side (M4; text for now).
//!
//! The remote computer copied something → its text is fetched at once and handed to the app (event
//! "clipboard"), which puts it on this computer's clipboard. The app copied something (it tells the core
//! with `offer`) → the remote computer is told, and gets the text when it asks.

use std::sync::{Arc, Mutex};

use ironrdp_cliprdr::backend::{ClipboardMessage, CliprdrBackend};
use ironrdp_cliprdr::pdu::{
    ClipboardFormat, ClipboardFormatId, ClipboardGeneralCapabilityFlags, FileContentsRequest, FileContentsResponse,
    FormatDataRequest, FormatDataResponse, LockDataId, OwnedFormatDataResponse,
};
use tokio::sync::mpsc::UnboundedSender;

use crate::events::Events;

/// More than this is not taken (8 MB of text, 16 MB as UTF-16).
const MAX_TEXT_BYTES: usize = 16 << 20;

#[derive(Default)]
pub struct Local {
    /// The app's clipboard text, for the remote computer's paste.
    pub text: Option<String>,
}

pub struct Backend {
    local: Arc<Mutex<Local>>,
    events: Arc<Events>,
    /// What the backend wants sent; the session loop sends it on the clipboard channel.
    out: UnboundedSender<ClipboardMessage>,
    /// The channel is ready (the server took our first list of formats).
    ready: bool,
    /// The server copied something before that: fetch it once ready.
    fetch_when_ready: bool,
}

impl std::fmt::Debug for Backend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("clipboard")
    }
}

impl Backend {
    pub fn new(local: Arc<Mutex<Local>>, events: Arc<Events>, out: UnboundedSender<ClipboardMessage>) -> Self {
        Self { local, events, out, ready: false, fetch_when_ready: false }
    }

    fn text_formats(&self) -> Vec<ClipboardFormat> {
        if self.local.lock().unwrap().text.is_some() {
            vec![ClipboardFormat::new(ClipboardFormatId::CF_UNICODETEXT)]
        } else {
            Vec::new()
        }
    }
}

impl CliprdrBackend for Backend {
    fn temporary_directory(&self) -> &str {
        "/tmp"
    }

    fn client_capabilities(&self) -> ClipboardGeneralCapabilityFlags {
        ClipboardGeneralCapabilityFlags::USE_LONG_FORMAT_NAMES
    }

    fn on_ready(&mut self) {
        self.ready = true;
        if std::mem::take(&mut self.fetch_when_ready) {
            let _ = self.out.send(ClipboardMessage::SendInitiatePaste(ClipboardFormatId::CF_UNICODETEXT));
        }
    }

    /// The server is ready: tell it what this side holds (possibly nothing).
    fn on_request_format_list(&mut self) {
        let _ = self.out.send(ClipboardMessage::SendInitiateCopy(self.text_formats()));
    }

    fn on_process_negotiated_capabilities(&mut self, _capabilities: ClipboardGeneralCapabilityFlags) {}

    /// The remote computer copied something: fetch the text now, or as soon as the channel is ready. Our
    /// agent tells what its clipboard holds right at the start, before this side's first list of formats is
    /// taken; asking then is refused ("not in Ready state", 19/11/2026: it ended the whole session).
    fn on_remote_copy(&mut self, available_formats: &[ClipboardFormat]) {
        if available_formats.iter().any(|f| f.id == ClipboardFormatId::CF_UNICODETEXT) {
            if self.ready {
                let _ = self.out.send(ClipboardMessage::SendInitiatePaste(ClipboardFormatId::CF_UNICODETEXT));
            } else {
                self.fetch_when_ready = true;
            }
        }
    }

    fn on_format_data_request(&mut self, request: FormatDataRequest) {
        let text = self.local.lock().unwrap().text.clone();
        let response = match text {
            Some(t) if request.format == ClipboardFormatId::CF_UNICODETEXT => OwnedFormatDataResponse::new_unicode_string(&t),
            _ => OwnedFormatDataResponse::new_error(),
        };
        let _ = self.out.send(ClipboardMessage::SendFormatData(response));
    }

    fn on_format_data_response(&mut self, response: FormatDataResponse<'_>) {
        if response.is_error() || response.data().len() > MAX_TEXT_BYTES {
            return;
        }
        if let Ok(text) = response.to_unicode_string() {
            self.events.push(serde_json::json!({ "event": "clipboard", "text": text }));
        }
    }

    fn on_file_contents_request(&mut self, _request: FileContentsRequest) {}

    fn on_file_contents_response(&mut self, _response: FileContentsResponse<'_>) {}

    fn on_lock(&mut self, _data_id: LockDataId) {}

    fn on_unlock(&mut self, _data_id: LockDataId) {}
}

ironrdp_core::impl_as_any!(Backend);

#[cfg(test)]
mod tests {
    use super::*;

    fn backend() -> (Backend, Arc<Mutex<Local>>, Arc<Events>, tokio::sync::mpsc::UnboundedReceiver<ClipboardMessage>) {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let local = Arc::new(Mutex::new(Local::default()));
        let events = Arc::new(Events::default());
        (Backend::new(Arc::clone(&local), Arc::clone(&events), tx), local, events, rx)
    }

    #[test]
    fn a_copy_before_the_channel_is_ready_is_fetched_once_it_is() {
        let (mut b, _, _, mut rx) = backend();
        b.on_remote_copy(&[ClipboardFormat::new(ClipboardFormatId::CF_UNICODETEXT)]);
        assert!(rx.try_recv().is_err(), "nothing asked before the channel is ready");
        b.on_ready();
        assert!(matches!(rx.try_recv(), Ok(ClipboardMessage::SendInitiatePaste(_))));
        b.on_ready();
        assert!(rx.try_recv().is_err(), "asked once");
    }

    #[test]
    fn a_remote_copy_is_fetched_and_handed_to_the_app() {
        let (mut b, _, events, mut rx) = backend();
        b.on_ready();
        b.on_remote_copy(&[ClipboardFormat::new(ClipboardFormatId::CF_UNICODETEXT)]);
        assert!(matches!(rx.try_recv(), Ok(ClipboardMessage::SendInitiatePaste(f)) if f == ClipboardFormatId::CF_UNICODETEXT));
        let data = OwnedFormatDataResponse::new_unicode_string("Γεια σου, κόσμε");
        b.on_format_data_response(data);
        let got = events.take();
        assert_eq!(got[0]["text"], "Γεια σου, κόσμε");
    }

    #[test]
    fn the_apps_text_goes_to_the_remote_on_request() {
        let (mut b, local, _, mut rx) = backend();
        b.on_request_format_list();
        assert!(matches!(rx.try_recv(), Ok(ClipboardMessage::SendInitiateCopy(f)) if f.is_empty()));
        local.lock().unwrap().text = Some("from the app".into());
        b.on_format_data_request(FormatDataRequest { format: ClipboardFormatId::CF_UNICODETEXT });
        match rx.try_recv() {
            Ok(ClipboardMessage::SendFormatData(d)) => assert_eq!(d.to_unicode_string().unwrap(), "from the app"),
            other => panic!("{other:?}"),
        }
    }
}
