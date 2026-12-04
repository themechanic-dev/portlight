//! Keys and the mouse on Windows: SendInput, on whatever desktop takes input now (the user's, or the secure
//! one: UAC «Yes» from afar, the password at the sign-in screen; phase 0, test 5). Keys go as scancodes, so
//! the computer's own keyboard layout applies, as on Linux.

use std::time::{Duration, Instant};

use ironrdp_server::{KeyboardEvent, MouseEvent};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE,
    MOUSE_EVENT_FLAGS, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP,
    MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP,
    MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, MOUSEINPUT, SendInput,
    VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
};

use super::session::follow_input_desktop;
use crate::server::Inject;

const XBUTTON1: u32 = 1;
const XBUTTON2: u32 = 2;

/// Keys go in at least this far apart. Windows 11 Notepad (WinUI) loses keys, and Shift, when they come too
/// fast (measured 19/11/2026): keys ~6 ms apart lost letters in every line; this gap alone brought it down to
/// one character in 6 lines. The app types 15 ms apart (none lost); this is the guard for keys the network
/// brings bunched, or a viewer that types faster.
const KEY_GAP: Duration = Duration::from_millis(10);

pub struct WinInject {
    desktop: String,
    /// Ctrl and Alt held: with Delete, the secure attention sequence (SendSAS) instead of the keys.
    ctrl: bool,
    alt: bool,
    last_key: Option<Instant>,
}

impl WinInject {
    pub fn new() -> Self {
        Self { desktop: String::new(), ctrl: false, alt: false, last_key: None }
    }

    fn send(&mut self, inputs: &[INPUT]) {
        // A switch to the secure desktop (UAC, sign-in) takes the input there.
        let _ = follow_input_desktop(&mut self.desktop);
        // SAFETY: a slice of INPUT structures and their size.
        let sent = unsafe { SendInput(inputs, std::mem::size_of::<INPUT>() as i32) };
        if sent as usize != inputs.len() {
            eprintln!("[input] SendInput sent {sent} of {}: {}", inputs.len(), std::io::Error::last_os_error());
        }
    }

    fn mouse_input(flags: MOUSE_EVENT_FLAGS, dx: i32, dy: i32, data: u32) -> INPUT {
        INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 { mi: MOUSEINPUT { dx, dy, mouseData: data, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
        }
    }

    fn mouse_flags(&mut self, flags: MOUSE_EVENT_FLAGS, data: u32) {
        self.send(&[Self::mouse_input(flags, 0, 0, data)]);
    }
}

impl Inject for WinInject {
    fn key(&mut self, event: KeyboardEvent) {
        // A copy from the viewer on its way to the clipboard: the paste that follows must find it.
        let waited = crate::paste_gate::PASTE_GATE.wait();
        if waited > std::time::Duration::from_millis(1) {
            eprintln!("[input] a key waited {} ms for the viewer's copy", waited.as_millis());
        }
        let (code, extended, down) = match event {
            KeyboardEvent::Pressed { code, extended } => (code, extended, true),
            KeyboardEvent::Released { code, extended } => (code, extended, false),
            other => {
                eprintln!("[input] not handled yet: {other:?}");
                return;
            }
        };
        match (code, extended) {
            (0x1D, _) => self.ctrl = down,
            (0x38, _) => self.alt = down,
            (0x53, true) if down && self.ctrl && self.alt => {
                // Only a service may send it: the helper asks the agent's service.
                if super::sys::ask_for_sas() {
                    eprintln!("[input] Ctrl+Alt+Del: asked the service");
                }
                return;
            }
            _ => {}
        }
        let mut flags = KEYEVENTF_SCANCODE;
        if extended {
            flags |= KEYEVENTF_EXTENDEDKEY;
        }
        if !down {
            flags |= KEYEVENTF_KEYUP;
        }
        let input = INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT { wVk: VIRTUAL_KEY(0), wScan: u16::from(code), dwFlags: flags, time: 0, dwExtraInfo: 0 },
            },
        };
        if let Some(last) = self.last_key {
            let since = last.elapsed();
            if since < KEY_GAP {
                std::thread::sleep(KEY_GAP - since);
            }
        }
        self.send(&[input]);
        self.last_key = Some(Instant::now());
    }

    fn mouse(&mut self, event: MouseEvent) {
        match event {
            MouseEvent::Move { x, y } => {
                // The remote desktop starts at the virtual screen's corner; SendInput wants 0..65535 over it.
                // SAFETY: plain queries.
                let (vx, vy, vw, vh) = unsafe {
                    (GetSystemMetrics(SM_XVIRTUALSCREEN), GetSystemMetrics(SM_YVIRTUALSCREEN),
                     GetSystemMetrics(SM_CXVIRTUALSCREEN).max(2), GetSystemMetrics(SM_CYVIRTUALSCREEN).max(2))
                };
                let _ = (vx, vy);
                let nx = (i32::from(x) * 65535) / (vw - 1);
                let ny = (i32::from(y) * 65535) / (vh - 1);
                self.send(&[Self::mouse_input(MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK, nx, ny, 0)]);
            }
            MouseEvent::LeftPressed => self.mouse_flags(MOUSEEVENTF_LEFTDOWN, 0),
            MouseEvent::LeftReleased => self.mouse_flags(MOUSEEVENTF_LEFTUP, 0),
            MouseEvent::RightPressed => self.mouse_flags(MOUSEEVENTF_RIGHTDOWN, 0),
            MouseEvent::RightReleased => self.mouse_flags(MOUSEEVENTF_RIGHTUP, 0),
            MouseEvent::MiddlePressed => self.mouse_flags(MOUSEEVENTF_MIDDLEDOWN, 0),
            MouseEvent::MiddleReleased => self.mouse_flags(MOUSEEVENTF_MIDDLEUP, 0),
            MouseEvent::Button4Pressed => self.mouse_flags(MOUSEEVENTF_XDOWN, XBUTTON1),
            MouseEvent::Button4Released => self.mouse_flags(MOUSEEVENTF_XUP, XBUTTON1),
            MouseEvent::Button5Pressed => self.mouse_flags(MOUSEEVENTF_XDOWN, XBUTTON2),
            MouseEvent::Button5Released => self.mouse_flags(MOUSEEVENTF_XUP, XBUTTON2),
            // RDP and Windows count the wheel alike: 120 a notch.
            MouseEvent::VerticalScroll { value } => self.mouse_flags(MOUSEEVENTF_WHEEL, i32::from(value) as u32),
            MouseEvent::Scroll { x, y } => {
                if y != 0 {
                    self.mouse_flags(MOUSEEVENTF_WHEEL, (y * 120) as u32);
                }
                if x != 0 {
                    self.mouse_flags(MOUSEEVENTF_HWHEEL, (x * 120) as u32);
                }
            }
            MouseEvent::RelMove { .. } => {}
        }
    }
}
