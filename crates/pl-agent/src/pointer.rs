//! The mouse pointer for the viewer. Compositors draw it on its own plane, so it
//! is never in the screen picture: we read that plane and send the pointer as
//! an RDP pointer (picture + hotspot). The viewer's app draws it itself, so it
//! follows the hand at once instead of waiting for the next video frame.
//!
//! Position updates go out only when the pointer moved on its own (an app, or
//! someone at the computer), never as an echo of the viewer's own mouse.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::time::{Duration, Instant};

use ironrdp_pdu::pointer::PointerPositionAttribute;
use ironrdp_server::{DisplayUpdate, RGBAPointer};

use crate::capture::{Cursor, Frame};

/// Largest pointer side every RDP client accepts (without the large-pointer extension).
const MAX_SIDE: i32 = 96;
/// After the viewer's last mouse move, the time the compositor gets to follow
/// it before the cursor plane's position is trusted again.
const SETTLE: Duration = Duration::from_millis(150);

/// The viewer's last absolute mouse position and when it arrived.
pub type LastInput = Option<((i32, i32), Instant)>;

#[derive(Default)]
pub struct Tracker {
    /// Picture hash and hotspot of the pointer the viewer has now.
    sent: Option<(u64, (i32, i32))>,
    hidden: bool,
    /// Last position accounted for (sent, or explained by the viewer's input).
    known_pos: Option<(i32, i32)>,
    /// Real GPUs do not tell the hotspot: learned per picture from the viewer's moves.
    learned: HashMap<u64, (i32, i32)>,
}

impl Tracker {
    /// Forget what the viewer has (a new viewer connected); learned hotspots stay.
    pub fn reset(&mut self) {
        self.sent = None;
        self.hidden = false;
        self.known_pos = None;
    }

    /// One look at the cursor plane -> the updates the viewer needs.
    pub fn update(&mut self, cursor: Option<&Cursor>, input: LastInput, now: Instant) -> Vec<DisplayUpdate> {
        let mut out = Vec::new();
        let Some(c) = cursor else {
            if !self.hidden {
                self.hidden = true;
                self.sent = None;
                out.push(DisplayUpdate::HidePointer);
            }
            return out;
        };
        let img = &c.image;
        let key = picture_hash(img);
        let settled = input.is_none_or(|(_, t)| now.saturating_duration_since(t) >= SETTLE);

        let hot = match c.hotspot {
            Some(h) => h,
            None => {
                if let Some(((ix, iy), _)) = input
                    && settled
                {
                    let est = (ix - c.x, iy - c.y);
                    if (0..img.width as i32).contains(&est.0) && (0..img.height as i32).contains(&est.1) {
                        self.learned.insert(key, est);
                    }
                }
                self.learned.get(&key).copied().unwrap_or_else(|| visible_top_left(img))
            }
        };

        if self.sent != Some((key, hot)) {
            match to_rdp(img, hot) {
                Some(p) => {
                    out.push(DisplayUpdate::RGBAPointer(p));
                    self.sent = Some((key, hot));
                    self.hidden = false;
                }
                None => {
                    // A fully transparent picture: the same as no pointer.
                    if !self.hidden {
                        self.hidden = true;
                        out.push(DisplayUpdate::HidePointer);
                    }
                    self.sent = Some((key, hot));
                    return out;
                }
            }
        }

        let pos = (c.x + hot.0, c.y + hot.1);
        if settled && self.known_pos != Some(pos) {
            let echo = input.is_some_and(|((ix, iy), _)| (ix - pos.0).abs() <= 2 && (iy - pos.1).abs() <= 2);
            if !echo {
                out.push(DisplayUpdate::PointerPosition(PointerPositionAttribute {
                    x: pos.0.clamp(0, i32::from(u16::MAX)) as u16,
                    y: pos.1.clamp(0, i32::from(u16::MAX)) as u16,
                }));
            }
            self.known_pos = Some(pos);
        }
        out
    }
}

fn picture_hash(img: &Frame) -> u64 {
    let mut h = DefaultHasher::new();
    (img.width, img.height, img.stride).hash(&mut h);
    img.data.hash(&mut h);
    h.finish()
}

fn alpha(img: &Frame, x: i32, y: i32) -> u8 {
    img.data[y as usize * img.stride + x as usize * 4 + 3]
}

