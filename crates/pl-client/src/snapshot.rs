//! Screenshots for Claude (M6): a part of the remote desktop, from the screens' newest pictures, made smaller
//! to fit (Claude sees up to about 1280×800 best) and given as PNG.
//!
//! Each output pixel is the average of a few points of the desktop under it (more when it is made much
//! smaller), so small text stays readable. Parts of the box no screen covers are black.

use crate::screens::Screens;
use crate::yuv::bt709_full;

/// A picture for Claude: its size and its PNG bytes.
pub struct Shot {
    pub width: u32,
    pub height: u32,
    pub png: Vec<u8>,
    /// How many screens in the box had a picture (none yet, right after connecting).
    pub pictures: usize,
}

/// The output size for a box of `w`×`h` within `max_w`×`max_h`: never made bigger.
pub fn fit(w: u32, h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    if w == 0 || h == 0 {
        return (0, 0);
    }
    let scale = (max_w as f64 / w as f64).min(max_h as f64 / h as f64).min(1.0);
    (((w as f64 * scale).round() as u32).max(1), ((h as f64 * scale).round() as u32).max(1))
}

/// The box (`x`, `y`, `w`, `h`, in desktop pixels) as an RGB picture of `out_w`×`out_h`, and how many
/// screens in it had a picture.
pub fn rgb(screens: &Screens, x: i64, y: i64, w: u32, h: u32, out_w: u32, out_h: u32) -> (Vec<u8>, usize) {
    let (ow, oh) = (out_w as usize, out_h as usize);
    if ow == 0 || oh == 0 {
        return (Vec::new(), 0);
    }
    let mut sum = vec![0u32; ow * oh * 3];
    let mut pictures = 0;
    let step_x = w as f64 / out_w as f64;
    let step_y = h as f64 / out_h as f64;
    // Points per output pixel, each way: 1 when not made smaller, up to 4.
    let k = (step_x.max(step_y).ceil() as usize).clamp(1, 4);
    for place in screens.places() {
        let Some(screen) = screens.get(place.surface) else { continue };
        let (px0, py0) = (place.x as f64, place.y as f64);
        let (px1, py1) = (px0 + place.width as f64, py0 + place.height as f64);
        // The output rows and columns this screen touches.
        let col0 = (((px0 - x as f64) / step_x).floor().max(0.0) as usize).min(ow);
        let col1 = (((px1 - x as f64) / step_x).ceil().max(0.0) as usize).min(ow);
        let row0 = (((py0 - y as f64) / step_y).floor().max(0.0) as usize).min(oh);
        let row1 = (((py1 - y as f64) / step_y).ceil().max(0.0) as usize).min(oh);
        if col0 >= col1 || row0 >= row1 {
            continue;
        }
        let seen = screen.with_newest(|pic| {
            if pic.width == 0 || pic.height == 0 {
                return false;
            }
            let sx = pic.width as f64 / place.width as f64;
            let sy = pic.height as f64 / place.height as f64;
            for row in row0..row1 {
                for col in col0..col1 {
                    let mut acc = [0u32; 3];
                    for j in 0..k {
                        let dy = y as f64 + (row as f64 + (j as f64 + 0.5) / k as f64) * step_y;
                        if dy < py0 || dy >= py1 {
                            continue;
                        }
                        let py = (((dy - py0) * sy) as usize).min(pic.height as usize - 1);
                        for i in 0..k {
                            let dx = x as f64 + (col as f64 + (i as f64 + 0.5) / k as f64) * step_x;
                            if dx < px0 || dx >= px1 {
                                continue;
                            }
                            let px = (((dx - px0) * sx) as usize).min(pic.width as usize - 1);
                            let c = (py / 2) * pic.uv_stride + px / 2;
                            let [r, g, b] = bt709_full(pic.y[py * pic.y_stride + px], pic.u[c], pic.v[c]);
                            acc[0] += u32::from(r);
                            acc[1] += u32::from(g);
                            acc[2] += u32::from(b);
                        }
                    }
                    let o = (row * ow + col) * 3;
                    sum[o] += acc[0];
                    sum[o + 1] += acc[1];
                    sum[o + 2] += acc[2];
                }
            }
            true
        });
        if seen == Some(true) {
            pictures += 1;
        }
    }
    let n = (k * k) as u32;
    (sum.into_iter().map(|v| ((v + n / 2) / n).min(255) as u8).collect(), pictures)
}

/// The box as PNG, fitted within `max_w`×`max_h`.
pub fn shot(screens: &Screens, x: i64, y: i64, w: u32, h: u32, max_w: u32, max_h: u32) -> anyhow::Result<Shot> {
    let (ow, oh) = fit(w, h, max_w, max_h);
    anyhow::ensure!(ow > 0 && oh > 0, "nothing to show: the box is empty");
    let (pixels, pictures) = rgb(screens, x, y, w, h, ow, oh);
    let png = crate::pngenc::rgb(ow, oh, &pixels)?;
    Ok(Shot { width: ow, height: oh, png, pictures })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::screens::{Picture, Place};

    /// A screen of one grey level.
    fn screen(all: &Screens, surface: u16, x: u32, w: u32, h: u32, grey: u8) {
        let s = all.get_or_add(Place { surface, x, y: 0, width: w, height: h, mapped: true });
        let (cw, ch) = (w.div_ceil(2) as usize, h.div_ceil(2) as usize);
        s.publish(Picture {
            width: w,
            height: h,
            y: vec![grey; (w * h) as usize],
            u: vec![128; cw * ch],
            v: vec![128; cw * ch],
            y_stride: w as usize,
            uv_stride: cw,
        });
    }

    #[test]
    fn the_size_fits_and_is_never_made_bigger() {
        assert_eq!(fit(1920, 1080, 1280, 800), (1280, 720));
        assert_eq!(fit(3840, 1080, 1280, 800), (1280, 360));
        assert_eq!(fit(800, 600, 1280, 800), (800, 600));
        assert_eq!(fit(0, 10, 1280, 800), (0, 0));
    }

    #[test]
    fn two_screens_side_by_side_come_out_side_by_side() {
        let all = Screens::default();
        screen(&all, 1, 0, 40, 20, 50);
        screen(&all, 2, 40, 40, 20, 200);
        let (px, seen) = rgb(&all, 0, 0, 80, 20, 8, 2);
        assert_eq!((px.len(), seen), (8 * 2 * 3, 2));
        assert_eq!(&px[..3], &[50, 50, 50], "left: the first screen");
        assert_eq!(&px[7 * 3..8 * 3], &[200, 200, 200], "right: the second");
        // One screen alone, at full size.
        let (one, seen) = rgb(&all, 40, 0, 40, 20, 40, 20);
        assert_eq!(seen, 1);
        assert!(one.iter().all(|&v| v == 200));
    }

    #[test]
    fn where_no_screen_is_it_is_black_and_a_png_comes_out() {
        let all = Screens::default();
        screen(&all, 1, 0, 20, 20, 255);
        let (px, _) = rgb(&all, 0, 0, 40, 20, 4, 2);
        assert_eq!(&px[..3], &[255, 255, 255]);
        assert_eq!(&px[3 * 3..4 * 3], &[0, 0, 0]);
        let s = shot(&all, 0, 0, 40, 20, 1280, 800).unwrap();
        assert_eq!((s.width, s.height, s.pictures), (40, 20, 1));
        assert_eq!(&s.png[1..4], b"PNG");
    }
}
