//! Where each screen sits on the desktop (M2, 19/11/2026).
//!
//! KMS does not know the desktop layout: with one framebuffer per monitor (GNOME/Mutter) every CRTC
//! scans out from 0,0. The layout is the compositor's. On GNOME it comes from Mutter's
//! `org.gnome.Mutter.DisplayConfig` on the session bus of whoever has the screen right now (the
//! desktop's user, or gdm at the login screen). That bus lets in only its own user (measured 19/11:
//! root is turned away), so the question goes through `busctl`, run as that user.
//!
//! On KDE Plasma it comes from KScreen: `kscreen-doctor -j`, run as that user with their Wayland socket
//! (measured 19/11 on VM 301: 0.05 s; positions in logical pixels; rotation None 1, Left 2, Inverted 4,
//! Right 8, and Left is what Mutter calls transform 1, the panel's picture lying the same way).
//!
//! Without either (another compositor, X11) the CRTC offsets are kept: right with X11's one big
//! framebuffer. Where screens would lie on top of each other they are put side by side instead.
//!
//! Positions: the remote desktop is in physical pixels. In Mutter's "logical" layout mode a monitor's
//! place is in logical pixels (physical / its scale), so places are multiplied by the largest scale:
//! with mixed scales that may leave gaps between screens, never overlaps. The pointer goes back the
//! other way (`Mapper`): a point on a screen becomes the compositor's own coordinates.

use std::os::unix::fs::MetadataExt as _;
use std::os::unix::process::CommandExt as _;
use std::process::Command;

use serde_json::Value;

use crate::capture::{Screen, Stage};

/// One monitor as the compositor places it.
#[derive(Debug, Clone, PartialEq)]
pub struct Placement {
    /// The kernel's connector name ("HDMI-A-1", "DP-2", "Virtual-1", …).
    pub connector: String,
    /// Its top-left corner in the compositor's coordinates (logical pixels in logical mode).
    pub x: f64,
    pub y: f64,
    pub scale: f64,
    /// 0 = normal; anything else is a rotated or flipped monitor.
    pub transform: u32,
    pub primary: bool,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Layout {
    /// Mutter's layout mode 1 ("logical"): places in logical pixels. Mode 2: physical pixels.
    pub logical: bool,
    pub monitors: Vec<Placement>,
}

/// Mutter's `GetCurrentState` answer, as `busctl --json=short` prints it:
/// `(serial, monitors, logical_monitors [(x, y, scale, transform, primary, [(connector, …)], props)], props)`.
/// A connector as the kernel names it, from Mutter's name. Mutter has its own table, which differs in two
/// places: "HDMI" for the kernel's "HDMI-A" and "None" for "Unknown" (19/11/2026, his desktop: Mutter's
/// "HDMI-2" is the kernel's "HDMI-A-2"; unmatched, the whole layout was dropped). KWin uses the kernel's.
fn kernel_name(mutter: &str) -> String {
    let numbered = |rest: &str| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit());
    match mutter.split_once('-') {
        Some(("HDMI", n)) if numbered(n) => format!("HDMI-A-{n}"),
        Some(("None", n)) if numbered(n) => format!("Unknown-{n}"),
        _ => mutter.to_owned(),
    }
}

pub fn parse_mutter(answer: &Value) -> Option<Layout> {
    let data = answer.get("data")?.as_array()?;
    let logical_monitors = data.get(2)?.as_array()?;
    // "Absence of this property means … that "logical" mode is assumed" (Mutter's own documentation).
    let logical = data
        .get(3)
        .and_then(|p| p.get("layout-mode"))
        .and_then(|m| m.get("data"))
        .and_then(Value::as_u64)
        .is_none_or(|m| m != 2);
    let mut monitors = Vec::new();
    for lm in logical_monitors {
        let lm = lm.as_array()?;
        let (x, y) = (lm.first()?.as_f64()?, lm.get(1)?.as_f64()?);
        let scale = lm.get(2)?.as_f64().filter(|s| *s > 0.0)?;
        let transform = lm.get(3)?.as_u64()? as u32;
        let primary = lm.get(4)?.as_bool()?;
        // A logical monitor holds several monitors when they mirror each other: each gets the place.
        for spec in lm.get(5)?.as_array()? {
            let connector = kernel_name(spec.as_array()?.first()?.as_str()?);
            monitors.push(Placement { connector, x, y, scale, transform, primary });
        }
    }
    Some(Layout { logical, monitors })
}