/// Box of the pixels that show (alpha > 0): (x0, y0, x1, y1), ends exclusive.
fn visible_box(img: &Frame) -> Option<(i32, i32, i32, i32)> {
    let (w, h) = (img.width as i32, img.height as i32);
    let mut b: Option<(i32, i32, i32, i32)> = None;
    for y in 0..h {
        for x in 0..w {
            if alpha(img, x, y) != 0 {
                b = Some(match b {
                    None => (x, y, x + 1, y + 1),
                    Some((x0, y0, x1, y1)) => (x0.min(x), y0.min(y), x1.max(x + 1), y1.max(y + 1)),
                });
            }
        }
    }
    b
}

/// Best guess while the hotspot is unknown: arrows have their tip there.
fn visible_top_left(img: &Frame) -> (i32, i32) {
    visible_box(img).map_or((0, 0), |(x0, y0, _, _)| (x0, y0))
}

/// Keep at most MAX_SIDE pixels of [b0, b1), with the hotspot inside.
fn fit(b0: i32, b1: i32, hot: i32) -> (i32, i32) {
    if b1 - b0 <= MAX_SIDE {
        return (b0, b1);
    }
    let start = (hot - MAX_SIDE / 4).clamp(b0, b1 - MAX_SIDE);
    (start, start + MAX_SIDE)
}

