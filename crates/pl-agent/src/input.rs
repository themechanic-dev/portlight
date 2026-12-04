//! Keyboard and mouse through /dev/uinput (root). The compositor, the lock
//! screen and the login screen all take it like real hardware, with no
//! permission dialog (phase 0, test 4).

use anyhow::{Context as _, Result};
use evdev::uinput::VirtualDevice;
use evdev::{AbsInfo, AbsoluteAxisCode, AttributeSet, EventType, InputEvent, KeyCode, RelativeAxisCode, UinputAbsSetup};

/// The absolute pointer's range on both axes. The compositor spreads it over its whole area (all
/// screens; libinput: area × (value − min) / (max − min + 1)), so the same device serves any layout:
/// `layout::Mapper` turns a point of the remote desktop into parts of that area.
pub const ABS_MAX: i32 = 65535;

/// Wheel units in a notch (RDP, Windows and Linux's high resolution wheel count alike).
const NOTCH: i32 = 120;

pub struct Input {
    dev: VirtualDevice,
    /// Wheel units (120 a notch) not yet a whole notch: vertical, horizontal.
    wheel_rest: (i32, i32),
}

impl Input {
    pub fn new() -> Result<Self> {
        let mut keys = AttributeSet::<KeyCode>::new();
        for code in 1..=248u16 {
            keys.insert(KeyCode::new(code));
        }
        for b in [KeyCode::BTN_LEFT, KeyCode::BTN_RIGHT, KeyCode::BTN_MIDDLE, KeyCode::BTN_SIDE, KeyCode::BTN_EXTRA] {
            keys.insert(b);
        }
        let mut rel = AttributeSet::<RelativeAxisCode>::new();
        rel.insert(RelativeAxisCode::REL_WHEEL);
        rel.insert(RelativeAxisCode::REL_HWHEEL);
        // High resolution wheel (120 a notch, as RDP counts): smooth scrolling from a touchpad or a phone.
        rel.insert(RelativeAxisCode::REL_WHEEL_HI_RES);
        rel.insert(RelativeAxisCode::REL_HWHEEL_HI_RES);
        let abs_x = UinputAbsSetup::new(AbsoluteAxisCode::ABS_X, AbsInfo::new(0, 0, ABS_MAX, 0, 0, 1));
        let abs_y = UinputAbsSetup::new(AbsoluteAxisCode::ABS_Y, AbsInfo::new(0, 0, ABS_MAX, 0, 0, 1));
        let dev = VirtualDevice::builder()
            .context("open /dev/uinput (needs root)")?
            .name("Portlight remote input")
            .with_keys(&keys)?
            .with_relative_axes(&rel)?
            .with_absolute_axis(&abs_x)?
            .with_absolute_axis(&abs_y)?
            .build()
            .context("create virtual input device")?;
        Ok(Self { dev, wheel_rest: (0, 0) })
    }

    fn emit(&mut self, events: &[InputEvent]) {
        if let Err(e) = self.dev.emit(events) {
            eprintln!("[input] emit failed: {e}");
        }
    }

    pub fn key(&mut self, linux_code: u16, down: bool) {
        self.emit(&[InputEvent::new(EventType::KEY.0, linux_code, i32::from(down))]);
    }

    /// The pointer to a point given as parts (0..1) of the compositor's whole area.
    pub fn move_to(&mut self, part_x: f64, part_y: f64) {
        let (x, y) = (abs_value(part_x), abs_value(part_y));
        self.emit(&[
            InputEvent::new(EventType::ABSOLUTE.0, AbsoluteAxisCode::ABS_X.0, x),
            InputEvent::new(EventType::ABSOLUTE.0, AbsoluteAxisCode::ABS_Y.0, y),
        ]);
    }

    pub fn button(&mut self, button: KeyCode, down: bool) {
        self.emit(&[InputEvent::new(EventType::KEY.0, button.0, i32::from(down))]);
    }

