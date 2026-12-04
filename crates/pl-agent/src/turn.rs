//! Turned screens (M2, 19/11/2026). The compositor may show a screen turned (portrait, upside down): Mutter's
//! and Wayland's transform, 0 normal, 1, 2, 3 = turned 90°, 180°, 270° counter-clockwise, 4–7 the same after a
//! flip about the vertical axis.
//!
//! Measured on VM 301 (qxl, no turning in the hardware: the plane's rotation stays 0): Mutter draws the screen
//! already turned into a framebuffer of the panel's own size. At transform 1 the top bar lies along the
//! buffer's left edge and the dock along its bottom; at 3 the top bar along the right edge and the dock along
//! the top. So the picture is turned back (`upright`) before it is encoded, and a turned screen's size on the
//! remote desktop is the panel's, swapped for 90° and 270°. Transforms 1 and 3 are measured; 2 and the flipped
//! ones follow the same definition.

use crate::capture::Frame;

/// The size of a screen as seen, from its scanout buffer's (`raw`).
pub fn upright_size(transform: u32, raw: (u32, u32)) -> (u32, u32) {
    if transform % 2 == 1 { (raw.1, raw.0) } else { raw }
}

/// Where the point (x, y) of the screen as seen lies in the scanout buffer of size `raw`.
pub fn to_scanout(transform: u32, raw: (u32, u32), x: i32, y: i32) -> (i32, i32) {
    let (w, h) = (raw.0 as i32, raw.1 as i32);
    match transform {
        1 => (y, h - 1 - x),
        2 => (w - 1 - x, h - 1 - y),
        3 => (w - 1 - y, x),
        4 => (w - 1 - x, y),
        5 => (y, x),
        6 => (x, h - 1 - y),
        7 => (w - 1 - y, h - 1 - x),
        _ => (x, y),
    }
}

/// Where the scanout buffer's point (x, y) lies on the screen as seen (the other way of `to_scanout`).
pub fn from_scanout(transform: u32, raw: (u32, u32), x: i32, y: i32) -> (i32, i32) {
    let (w, h) = (raw.0 as i32, raw.1 as i32);
    match transform {
        1 => (h - 1 - y, x),
        2 => (w - 1 - x, h - 1 - y),
        3 => (y, w - 1 - x),
        4 => (w - 1 - x, y),
        5 => (y, x),
        6 => (x, h - 1 - y),
        7 => (h - 1 - y, w - 1 - x),
        _ => (x, y),
    }
}

/// The picture of a turned screen, turned back upright (4 bytes a pixel in and out).
pub fn upright(frame: &Frame, transform: u32) -> Frame {
    if transform == 0 {
        return frame.clone();
    }
    let raw = (frame.width, frame.height);
    let (w, h) = upright_size(transform, raw);
    let stride = w as usize * 4;
    let mut data = vec![0u8; stride * h as usize];
    for y in 0..h as i32 {
        let row = &mut data[y as usize * stride..(y as usize + 1) * stride];
        for x in 0..w as i32 {
            let (sx, sy) = to_scanout(transform, raw, x, y);
            let s = sy as usize * frame.stride + sx as usize * 4;
            row[x as usize * 4..x as usize * 4 + 4].copy_from_slice(&frame.data[s..s + 4]);
        }
    }
    Frame { width: w, height: h, stride, data }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 3×2 buffer whose pixels are numbered 0..6 (the number in the first byte).
    fn numbered(w: u32, h: u32) -> Frame {
        let mut data = Vec::new();
        for i in 0..w * h {
            data.extend_from_slice(&[i as u8, 0, 0, 0]);
        }
        Frame { width: w, height: h, stride: w as usize * 4, data }
    }

    fn pixels(f: &Frame) -> Vec<u8> {
        f.data.chunks(4).map(|p| p[0]).collect()
    }

    #[test]
    fn both_ways_meet_for_every_transform() {
        let raw = (5, 3);
        for t in 0..8 {
            let (w, h) = upright_size(t, raw);
            for y in 0..h as i32 {
                for x in 0..w as i32 {
                    let (sx, sy) = to_scanout(t, raw, x, y);
                    assert!((0..5).contains(&sx) && (0..3).contains(&sy), "t{t} ({x},{y}) -> ({sx},{sy})");
                    assert_eq!(from_scanout(t, raw, sx, sy), (x, y), "t{t}");
                }
            }
        }
    }

    #[test]
    fn as_measured_on_vm_301() {
        // Transform 1: the screen's top edge is the buffer's left edge, its left edge the buffer's bottom.
        let raw = (1920, 1080);
        assert_eq!(upright_size(1, raw), (1080, 1920));
        assert_eq!(to_scanout(1, raw, 500, 0).0, 0); // top edge → left edge
        assert_eq!(to_scanout(1, raw, 0, 700).1, 1079); // left edge → bottom edge
        // Transform 3: the top edge is the buffer's right edge, the left edge its top.
        assert_eq!(to_scanout(3, raw, 500, 0).0, 1919);
        assert_eq!(to_scanout(3, raw, 0, 700).1, 0);
    }

    #[test]
    fn pictures_are_turned_back_upright() {
        // Buffer (3×2):  0 1 2      At transform 1 the upright screen (2×3) is:  3 0
        //                3 4 5                                                    4 1
        //                                                                         5 2
        let raw = numbered(3, 2);
        let up = upright(&raw, 1);
        assert_eq!((up.width, up.height), (2, 3));
        assert_eq!(pixels(&up), vec![3, 0, 4, 1, 5, 2]);
        assert_eq!(pixels(&upright(&raw, 2)), vec![5, 4, 3, 2, 1, 0]);
        assert_eq!(pixels(&upright(&raw, 3)), vec![2, 5, 1, 4, 0, 3]);
        assert_eq!(pixels(&upright(&raw, 0)), pixels(&raw));
    }
}
