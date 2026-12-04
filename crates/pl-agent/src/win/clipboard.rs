//! The shared clipboard on Windows (text), in the helper: it runs in the user's window station, whose
//! clipboard every desktop of the session shares. A copy here is seen by its sequence number (looked at
//! twice a second) and offered to the viewer; the viewer's copy is put on the clipboard at once, and keys
//! wait for it (`PASTE_GATE`: dictation by paste, as on Linux).

use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use ironrdp_cliprdr::backend::{ClipboardMessage, CliprdrBackend, CliprdrBackendFactory};
use ironrdp_cliprdr::pdu::{
    ClipboardFormat, ClipboardFormatId, ClipboardGeneralCapabilityFlags, FileContentsRequest, FileContentsResponse,
    FormatDataRequest, FormatDataResponse, LockDataId, OwnedFormatDataResponse,
};
use ironrdp_server::{ServerEvent, ServerEventSender};
use tokio::sync::mpsc::UnboundedSender;
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber, IsClipboardFormatAvailable,
    OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Ole::CF_UNICODETEXT;

use crate::paste_gate::PASTE_GATE;

const MAX_TEXT: usize = 8 << 20;

#[derive(Default)]
struct Shared {
    sender: Option<UnboundedSender<ServerEvent>>,
    ready: bool,
    /// What this computer's clipboard holds (text).
    local: Option<String>,
    /// The clipboard's sequence number after our own last change (not offered back).
    ours: u32,
}

fn shared() -> &'static Arc<Mutex<Shared>> {
    static S: OnceLock<Arc<Mutex<Shared>>> = OnceLock::new();
    S.get_or_init(|| {
        let s = Arc::new(Mutex::new(Shared::default()));
        let w = Arc::clone(&s);
        std::thread::Builder::new().name("clipboard".into()).spawn(move || watch(&w)).expect("clipboard thread");
        s
    })
}

fn offer_copy() {
    send(ClipboardMessage::SendInitiateCopy(vec![ClipboardFormat::new(ClipboardFormatId::CF_UNICODETEXT)]));
}

fn send(message: ClipboardMessage) {
    if let Some(s) = shared().lock().unwrap().sender.as_ref() {
        let _ = s.send(ServerEvent::Clipboard(message));
    }
}