/// KScreen's `kscreen-doctor -j` answer: `{"outputs": [{"name", "enabled", "connected", "pos": {x, y}, "scale",
/// "rotation", "priority"}]}`; priority 1 is the primary screen.
pub fn parse_kscreen(answer: &Value) -> Option<Layout> {
    let mut monitors = Vec::new();
    for o in answer.get("outputs")?.as_array()? {
        if o.get("enabled").and_then(Value::as_bool) != Some(true) || o.get("connected").and_then(Value::as_bool) == Some(false) {
            continue;
        }
        let pos = o.get("pos")?;
        let transform = match o.get("rotation").and_then(Value::as_u64).unwrap_or(1) {
            2 => 1,   // Left
            4 => 2,   // Inverted
            8 => 3,   // Right
            16 => 4,  // the flipped ones, where KScreen has them (not measured)
            32 => 5,
            64 => 6,
            128 => 7,
            _ => 0,   // None
        };
        monitors.push(Placement {
            connector: o.get("name")?.as_str()?.to_owned(),
            x: pos.get("x")?.as_f64()?,
            y: pos.get("y")?.as_f64()?,
            scale: o.get("scale").and_then(Value::as_f64).filter(|s| *s > 0.0).unwrap_or(1.0),
            transform,
            primary: o.get("priority").and_then(Value::as_u64) == Some(1),
        });
    }
    Some(Layout { logical: true, monitors })
}

/// Where the screens go, from the compositor's layout when there is one: each screen gets its place on
/// the remote desktop (`x`, `y`, physical pixels, the top-left screen at 0,0) and its place in the
/// compositor's coordinates (`stage`). Returns whether the layout was used.
pub fn place(screens: &mut [Screen], layout: Option<&Layout>) -> bool {
    let found: Vec<Option<&Placement>> = screens
        .iter()
        .map(|s| {
            let name = s.output.map(|o| o.name())?;
            layout?.monitors.iter().find(|p| p.connector == name)
        })
        .collect();
    let used = !screens.is_empty() && found.iter().all(Option::is_some);
    if used {
        let layout = layout.expect("found places come from a layout");
        let factor = if layout.logical {
            found.iter().flatten().map(|p| p.scale).fold(1.0f64, f64::max)
        } else {
            1.0
        };
        for (s, p) in screens.iter_mut().zip(&found) {
            let p = p.expect("all found");
            // A turned screen is as tall as its panel is wide (see `turn`).
            s.transform = p.transform;
            (s.width, s.height) = crate::turn::upright_size(p.transform, s.scan);
            s.x = (p.x * factor).round() as i32;
            s.y = (p.y * factor).round() as i32;
            s.stage = Stage { x: p.x, y: p.y, scale: if layout.logical { p.scale } else { 1.0 } };
            s.primary = p.primary;
        }
    } else {
        // No layout of the compositor's: the CRTC offsets, unless screens would lie on top of each other.
        let overlap = screens.iter().enumerate().any(|(i, a)| screens[i + 1..].iter().any(|b| overlaps(a, b)));
        let mut right = 0;
        for (i, s) in screens.iter_mut().enumerate() {
            if overlap {
                s.x = right;
                s.y = 0;
                right += s.width as i32;
            }
            s.stage = Stage { x: f64::from(s.x), y: f64::from(s.y), scale: 1.0 };
            s.primary = i == 0;
        }
    }
    // The remote desktop starts at 0,0 (the compositor's own coordinates stay as they are).
    let (min_x, min_y) = (
        screens.iter().map(|s| s.x).min().unwrap_or(0),
        screens.iter().map(|s| s.y).min().unwrap_or(0),
    );
    for s in screens.iter_mut() {
        s.x -= min_x;
        s.y -= min_y;
    }
    screens.sort_by_key(|s| (s.y, s.x));
    used
}

fn overlaps(a: &Screen, b: &Screen) -> bool {
    a.x < b.x + b.width as i32 && b.x < a.x + a.width as i32 && a.y < b.y + b.height as i32 && b.y < a.y + a.height as i32
}

/// The remote desktop's points to the compositor's coordinates, as parts of its whole area (0..1), for
/// the absolute pointer device: an absolute pointer covers the compositor's whole stage.
#[derive(Debug, Clone, Default)]
pub struct Mapper {
    screens: Vec<(i32, i32, u32, u32, Stage)>,
    stage: (f64, f64, f64, f64), // min x, min y, width, height
}

