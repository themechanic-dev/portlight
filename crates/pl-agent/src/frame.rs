//! A captured picture, the same on every system.

/// BGRX bytes, `stride` bytes per row.
#[derive(Clone)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub stride: usize,
    pub data: Vec<u8>,
}

use crate::server::{CursorPic, Place};

/// Whether the pointer's picture falls on screen `place` at all.
pub fn overlaps(place: &Place, c: &CursorPic) -> bool {
    let (px, py) = (place.x, place.y);
    let (pr, pb) = (px + place.width as i32, py + place.height as i32);
    c.x < pr && c.x + c.width as i32 > px && c.y < pb && c.y + c.height as i32 > py
}

/// The pointer drawn into screen `place`'s picture (M14: a recording has it; the viewer draws its own over the
/// screen). Its colours over the picture's by its alpha.
pub fn draw_cursor(frame: &mut Frame, place: &Place, c: &CursorPic) {
    let (w, h) = (c.width as i32, c.height as i32);
    for cy in 0..h {
        let dy = c.y - place.y + cy;
        if dy < 0 || dy >= frame.height as i32 {
            continue;
        }
        let row = dy as usize * frame.stride;
        for cx in 0..w {
            let dx = c.x - place.x + cx;
            if dx < 0 || dx >= frame.width as i32 {
                continue;
            }
            let s = (cy * w + cx) as usize * 4;
            let Some(src) = c.bgra.get(s..s + 4) else { return };
            let a = u32::from(src[3]);
            if a == 0 {
                continue;
            }
            let d = row + dx as usize * 4;
            let Some(dst) = frame.data.get_mut(d..d + 3) else { continue };
            for k in 0..3 {
                let (s, d) = (u32::from(src[k]), u32::from(dst[k]));
                dst[k] = if c.premultiplied {
                    (s + d * (255 - a) / 255).min(255) as u8
                } else {
                    ((s * a + d * (255 - a)) / 255) as u8
                };
            }
        }
    }
}

/// Each output pixel's source pixels along one side, `src` to `dst` (smaller or the same): where they start and
/// their weights (out of 256, by how much of the output pixel each covers: an area filter, kind to text).
fn taps(src: u32, dst: u32) -> Vec<(usize, Vec<u32>)> {
    let scale = f64::from(src) / f64::from(dst);
    (0..dst)
        .map(|i| {
            let (a, b) = (f64::from(i) * scale, (f64::from(i + 1) * scale).min(f64::from(src)));
            let first = a.floor() as usize;
            let last = ((b.ceil() as usize).max(first + 1)).min(src as usize);
            let mut w: Vec<u32> = (first..last)
                .map(|j| {
                    let cover = (b.min(j as f64 + 1.0) - a.max(j as f64)).max(0.0);
                    (cover / (b - a) * 256.0).round() as u32
                })
                .collect();
            // The weights add up to 256 exactly: the rounding goes to the largest.
            let sum: u32 = w.iter().sum();
            if let Some(m) = w.iter_mut().max() {
                *m = (*m + 256).saturating_sub(sum);
            }
            (first, w)
        })
        .collect()
}

