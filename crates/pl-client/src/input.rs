//! The app's mouse and keyboard, as RDP input events. Positions are pixels of the remote desktop (the box
//! around all its screens). Keys come as USB HID usages (what Flutter's physical keys carry, the same on
//! every system) and go out as PC scancodes, so the remote computer's own keyboard layout applies.

use ironrdp_pdu::input::fast_path::{FastPathInputEvent, KeyboardFlags};
use ironrdp_pdu::input::mouse::{MousePdu, PointerFlags};
use ironrdp_pdu::input::mouse_rel::{MouseRelPdu, PointerRelFlags};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Button {
    Left,
    Right,
    Middle,
    Back,
    Forward,
}

impl Button {
    /// 1 left, 2 right, 3 middle, 4 back, 5 forward (the C ABI's numbers).
    pub fn from_number(n: i32) -> Option<Self> {
        Some(match n {
            1 => Self::Left,
            2 => Self::Right,
            3 => Self::Middle,
            4 => Self::Back,
            5 => Self::Forward,
            _ => return None,
        })
    }
}

pub fn mouse_move(x: u16, y: u16) -> FastPathInputEvent {
    FastPathInputEvent::MouseEvent(MousePdu { flags: PointerFlags::MOVE, number_of_wheel_rotation_units: 0, x_position: x, y_position: y })
}

/// A button. Left and right as the normal mouse event (with the place); middle, back and forward as the relative
/// one, with no move: IronRDP's server (0.13, the agents) reads those three only there. In the normal event it took
/// the middle button for a move, and in the extended one the back and forward buttons for left and right clicks
/// (ΓΝΩΣΤΑ-BUG 20–21/11/2026, measured from Linux, Windows and Android). The button acts where the pointer is.
pub fn mouse_button(button: Button, down: bool, x: u16, y: u16) -> FastPathInputEvent {
    let rel = |b: PointerRelFlags| {
        FastPathInputEvent::MouseEventRel(MouseRelPdu { flags: if down { b | PointerRelFlags::DOWN } else { b }, x_delta: 0, y_delta: 0 })
    };
    let normal = |b: PointerFlags| {
        FastPathInputEvent::MouseEvent(MousePdu {
            flags: if down { b | PointerFlags::DOWN } else { b },
            number_of_wheel_rotation_units: 0,
            x_position: x,
            y_position: y,
        })
    };
    match button {
        Button::Left => normal(PointerFlags::LEFT_BUTTON),
        Button::Right => normal(PointerFlags::RIGHT_BUTTON),
        Button::Middle => rel(PointerRelFlags::BUTTON3),
        Button::Back => rel(PointerRelFlags::XBUTTON1),
        Button::Forward => rel(PointerRelFlags::XBUTTON2),
    }
}

/// A relative mouse event as a whole fast-path input frame (MS-RDPBCGR 2.2.8.1.2: one event, then its
/// TS_FP_RELPOINTER_EVENT). IronRDP 0.9 writes this event's header without its body (28/11/2026: the middle button
/// never reached the agent), so the session sends these frames itself.
pub fn rel_frame(pdu: &MouseRelPdu) -> Vec<u8> {
    const MOUSE_REL: u8 = 0x05; // FASTPATH_INPUT_EVENT_MOUSEREL
    let mut v = Vec::with_capacity(9);
    v.push(1 << 2); // fast-path action, one event, no flags
    v.push(9); // the whole frame's length (one byte under 0x80)
    v.push(MOUSE_REL << 5);
    v.extend_from_slice(&pdu.flags.bits().to_le_bytes());
    v.extend_from_slice(&pdu.x_delta.to_le_bytes());
    v.extend_from_slice(&pdu.y_delta.to_le_bytes());
    v
}

/// Wheel turns: 120 units a notch (Windows' WHEEL_DELTA), positive away from the user (up, or right).
/// RDP carries at most 255 a message: more is split.
///
/// Sideways, it goes as Shift and the wheel turned the other way (right = Shift + down), which GTK, Firefox,
/// Chrome and Windows take as scrolling sideways: IronRDP's server (0.13, the agents) reads no horizontal
/// wheel (20/11/2026: it took it for a pointer move).
pub fn wheel(units: i32, horizontal: bool, x: u16, y: u16) -> Vec<FastPathInputEvent> {
    if horizontal {
        if units == 0 {
            return Vec::new();
        }
        let mut out: Vec<FastPathInputEvent> = key(SHIFT, true).into_iter().collect();
        out.extend(wheel(-units, false, x, y));
        out.extend(key(SHIFT, false));
        return out;
    }
    let flags = PointerFlags::VERTICAL_WHEEL;
    let mut out = Vec::new();
    let mut left = units;
    while left != 0 {
        let step = left.clamp(-255, 255);
        left -= step;
        out.push(FastPathInputEvent::MouseEvent(MousePdu {
            flags,
            number_of_wheel_rotation_units: step as i16,
            x_position: x,
            y_position: y,
        }));
    }
    out
}