/// Cursor plane picture -> RDP 32-bit pointer: cropped to what shows, straight
/// (not premultiplied) alpha, rows bottom-up as RDP wants them. None when
/// nothing shows.
pub fn to_rdp(img: &Frame, hot: (i32, i32)) -> Option<RGBAPointer> {
    let (bx0, by0, bx1, by1) = visible_box(img)?;
    let hx = hot.0.clamp(0, img.width as i32 - 1);
    let hy = hot.1.clamp(0, img.height as i32 - 1);
    let (x0, x1) = fit(bx0.min(hx), bx1.max(hx + 1), hx);
    let (y0, y1) = fit(by0.min(hy), by1.max(hy + 1), hy);
    let (w, h) = (x1 - x0, y1 - y0);
    let mut data = Vec::with_capacity((w * h * 4) as usize);
    for y in (y0..y1).rev() {
        let row = &img.data[y as usize * img.stride..];
        for x in x0..x1 {
            let p = &row[x as usize * 4..x as usize * 4 + 4];
            let a = u32::from(p[3]);
            let un = |c: u8| -> u8 {
                match a {
                    0 => 0,
                    255 => c,
                    _ => ((u32::from(c) * 255 + a / 2) / a).min(255) as u8,
                }
            };
            data.extend_from_slice(&[un(p[0]), un(p[1]), un(p[2]), p[3]]);
        }
    }
    Some(RGBAPointer {
        cache_index: 0,
        width: w as u16,
        height: h as u16,
        hot_x: (hx - x0) as u16,
        hot_y: (hy - y0) as u16,
        data,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 64x64 cursor buffer with an opaque 3x4 block at (10, 20) and one
    /// half-transparent white pixel (premultiplied) at (12, 23).
    fn picture() -> Frame {
        let (w, h) = (64u32, 64u32);
        let stride = w as usize * 4;
        let mut data = vec![0u8; stride * h as usize];
        for y in 20..24 {
            for x in 10..13 {
                data[y * stride + x * 4..y * stride + x * 4 + 4].copy_from_slice(&[0, 0, 0, 255]);
            }
        }
        data[23 * stride + 12 * 4..23 * stride + 12 * 4 + 4].copy_from_slice(&[128, 128, 128, 128]);
        Frame { width: w, height: h, stride, data }
    }

    fn cursor(x: i32, y: i32, hotspot: Option<(i32, i32)>) -> Cursor {
        let fb = drm::control::from_u32(7).unwrap();
        Cursor { x, y, hotspot, fb, read_at: Instant::now(), image: picture() }
    }

    #[test]
    fn crops_flips_and_unpremultiplies() {
        let p = to_rdp(&picture(), (10, 20)).unwrap();
        assert_eq!((p.width, p.height, p.hot_x, p.hot_y), (3, 4, 0, 0));
        // First row sent is the bottom one (y = 23); its last pixel is the half-transparent white.
        assert_eq!(&p.data[8..12], &[255, 255, 255, 128]);
        assert_eq!(&p.data[0..4], &[0, 0, 0, 255]);
    }

    #[test]
    fn hotspot_outside_the_visible_part_stays_inside_the_pointer() {
        let p = to_rdp(&picture(), (5, 5)).unwrap();
        assert_eq!((p.width, p.height, p.hot_x, p.hot_y), (8, 19, 0, 0));
    }

    #[test]
    fn nothing_visible_is_no_pointer() {
        let mut f = picture();
        f.data.fill(0);
        assert!(to_rdp(&f, (0, 0)).is_none());
    }

    #[test]
    fn big_pointers_are_cut_to_96() {
        let (w, h) = (256u32, 256u32);
        let stride = w as usize * 4;
        let mut data = vec![0u8; stride * h as usize];
        for y in 0..200 {
            for x in 0..200 {
                data[y * stride + x * 4 + 3] = 255;
            }
        }
        let p = to_rdp(&Frame { width: w, height: h, stride, data }, (150, 150)).unwrap();
        assert_eq!((p.width, p.height), (96, 96));
        // The window may not run past the visible part (ends at 200): it starts at 104.
        assert_eq!((p.hot_x, p.hot_y), (46, 46));
    }

    #[test]
    fn driver_hotspot_first_look_sends_picture_and_position() {
        let mut t = Tracker::default();
        let now = Instant::now();
        let out = t.update(Some(&cursor(100, 200, Some((10, 20)))), None, now);
        assert!(matches!(out[0], DisplayUpdate::RGBAPointer(_)));
        assert!(matches!(out[1], DisplayUpdate::PointerPosition(PointerPositionAttribute { x: 110, y: 220 })));
        // Nothing changed: nothing to send.
        assert!(t.update(Some(&cursor(100, 200, Some((10, 20)))), None, now).is_empty());
    }

    #[test]
    fn the_viewers_own_moves_are_not_echoed() {
        let mut t = Tracker::default();
        let t0 = Instant::now();
        t.update(Some(&cursor(100, 200, Some((10, 20)))), None, t0);
        // The viewer moves to (400, 300); the plane is still on its way (lag).
        let input = Some(((400, 300), t0));
        assert!(t.update(Some(&cursor(300, 250, Some((10, 20)))), input, t0 + Duration::from_millis(10)).is_empty());
        // The plane arrives where the viewer put it.
        assert!(t.update(Some(&cursor(390, 280, Some((10, 20)))), input, t0 + Duration::from_millis(400)).is_empty());
        // Later something else moves the pointer: the viewer is told.
        let out = t.update(Some(&cursor(500, 500, Some((10, 20)))), input, t0 + Duration::from_secs(2));
        assert!(matches!(out[0], DisplayUpdate::PointerPosition(PointerPositionAttribute { x: 510, y: 520 })));
    }

    #[test]
    fn real_gpu_hotspot_is_learned_from_the_viewers_move() {
        let mut t = Tracker::default();
        let t0 = Instant::now();
        // No driver hotspot: the guess is the visible top-left (10, 20).
        let out = t.update(Some(&cursor(0, 0, None)), None, t0);
        match &out[0] {
            DisplayUpdate::RGBAPointer(p) => assert_eq!((p.hot_x, p.hot_y), (0, 0)),
            _ => panic!("expected the picture"),
        }
        // The viewer put the pointer at (412, 321) and the plane sits at (400, 300):
        // the tip is at (12, 21) in the buffer -> the picture is sent again with it.
        let input = Some(((412, 321), t0));
        let out = t.update(Some(&cursor(400, 300, None)), input, t0 + Duration::from_millis(300));
        match &out[0] {
            DisplayUpdate::RGBAPointer(p) => assert_eq!((p.hot_x, p.hot_y), (2, 1)),
            _ => panic!("expected the picture again"),
        }
        assert_eq!(out.len(), 1, "the position is the viewer's own: no echo");
    }

    #[test]
    fn hidden_once_then_shown_again() {
        let mut t = Tracker::default();
        let now = Instant::now();
        t.update(Some(&cursor(0, 0, Some((10, 20)))), None, now);
        let out = t.update(None, None, now);
        assert!(matches!(out[..], [DisplayUpdate::HidePointer]));
        assert!(t.update(None, None, now).is_empty());
        let out = t.update(Some(&cursor(0, 0, Some((10, 20)))), None, now);
        assert!(matches!(out[0], DisplayUpdate::RGBAPointer(_)));
    }
}