impl Mapper {
    pub fn new(screens: &[Screen]) -> Self {
        let rects: Vec<_> = screens.iter().map(|s| (s.x, s.y, s.width, s.height, s.stage)).collect();
        let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
        for (_, _, w, h, st) in &rects {
            x0 = x0.min(st.x);
            y0 = y0.min(st.y);
            x1 = x1.max(st.x + f64::from(*w) / st.scale);
            y1 = y1.max(st.y + f64::from(*h) / st.scale);
        }
        if rects.is_empty() {
            (x0, y0, x1, y1) = (0.0, 0.0, 1.0, 1.0);
        }
        Self { screens: rects, stage: (x0, y0, (x1 - x0).max(1.0), (y1 - y0).max(1.0)) }
    }

    /// A point of the remote desktop as parts (0..1) of the compositor's whole area. A point between
    /// screens (gaps, from mixed scales) goes to the nearest screen.
    pub fn to_stage(&self, x: i32, y: i32) -> (f64, f64) {
        let Some(&(sx, sy, w, h, st)) = self.screens.iter().min_by_key(|(sx, sy, w, h, _)| {
            let dx = (sx - x).max(0).max(x - (sx + *w as i32 - 1));
            let dy = (sy - y).max(0).max(y - (sy + *h as i32 - 1));
            i64::from(dx) * i64::from(dx) + i64::from(dy) * i64::from(dy)
        }) else {
            return (0.0, 0.0);
        };
        // A quarter into the pixel, not its middle: GNOME floors the pointer's place and KDE rounds it, and a
        // place at .5 went to the next pixel on KDE (19/11, VM 301: 513 for 512). At .25 both keep the pixel.
        let px = f64::from((x - sx).clamp(0, w as i32 - 1)) + 0.25;
        let py = f64::from((y - sy).clamp(0, h as i32 - 1)) + 0.25;
        let (x0, y0, width, height) = self.stage;
        (((st.x + px / st.scale - x0) / width).clamp(0.0, 1.0), ((st.y + py / st.scale - y0) / height).clamp(0.0, 1.0))
    }
}

// ---------------------------------------------------------------------------
// Asking the system (as root): logind for the session on the screen, Mutter as that session's user.

fn busctl(args: &[&str], user: Option<(u32, u32)>) -> Option<Value> {
    let mut cmd = Command::new("busctl");
    cmd.arg("--timeout=2").arg("--json=short");
    if let Some((uid, gid)) = user {
        let bus = format!("/run/user/{uid}");
        cmd.arg("--user")
            .env("DBUS_SESSION_BUS_ADDRESS", format!("unix:path={bus}/bus"))
            .env("XDG_RUNTIME_DIR", &bus)
            .uid(uid)
            .gid(gid);
    }
    let out = cmd.args(args).output().ok()?;
    if !out.status.success() {
        return None;
    }
    serde_json::from_slice(&out.stdout).ok()
}

/// The user of the session that has seat0's screen now (uid, its group), from logind.
pub(crate) fn screen_user() -> Option<(u32, u32)> {
    let seat = busctl(
        &["get-property", "org.freedesktop.login1", "/org/freedesktop/login1/seat/seat0", "org.freedesktop.login1.Seat",
          "ActiveSession"],
        None,
    )?;
    let session = seat.get("data")?.get(1)?.as_str()?.to_owned();
    let user = busctl(&["get-property", "org.freedesktop.login1", &session, "org.freedesktop.login1.Session", "User"], None)?;
    let uid = u32::try_from(user.get("data")?.get(0)?.as_u64()?).ok()?;
    // Their own runtime folder carries their group; the session bus lives there.
    let gid = std::fs::metadata(format!("/run/user/{uid}")).ok()?.gid();
    Some((uid, gid))
}

/// A notification on the screen, in the session that has it (urgent: it stays until dismissed). Whether it
/// went: there is no notification service at the login screen, for one.
pub fn notify(title: &str, words: &str) -> bool {
    let Some(user) = screen_user() else { return false };
    busctl(
        &["call", "org.freedesktop.Notifications", "/org/freedesktop/Notifications", "org.freedesktop.Notifications",
          "Notify", "susssasa{sv}i", "Portlight", "0", "dialog-warning", title, words, "0", "1", "urgency", "y", "2", "0"],
        Some(user),
    )
    .is_some()
}