/// `frame` made `w`×`h` (not larger than it), for a screen larger than the encoder takes (`server::Fit`).
/// Rows go to a few threads: a 5120×1440 screen is 5.5 million pixels a picture.
pub fn scaled(frame: &Frame, w: u32, h: u32) -> Frame {
    let (w, h) = (w.min(frame.width).max(1), h.min(frame.height).max(1));
    let (tx, ty) = (taps(frame.width, w), taps(frame.height, h));
    let stride = w as usize * 4;
    let mut data = vec![0u8; stride * h as usize];
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).clamp(1, 4);
    let band = (h as usize).div_ceil(threads);
    std::thread::scope(|scope| {
        for (n, rows) in data.chunks_mut(band * stride).enumerate() {
            let (tx, ty) = (&tx, &ty);
            scope.spawn(move || {
                let mut column = vec![0u32; frame.width as usize * 4];
                for (r, out) in rows.chunks_exact_mut(stride).enumerate() {
                    // The source rows of this output row, weighted, into one row...
                    let (first, weights) = &ty[n * band + r];
                    column.fill(0);
                    for (k, wy) in weights.iter().enumerate() {
                        let src = &frame.data[(first + k) * frame.stride..][..frame.width as usize * 4];
                        for (c, &v) in column.iter_mut().zip(src) {
                            *c += wy * u32::from(v);
                        }
                    }
                    // ...then that row's pixels, weighted, into each output pixel.
                    for (x, px) in out.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                        let (first, weights) = &tx[x];
                        let mut sum = [0u32; 4];
                        for (k, wx) in weights.iter().enumerate() {
                            let c = &column[(first + k) * 4..][..4];
                            for ch in 0..4 {
                                sum[ch] += wx * c[ch];
                            }
                        }
                        for ch in 0..4 {
                            px[ch] = ((sum[ch] + (1 << 15)) >> 16).min(255) as u8;
                        }
                    }
                }
            });
        }
    });
    Frame { width: w, height: h, stride, data }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grey(w: u32, h: u32) -> Frame {
        Frame { width: w, height: h, stride: w as usize * 4, data: vec![100; (w * h * 4) as usize] }
    }

    fn cursor(x: i32, y: i32, premultiplied: bool) -> CursorPic {
        // 2x1: an opaque white pixel, then a half see-through black one.
        let bgra = vec![255, 255, 255, 255, 0, 0, 0, 128];
        CursorPic { x, y, width: 2, height: 1, bgra, premultiplied, seq: 1 }
    }

    #[test]
    fn a_picture_goes_smaller_by_its_areas() {
        // 4×2 → 2×1: each output pixel is the mean of a 2×2 block.
        let mut f = grey(4, 2);
        for (i, px) in f.data.chunks_exact_mut(4).enumerate() {
            let v = [0u8, 40, 100, 200, 20, 60, 120, 255][i];
            px.copy_from_slice(&[v, v, v, 255]);
        }
        let s = scaled(&f, 2, 1);
        assert_eq!((s.width, s.height, s.stride), (2, 1, 8));
        assert_eq!(&s.data[..3], &[30, 30, 30]); // (0 + 40 + 20 + 60) / 4
        assert_eq!(&s.data[4..7], &[169, 169, 169]); // (100 + 200 + 120 + 255) / 4 = 168.75
        // 4 → 3 (three quarters, as 5120 → 3840): the middle output pixel is half of each middle source pixel.
        let mut g = grey(4, 1);
        for (i, px) in g.data.chunks_exact_mut(4).enumerate() {
            let v = [0u8, 0, 200, 200][i];
            px.copy_from_slice(&[v, v, v, 255]);
        }
        let s = scaled(&g, 3, 1);
        assert_eq!([s.data[0], s.data[4], s.data[8]], [0, 100, 200]);
        // A flat picture stays flat at any size, and the weights always add up to 256.
        let s = scaled(&grey(5120, 1440), 3840, 1080);
        assert_eq!((s.width, s.height), (3840, 1080));
        assert!(s.data.iter().all(|&v| v == 100));
        for (src, dst) in [(5120, 3840), (1441, 1080), (7680, 3840), (1920, 1280), (1080, 720), (7, 3)] {
            for (_, w) in taps(src, dst) {
                assert_eq!(w.iter().sum::<u32>(), 256, "{src} → {dst}");
            }
        }
    }

    #[test]
    fn the_pointer_is_drawn_where_it_is_on_the_screen() {
        // The second screen starts at x 100: the pointer at desktop (103, 2) is at (3, 2) in its picture.
        let place = Place { x: 100, y: 0, width: 8, height: 4, primary: false };
        let mut f = grey(8, 4);
        assert!(overlaps(&place, &cursor(103, 2, false)));
        draw_cursor(&mut f, &place, &cursor(103, 2, false));
        let at = |x: usize, y: usize| &f.data[y * f.stride + x * 4..][..3];
        assert_eq!(at(3, 2), &[255, 255, 255], "the opaque pixel");
        assert_eq!(at(4, 2), &[49, 49, 49], "half of black over grey 100");
        assert_eq!(at(2, 2), &[100, 100, 100], "untouched around it");
        // Premultiplied (Linux): black at half is 0 already multiplied: grey halves the same way.
        let mut g = grey(8, 4);
        draw_cursor(&mut g, &place, &cursor(103, 2, true));
        assert_eq!(&g.data[2 * g.stride + 4 * 4..][..3], &[49, 49, 49]);
        // On the first screen, or half off its edge: nothing, or only what is on it.
        assert!(!overlaps(&Place { x: 0, y: 0, width: 100, height: 4, primary: true }, &cursor(103, 2, false)));
        let mut e = grey(8, 4);
        draw_cursor(&mut e, &place, &cursor(107, 3, false));
        assert_eq!(&e.data[3 * e.stride + 7 * 4..][..3], &[255, 255, 255]);
    }
}