    /// The wheel turned by `vertical` and `horizontal` units, 120 a notch (positive up, right). A part of a
    /// notch goes as such (high resolution) and adds up to whole notches for programs that count those
    /// (20/11/2026: each small turn from the phone was taken as a whole notch, and scrolling flew).
    pub fn wheel(&mut self, vertical: i32, horizontal: i32) {
        let mut ev = Vec::new();
        for (units, rest, hi_res, notch) in [
            (vertical, &mut self.wheel_rest.0, RelativeAxisCode::REL_WHEEL_HI_RES, RelativeAxisCode::REL_WHEEL),
            (horizontal, &mut self.wheel_rest.1, RelativeAxisCode::REL_HWHEEL_HI_RES, RelativeAxisCode::REL_HWHEEL),
        ] {
            if units == 0 {
                continue;
            }
            // A turn the other way starts afresh.
            if (*rest > 0 && units < 0) || (*rest < 0 && units > 0) {
                *rest = 0;
            }
            *rest += units;
            ev.push(InputEvent::new(EventType::RELATIVE.0, hi_res.0, units));
            let notches = *rest / NOTCH;
            if notches != 0 {
                *rest -= notches * NOTCH;
                ev.push(InputEvent::new(EventType::RELATIVE.0, notch.0, notches));
            }
        }
        if !ev.is_empty() {
            self.emit(&ev);
        }
    }

    /// Wake a sleeping display: a tiny pointer nudge (no click, no key).
    pub fn wake(&mut self) {
        self.move_to(0.5 + 1.0 / f64::from(ABS_MAX), 0.5);
        self.move_to(0.5, 0.5);
    }
}

/// A part (0..1) of the area as the device's value: the compositor turns value v back into
/// area × v / (ABS_MAX + 1), so v = ⌊part × (ABS_MAX + 1)⌋.
fn abs_value(part: f64) -> i32 {
    ((part.clamp(0.0, 1.0) * f64::from(ABS_MAX + 1)) as i32).min(ABS_MAX)
}

/// RDP scan code (set 1) -> Linux key code. Linux key codes follow set 1 for
/// the plain keys; the 0xE0-prefixed ("extended") ones need a table.
pub fn rdp_to_linux(code: u8, extended: bool) -> Option<u16> {
    if !extended {
        return match code {
            0 => None,
            c => Some(u16::from(c)),
        };
    }
    Some(match code {
        0x1C => 96,  // KP Enter
        0x1D => 97,  // Right Ctrl
        0x35 => 98,  // KP /
        0x37 => 99,  // Print Screen
        0x38 => 100, // Right Alt (AltGr)
        0x46 => 119, // Pause/Break (Ctrl+Pause)
        0x47 => 102, // Home
        0x48 => 103, // Up
        0x49 => 104, // Page Up
        0x4B => 105, // Left
        0x4D => 106, // Right
        0x4F => 107, // End
        0x50 => 108, // Down
        0x51 => 109, // Page Down
        0x52 => 110, // Insert
        0x53 => 111, // Delete
        0x5B => 125, // Left Meta (Windows key)
        0x5C => 126, // Right Meta
        0x5D => 127, // Menu
        0x10 => 165, // Previous track
        0x19 => 163, // Next track
        0x20 => 113, // Mute
        0x22 => 164, // Play/Pause
        0x24 => 166, // Stop
        0x2E => 114, // Volume down
        0x30 => 115, // Volume up
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::{ABS_MAX, abs_value, rdp_to_linux};

    #[test]
    fn absolute_values_come_back_as_the_same_point() {
        // What libinput does with the value over an area 3840 wide: pixel 2880 stays 2880.
        let back = |v: i32, area: f64| (f64::from(v) * area / f64::from(ABS_MAX + 1)).floor();
        assert_eq!(back(abs_value(2880.5 / 3840.0), 3840.0), 2880.0);
        assert_eq!(back(abs_value(0.5 / 1920.0), 1920.0), 0.0);
        assert_eq!(abs_value(1.0), ABS_MAX);
        assert_eq!(abs_value(-0.2), 0);
    }

    #[test]
    fn plain_keys_follow_set_1() {
        assert_eq!(rdp_to_linux(0x01, false), Some(1)); // Esc
        assert_eq!(rdp_to_linux(0x1C, false), Some(28)); // Enter
        assert_eq!(rdp_to_linux(0x58, false), Some(88)); // F12
    }

    #[test]
    fn extended_keys_use_the_table() {
        assert_eq!(rdp_to_linux(0x48, true), Some(103)); // Up
        assert_eq!(rdp_to_linux(0x53, true), Some(111)); // Delete
        assert_eq!(rdp_to_linux(0x5B, true), Some(125)); // Windows key
        assert_eq!(rdp_to_linux(0x7F, true), None);
    }
}