/// Open the clipboard, trying for a moment if another program holds it.
fn open() -> bool {
    for _ in 0..20 {
        // SAFETY: no owner window; closed by the caller.
        if unsafe { OpenClipboard(None) }.is_ok() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    false
}

fn read_text() -> Option<String> {
    // SAFETY: the clipboard is opened and closed here; the global memory is read between lock and unlock.
    unsafe {
        IsClipboardFormatAvailable(u32::from(CF_UNICODETEXT.0)).ok()?;
        if !open() {
            return None;
        }
        let text = (|| {
            let h = GetClipboardData(u32::from(CF_UNICODETEXT.0)).ok()?;
            let g = HGLOBAL(h.0);
            let p = GlobalLock(g) as *const u16;
            if p.is_null() {
                return None;
            }
            let max = GlobalSize(g) / 2;
            let s = std::slice::from_raw_parts(p, max);
            let n = s.iter().position(|&c| c == 0).unwrap_or(max);
            let t = String::from_utf16_lossy(&s[..n]);
            let _ = GlobalUnlock(g);
            Some(t)
        })();
        let _ = CloseClipboard();
        text
    }
}

fn write_text(text: &str) -> bool {
    let units: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: the memory is filled between lock and unlock, then owned by the clipboard (freed by us only
    // when SetClipboardData fails).
    unsafe {
        if !open() {
            return false;
        }
        let ok = (|| {
            EmptyClipboard().ok()?;
            let g = GlobalAlloc(GMEM_MOVEABLE, units.len() * 2).ok()?;
            let p = GlobalLock(g) as *mut u16;
            if p.is_null() {
                let _ = GlobalFree(Some(g));
                return None;
            }
            std::ptr::copy_nonoverlapping(units.as_ptr(), p, units.len());
            let _ = GlobalUnlock(g);
            if SetClipboardData(u32::from(CF_UNICODETEXT.0), Some(HANDLE(g.0))).is_err() {
                let _ = GlobalFree(Some(g));
                return None;
            }
            Some(())
        })()
        .is_some();
        let _ = CloseClipboard();
        ok
    }
}

/// A copy on this computer → offered to the viewer.
fn watch(s: &Arc<Mutex<Shared>>) {
    // SAFETY: plain query.
    let mut seen = unsafe { GetClipboardSequenceNumber() };
    loop {
        std::thread::sleep(Duration::from_millis(500));
        // SAFETY: plain query.
        let now = unsafe { GetClipboardSequenceNumber() };
        if now == seen {
            continue;
        }
        seen = now;
        if now == s.lock().unwrap().ours {
            continue;
        }
        let Some(text) = read_text().filter(|t| !t.is_empty() && t.len() <= MAX_TEXT) else { continue };
        let ready = {
            let mut g = s.lock().unwrap();
            g.local = Some(text);
            g.ready
        };
        if ready {
            offer_copy();
        }
    }
}

pub struct Factory;

impl ServerEventSender for Factory {
    fn set_sender(&mut self, sender: UnboundedSender<ServerEvent>) {
        let mut s = shared().lock().unwrap();
        s.sender = Some(sender);
        s.ready = false;
    }
}

impl CliprdrBackendFactory for Factory {
    fn build_cliprdr_backend(&self) -> Box<dyn CliprdrBackend> {
        Box::new(Backend)
    }
}

impl ironrdp_server::CliprdrServerFactory for Factory {}

#[derive(Debug)]
struct Backend;

ironrdp_core::impl_as_any!(Backend);

impl CliprdrBackend for Backend {
    fn temporary_directory(&self) -> &str {
        r"C:\Windows\Temp"
    }

    fn client_capabilities(&self) -> ClipboardGeneralCapabilityFlags {
        ClipboardGeneralCapabilityFlags::USE_LONG_FORMAT_NAMES
    }

    fn on_ready(&mut self) {
        let offer = {
            let mut s = shared().lock().unwrap();
            s.ready = true;
            if s.local.is_none() {
                s.local = read_text();
            }
            s.local.is_some()
        };
        if offer {
            offer_copy();
        }
    }

    fn on_request_format_list(&mut self) {
        if shared().lock().unwrap().local.is_some() {
            offer_copy();
        }
    }

    fn on_process_negotiated_capabilities(&mut self, _capabilities: ClipboardGeneralCapabilityFlags) {}

    /// The viewer copied something: fetch its text at once, so a paste here never waits.
    fn on_remote_copy(&mut self, available_formats: &[ClipboardFormat]) {
        if available_formats.iter().any(|f| f.id == ClipboardFormatId::CF_UNICODETEXT) {
            PASTE_GATE.close();
            send(ClipboardMessage::SendInitiatePaste(ClipboardFormatId::CF_UNICODETEXT));
        }
    }

    fn on_format_data_request(&mut self, request: FormatDataRequest) {
        let text = shared().lock().unwrap().local.clone();
        let response = match text {
            Some(t) if request.format == ClipboardFormatId::CF_UNICODETEXT => OwnedFormatDataResponse::new_unicode_string(&t),
            _ => OwnedFormatDataResponse::new_error(),
        };
        send(ClipboardMessage::SendFormatData(response));
    }

    fn on_format_data_response(&mut self, response: FormatDataResponse<'_>) {
        if !response.is_error() && response.data().len() <= MAX_TEXT * 2
            && let Ok(text) = response.to_unicode_string()
        {
            if write_text(&text) {
                let mut s = shared().lock().unwrap();
                // SAFETY: plain query.
                s.ours = unsafe { GetClipboardSequenceNumber() };
                s.local = Some(text);
            } else {
                eprintln!("[clipboard] could not set this computer's clipboard");
            }
        }
        PASTE_GATE.open();
    }

    fn on_file_contents_request(&mut self, _request: FileContentsRequest) {}

    fn on_file_contents_response(&mut self, _response: FileContentsResponse<'_>) {}

    fn on_lock(&mut self, _data_id: LockDataId) {}

    fn on_unlock(&mut self, _data_id: LockDataId) {}
}