/// KScreen's layout, asked as `user` in their Wayland session (KDE Plasma).
fn kscreen(user: (u32, u32)) -> Option<Layout> {
    let (uid, gid) = user;
    let runtime = format!("/run/user/{uid}");
    let socket = std::fs::read_dir(&runtime)
        .ok()?
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("wayland-") && !n.ends_with(".lock"))
        .min()?;
    let out = Command::new("kscreen-doctor")
        .arg("-j")
        .env("XDG_RUNTIME_DIR", &runtime)
        .env("WAYLAND_DISPLAY", socket)
        .env("DBUS_SESSION_BUS_ADDRESS", format!("unix:path={runtime}/bus"))
        .uid(uid)
        .gid(gid)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    parse_kscreen(&serde_json::from_slice(&out.stdout).ok()?)
}

/// The compositor's layout now: GNOME's Mutter, else KDE's KScreen; None when neither answers (no session
/// on the screen, another compositor).
pub fn current() -> Option<Layout> {
    let user = screen_user()?;
    let mutter = busctl(
        &["call", "org.gnome.Mutter.DisplayConfig", "/org/gnome/Mutter/DisplayConfig", "org.gnome.Mutter.DisplayConfig",
          "GetCurrentState"],
        Some(user),
    );
    match mutter.as_ref().and_then(parse_mutter) {
        Some(layout) => Some(layout),
        None => kscreen(user),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::Output;
    use drm::control::connector::Interface;

    fn screen(id: u32, x: i32, y: i32, w: u32, h: u32) -> Screen {
        let crtc: drm::control::crtc::Handle = drm::control::from_u32(id).unwrap();
        Screen {
            crtc,
            output: Some(Output { interface: Interface::Virtual, id }),
            x,
            y,
            width: w,
            height: h,
            scan: (w, h),
            transform: 0,
            stage: Stage::default(),
            primary: false,
        }
    }

    fn mutter(logical_monitors: Value, mode: Option<u64>) -> Value {
        let props = match mode {
            Some(m) => serde_json::json!({"layout-mode": {"type": "u", "data": m}}),
            None => serde_json::json!({}),
        };
        serde_json::json!({"type": "ua((ssss)a(siiddada{sv})a{sv})a(iiduba(ssss)a{sv})a{sv}",
                           "data": [1, [], logical_monitors, props]})
    }

    #[test]
    fn parses_mutters_answer_as_measured() {
        // VM 301, 19/11: four Virtual-N outputs switched on, side by side.
        let answer = mutter(
            serde_json::json!([[0, 0, 1.0, 0, true, [["Virtual-1", "unknown", "unknown", "unknown"]], {}],
                               [1024, 0, 1.0, 0, false, [["Virtual-2", "unknown", "unknown", "unknown"]], {}]]),
            Some(1),
        );
        let layout = parse_mutter(&answer).unwrap();
        assert!(layout.logical);
        assert_eq!(layout.monitors.len(), 2);
        assert_eq!((layout.monitors[1].connector.as_str(), layout.monitors[1].x), ("Virtual-2", 1024.0));
        assert!(layout.monitors[0].primary);
        assert!(!parse_mutter(&mutter(serde_json::json!([]), Some(2))).unwrap().logical);
        assert!(parse_mutter(&mutter(serde_json::json!([]), None)).unwrap().logical); // absent: logical
        assert!(parse_mutter(&serde_json::json!({"data": "nonsense"})).is_none());
    }

    #[test]
    fn mutters_connector_names_become_the_kernels() {
        // His desktop, 19/11: an RTX 3060 with a 4K on HDMI and three 1080p on DP; Mutter says "HDMI-2".
        let answer = mutter(
            serde_json::json!([[0, 1080, 1.0, 0, false, [["DP-4", "", "", ""]], {}],
                               [1920, 0, 1.0, 0, true, [["HDMI-2", "", "", ""]], {}],
                               [0, 0, 1.0, 0, false, [["DP-6", "", "", ""]], {}],
                               [5760, 1080, 1.0, 0, false, [["DP-5", "", "", ""]], {}]]),
            Some(1),
        );
        let layout = parse_mutter(&answer).unwrap();
        let names: Vec<_> = layout.monitors.iter().map(|m| m.connector.as_str()).collect();
        assert_eq!(names, ["DP-4", "HDMI-A-2", "DP-6", "DP-5"]);
        let out = |interface, id| Some(Output { interface, id });
        let mut screens = vec![screen(1, 0, 0, 3840, 2160), screen(2, 0, 0, 1920, 1080), screen(3, 0, 0, 1920, 1080),
                               screen(4, 0, 0, 1920, 1080)];
        (screens[0].output, screens[1].output) = (out(Interface::HDMIA, 2), out(Interface::DisplayPort, 4));
        (screens[2].output, screens[3].output) = (out(Interface::DisplayPort, 5), out(Interface::DisplayPort, 6));
        assert!(place(&mut screens, Some(&layout)));
        let got: Vec<_> = screens.iter().map(|s| (s.output.unwrap().name(), s.x, s.y, s.primary)).collect();
        assert_eq!(got, [("DP-6".to_owned(), 0, 0, false), ("HDMI-A-2".to_owned(), 1920, 0, true),
                         ("DP-4".to_owned(), 0, 1080, false), ("DP-5".to_owned(), 5760, 1080, false)]);
        assert_eq!(kernel_name("HDMI-B-1"), "HDMI-B-1");
        assert_eq!(kernel_name("None-1"), "Unknown-1");
        assert_eq!(kernel_name("eDP-1"), "eDP-1");
    }

    #[test]
    fn parses_kscreens_answer_as_measured() {
        // VM 301, 19/11, KDE Plasma: Virtual-1 turned Left, Virtual-2 below it; one switched off.
        let answer = serde_json::json!({"outputs": [
            {"name": "Virtual-1", "enabled": true, "connected": true, "pos": {"x": 0, "y": 0},
             "size": {"width": 768, "height": 1024}, "scale": 1, "rotation": 2, "priority": 1},
            {"name": "Virtual-2", "enabled": true, "connected": true, "pos": {"x": 0, "y": 1024},
             "size": {"width": 1024, "height": 768}, "scale": 1.5, "rotation": 1, "priority": 2},
            {"name": "Virtual-3", "enabled": false, "connected": true, "pos": {"x": 0, "y": 0}, "rotation": 1}]});
        let layout = parse_kscreen(&answer).unwrap();
        assert!(layout.logical);
        let got: Vec<_> = layout.monitors.iter().map(|m| (m.connector.as_str(), m.y, m.scale, m.transform, m.primary)).collect();
        assert_eq!(got, vec![("Virtual-1", 0.0, 1.0, 1, true), ("Virtual-2", 1024.0, 1.5, 0, false)]);
    }

    #[test]
    fn places_screens_by_the_compositors_layout() {
        // Every CRTC at 0,0 (one framebuffer each), as GNOME does; the layout is a 2x2 grid.
        let mut screens = vec![screen(1, 0, 0, 1920, 1080), screen(2, 0, 0, 1920, 1080), screen(3, 0, 0, 1280, 720),
                               screen(4, 0, 0, 1024, 768)];
        let layout = Layout {
            logical: true,
            monitors: [("Virtual-1", 0.0, 0.0), ("Virtual-2", 1920.0, 0.0), ("Virtual-3", 0.0, 1080.0),
                       ("Virtual-4", 1920.0, 1080.0)]
                .iter()
                .map(|(c, x, y)| Placement { connector: (*c).into(), x: *x, y: *y, scale: 1.0, transform: 0,
                                              primary: *c == "Virtual-2" })
                .collect(),
        };
        assert!(place(&mut screens, Some(&layout)));
        let at: Vec<_> = screens.iter().map(|s| (s.output.unwrap().id, s.x, s.y, s.primary)).collect();
        assert_eq!(at, vec![(1, 0, 0, false), (2, 1920, 0, true), (3, 0, 1080, false), (4, 1920, 1080, false)]);
    }

    #[test]
    fn mixed_scales_never_overlap_and_the_pointer_lands_on_the_right_screen() {
        // A 4K screen at scale 2 (1920 logical wide) left of a 1080p screen at scale 1.
        let mut screens = vec![screen(1, 0, 0, 3840, 2160), screen(2, 0, 0, 1920, 1080)];
        let layout = Layout {
            logical: true,
            monitors: vec![
                Placement { connector: "Virtual-1".into(), x: 0.0, y: 0.0, scale: 2.0, transform: 0, primary: true },
                Placement { connector: "Virtual-2".into(), x: 1920.0, y: 0.0, scale: 1.0, transform: 0, primary: false },
            ],
        };
        place(&mut screens, Some(&layout));
        assert_eq!((screens[0].x, screens[1].x), (0, 3840)); // 1920 logical × the largest scale
        let map = Mapper::new(&screens);
        // The stage is 3840 logical wide (1920 + 1920) and 1080 high.
        let (x, y) = map.to_stage(1920, 1080); // the middle of the 4K screen
        assert!((x * 3840.0 - 960.0).abs() < 1.0 && (y * 1080.0 - 540.0).abs() < 1.0, "{x} {y}");
        let (x, _) = map.to_stage(3840 + 960, 540); // the middle of the 1080p screen
        assert!((x * 3840.0 - 2880.0).abs() < 1.0, "{x}");
        // Below the 1080p screen, in the gap the scales leave: its nearest point (its bottom edge).
        let (x, y) = map.to_stage(3840 + 900, 1200);
        assert!((x * 3840.0 - 2820.25).abs() < 0.01 && y > 0.999, "{x} {y}");
        // Just right of the 4K screen's edge, lower down: nearer the 4K screen, so its right edge.
        let (x, y) = map.to_stage(3840 + 100, 1500);
        assert!((x * 3840.0 - 1919.625).abs() < 0.01 && (y * 1080.0 - 750.125).abs() < 0.01, "{x} {y}");
    }

    #[test]
    fn without_a_layout_screens_on_top_of_each_other_go_side_by_side() {
        let mut screens = vec![screen(1, 0, 0, 1920, 1080), screen(2, 0, 0, 1280, 1024)];
        assert!(!place(&mut screens, None));
        assert_eq!(screens.iter().map(|s| (s.x, s.y)).collect::<Vec<_>>(), vec![(0, 0), (1920, 0)]);
        // X11: one framebuffer, the CRTC offsets are the layout already.
        let mut x11 = vec![screen(1, 1920, 0, 1920, 1080), screen(2, 0, 0, 1920, 1080)];
        place(&mut x11, None);
        assert_eq!(x11.iter().map(|s| (s.output.unwrap().id, s.x)).collect::<Vec<_>>(), vec![(2, 0), (1, 1920)]);
        // A screen the layout does not name: the whole layout is left aside.
        let layout = Layout { logical: true, monitors: vec![] };
        let mut one = vec![screen(1, 0, 0, 800, 600)];
        assert!(!place(&mut one, Some(&layout)));
    }

    #[test]
    fn a_turned_screen_stands_upright_beside_the_others() {
        // A 1920×1080 panel turned to portrait (transform 1) left of a 1920×1080 screen, as Mutter places them.
        let mut screens = vec![screen(1, 0, 0, 1920, 1080), screen(2, 0, 0, 1920, 1080)];
        let layout = Layout {
            logical: true,
            monitors: vec![
                Placement { connector: "Virtual-1".into(), x: 0.0, y: 0.0, scale: 1.0, transform: 1, primary: true },
                Placement { connector: "Virtual-2".into(), x: 1080.0, y: 0.0, scale: 1.0, transform: 0, primary: false },
            ],
        };
        place(&mut screens, Some(&layout));
        let s = &screens[0];
        assert_eq!((s.width, s.height, s.scan, s.transform), (1080, 1920, (1920, 1080), 1));
        assert_eq!((screens[1].x, screens[1].width), (1080, 1920));
        let (x, y) = Mapper::new(&screens).to_stage(540, 1500); // on the portrait screen
        assert!((x * 3000.0 - 540.25).abs() < 0.01 && (y * 1920.0 - 1500.25).abs() < 0.01, "{x} {y}");
    }

    #[test]
    fn one_screen_maps_straight() {
        let mut screens = vec![screen(1, 0, 0, 1920, 1080)];
        place(&mut screens, None);
        let map = Mapper::new(&screens);
        let (x, y) = map.to_stage(960, 540);
        // Floored (GNOME) or rounded (KDE), the place stays pixel 960, 540.
        assert!((x * 1920.0 - 960.25).abs() < 0.01 && (y * 1080.0 - 540.25).abs() < 0.01);
        assert_eq!(((x * 1920.0).floor(), (x * 1920.0).round()), (960.0, 960.0));
    }
}