/// Left Shift, as a USB HID usage.
const SHIFT: u32 = 0xE1;

/// A key by its USB HID usage (page 7, with or without the 0x0007_0000 of Flutter's `usbHidUsage`).
pub fn key(usage: u32, down: bool) -> Option<FastPathInputEvent> {
    let (code, extended) = scancode(usage)?;
    let mut flags = if down { KeyboardFlags::empty() } else { KeyboardFlags::RELEASE };
    if extended {
        flags |= KeyboardFlags::EXTENDED;
    }
    Some(FastPathInputEvent::KeyboardEvent(flags, code))
}

/// A character typed as such (text from an on-screen keyboard or an input method), one UTF-16 unit.
pub fn unicode(unit: u16, down: bool) -> FastPathInputEvent {
    FastPathInputEvent::UnicodeKeyboardEvent(if down { KeyboardFlags::empty() } else { KeyboardFlags::RELEASE }, unit)
}

/// USB HID usage → PC scancode (set 1) and whether it is an extended (0xE0) key.
pub fn scancode(usage: u32) -> Option<(u8, bool)> {
    let u = if usage >> 16 == 0x0007 { usage & 0xFFFF } else if usage <= 0xFF { usage } else { return None };
    let plain = |c: u8| Some((c, false));
    let ext = |c: u8| Some((c, true));
    match u {
        // Letters a–z.
        0x04..=0x1D => {
            const LETTERS: [u8; 26] = [
                0x1E, 0x30, 0x2E, 0x20, 0x12, 0x21, 0x22, 0x23, 0x17, 0x24, 0x25, 0x26, 0x32, 0x31, 0x18, 0x19, 0x10,
                0x13, 0x1F, 0x14, 0x16, 0x2F, 0x11, 0x2D, 0x15, 0x2C,
            ];
            plain(LETTERS[(u - 0x04) as usize])
        }
        // 1–9, 0.
        0x1E..=0x27 => plain((u - 0x1E + 0x02) as u8),
        0x28 => plain(0x1C), // Enter
        0x29 => plain(0x01), // Escape
        0x2A => plain(0x0E), // Backspace
        0x2B => plain(0x0F), // Tab
        0x2C => plain(0x39), // Space
        0x2D => plain(0x0C), // - _
        0x2E => plain(0x0D), // = +
        0x2F => plain(0x1A), // [
        0x30 => plain(0x1B), // ]
        0x31 | 0x32 => plain(0x2B), // \ and the non-US #
        0x33 => plain(0x27), // ;
        0x34 => plain(0x28), // '
        0x35 => plain(0x29), // `
        0x36 => plain(0x33), // ,
        0x37 => plain(0x34), // .
        0x38 => plain(0x35), // /
        0x39 => plain(0x3A), // Caps Lock
        0x3A..=0x43 => plain((u - 0x3A + 0x3B) as u8), // F1–F10
        0x44 => plain(0x57), // F11
        0x45 => plain(0x58), // F12
        0x46 => ext(0x37),   // Print Screen
        0x47 => plain(0x46), // Scroll Lock
        0x49 => ext(0x52),   // Insert
        0x4A => ext(0x47),   // Home
        0x4B => ext(0x49),   // Page Up
        0x4C => ext(0x53),   // Delete
        0x4D => ext(0x4F),   // End
        0x4E => ext(0x51),   // Page Down
        0x4F => ext(0x4D),   // Right
        0x50 => ext(0x4B),   // Left
        0x51 => ext(0x50),   // Down
        0x52 => ext(0x48),   // Up
        0x53 => plain(0x45), // Num Lock
        0x54 => ext(0x35),   // keypad /
        0x55 => plain(0x37), // keypad *
        0x56 => plain(0x4A), // keypad -
        0x57 => plain(0x4E), // keypad +
        0x58 => ext(0x1C),   // keypad Enter
        0x59..=0x61 => {
            const PAD: [u8; 9] = [0x4F, 0x50, 0x51, 0x4B, 0x4C, 0x4D, 0x47, 0x48, 0x49]; // keypad 1–9
            plain(PAD[(u - 0x59) as usize])
        }
        0x62 => plain(0x52), // keypad 0
        0x63 => plain(0x53), // keypad .
        0x64 => plain(0x56), // the key between left Shift and Z (ISO)
        0x65 => ext(0x5D),   // Menu
        0x67 => plain(0x59), // keypad =
        0x68..=0x72 => plain((u - 0x68 + 0x64) as u8), // F13–F23
        0x73 => plain(0x76), // F24
        0x87 => plain(0x73), // International 1 (Japanese ro)
        0x88 => plain(0x70), // International 2 (katakana/hiragana)
        0x89 => plain(0x7D), // International 3 (yen)
        0x8A => plain(0x79), // International 4 (henkan)
        0x8B => plain(0x7B), // International 5 (muhenkan)
        0xE0 => plain(0x1D), // left Ctrl
        0xE1 => plain(0x2A), // left Shift
        0xE2 => plain(0x38), // left Alt
        0xE3 => ext(0x5B),   // left Super
        0xE4 => ext(0x1D),   // right Ctrl
        0xE5 => plain(0x36), // right Shift
        0xE6 => ext(0x38),   // right Alt (AltGr)
        0xE7 => ext(0x5C),   // right Super
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_map_to_pc_scancodes() {
        assert_eq!(scancode(0x0007_0004), Some((0x1E, false))); // a, as Flutter gives it
        assert_eq!(scancode(0x1D), Some((0x2C, false))); // z
        assert_eq!(scancode(0x1E), Some((0x02, false))); // 1
        assert_eq!(scancode(0x27), Some((0x0B, false))); // 0
        assert_eq!(scancode(0x3A), Some((0x3B, false))); // F1
        assert_eq!(scancode(0x43), Some((0x44, false))); // F10
        assert_eq!(scancode(0x52), Some((0x48, true))); // Up
        assert_eq!(scancode(0xE6), Some((0x38, true))); // AltGr
        assert_eq!(scancode(0x5D), Some((0x4C, false))); // keypad 5
        assert_eq!(scancode(0x6F), Some((0x6B, false))); // F20
        assert_eq!(scancode(0x0007_0000), None);
        assert_eq!(scancode(0x000C_00E9), None); // a consumer key (volume): not a keyboard key
    }

    #[test]
    fn every_letter_is_its_own_key() {
        let mut seen: Vec<u8> = (0x04..=0x1D).map(|u| scancode(u).unwrap().0).collect();
        seen.sort();
        seen.dedup();
        assert_eq!(seen.len(), 26);
    }

    #[test]
    fn sideways_wheel_goes_as_shift_and_the_wheel() {
        // Right (positive) = Shift + the wheel down (negative), Shift let go after.
        let ev = wheel(120, true, 1, 2);
        assert_eq!(ev.len(), 3);
        assert!(matches!(ev[0], FastPathInputEvent::KeyboardEvent(f, _) if !f.contains(KeyboardFlags::RELEASE)));
        assert!(matches!(&ev[1], FastPathInputEvent::MouseEvent(m)
            if m.flags.contains(PointerFlags::VERTICAL_WHEEL) && m.number_of_wheel_rotation_units == -120));
        assert!(matches!(ev[2], FastPathInputEvent::KeyboardEvent(f, _) if f.contains(KeyboardFlags::RELEASE)));
        assert!(wheel(0, true, 1, 2).is_empty());
    }

    #[test]
    fn big_wheel_turns_are_split() {
        assert_eq!(wheel(600, false, 1, 2).len(), 3); // 255 + 255 + 90
        assert_eq!(wheel(-120, false, 1, 2).len(), 1);
        assert!(wheel(0, false, 1, 2).is_empty());
    }

    #[test]
    fn our_relative_frame_is_read_back_as_sent() {
        use ironrdp_pdu::input::fast_path::FastPathInput;
        for b in [Button::Middle, Button::Back, Button::Forward] {
            for down in [true, false] {
                let FastPathInputEvent::MouseEventRel(pdu) = mouse_button(b, down, 5, 6) else { panic!("{b:?}") };
                let back: FastPathInput = ironrdp_core::decode(&rel_frame(&pdu)).unwrap();
                let [FastPathInputEvent::MouseEventRel(got)] = back.input_events() else { panic!("{:?}", back.input_events()) };
                assert_eq!(*got, pdu);
            }
        }
    }

    #[test]
    fn every_button_reaches_the_agents_server_as_itself() {
        use ironrdp_server::MouseEvent as M;
        let to_server = |e: FastPathInputEvent| match e {
            FastPathInputEvent::MouseEvent(m) => M::from(m),
            FastPathInputEvent::MouseEventRel(m) => M::from(m),
            _ => panic!("not a mouse event"),
        };
        let cases = [
            (Button::Left, true, M::LeftPressed),
            (Button::Left, false, M::LeftReleased),
            (Button::Right, true, M::RightPressed),
            (Button::Right, false, M::RightReleased),
            (Button::Middle, true, M::MiddlePressed),
            (Button::Middle, false, M::MiddleReleased),
            (Button::Back, true, M::Button4Pressed),
            (Button::Back, false, M::Button4Released),
            (Button::Forward, true, M::Button5Pressed),
            (Button::Forward, false, M::Button5Released),
        ];
        for (b, down, want) in cases {
            let got = to_server(mouse_button(b, down, 5, 6));
            assert_eq!(format!("{got:?}"), format!("{want:?}"), "{b:?} down={down}");
        }
        match mouse_button(Button::Left, false, 5, 6) {
            FastPathInputEvent::MouseEvent(m) => assert_eq!((m.flags, m.x_position), (PointerFlags::LEFT_BUTTON, 5)),
            _ => panic!(),
        }
    }
}
