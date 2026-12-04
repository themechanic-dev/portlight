//! A small picture of all the screens (M13, his choice 26/11/2026: «A · Καρτέλες + μικρογραφίες»): the cards of
//! the app's list show it. The screens at their places on the desktop, scaled down as one picture (never up),
//! the desktop's shape kept, as a PNG. Taken apart from any picture connection: one viewer at a time, and a
//! thumbnail through a picture connection would take the screen from whoever watches it.

use anyhow::{Result, bail};
use base64::Engine as _;
use pl_proto::WorkReply;

use crate::frame::Frame;
use crate::server::Place;

/// The screens (each its place on the desktop and its picture, BGRX) as one RGB picture at most `max_w` ×
/// `max_h`: (width, height, pixels). Each pixel of it is the mean of the desktop pixels it covers.
pub fn compose(screens: &[(Place, Frame)], max_w: u32, max_h: u32) -> Result<(u32, u32, Vec<u8>)> {
    if screens.is_empty() {
        bail!("no screen to show");
    }
    let desk_w = screens.iter().map(|(p, _)| p.x.max(0) as u32 + p.width).max().unwrap_or(0);
    let desk_h = screens.iter().map(|(p, _)| p.y.max(0) as u32 + p.height).max().unwrap_or(0);
    if desk_w == 0 || desk_h == 0 {
        bail!("the screens have no size");
    }
    let (max_w, max_h) = (max_w.clamp(16, 1920), max_h.clamp(16, 1080));
    let scale = (f64::from(max_w) / f64::from(desk_w)).min(f64::from(max_h) / f64::from(desk_h)).min(1.0);
    let out_w = ((f64::from(desk_w) * scale).round() as u32).max(1);
    let out_h = ((f64::from(desk_h) * scale).round() as u32).max(1);
    // Sums of each output pixel's desktop pixels, then the mean: a box filter, as fine for text as it gets this small.
    let mut sum = vec![0u32; out_w as usize * out_h as usize * 3];
    let mut count = vec![0u32; out_w as usize * out_h as usize];
    for (place, frame) in screens {
        let (w, h) = (place.width.min(frame.width), place.height.min(frame.height));
        for y in 0..h {
            let dy = (place.y.max(0) as u32 + y) as u64 * u64::from(out_h) / u64::from(desk_h);
            let row = &frame.data[y as usize * frame.stride..];
            for x in 0..w {
                let dx = (place.x.max(0) as u32 + x) as u64 * u64::from(out_w) / u64::from(desk_w);
                let i = dy as usize * out_w as usize + dx as usize;
                let px = &row[x as usize * 4..x as usize * 4 + 3]; // B, G, R
                sum[i * 3] += u32::from(px[2]);
                sum[i * 3 + 1] += u32::from(px[1]);
                sum[i * 3 + 2] += u32::from(px[0]);
                count[i] += 1;
            }
        }
    }
    let mut rgb = vec![0u8; sum.len()];
    for (i, &n) in count.iter().enumerate() {
        for c in 0..3 {
            // A pixel no screen covers (between screens of different sizes) stays black.
            rgb[i * 3 + c] = sum[i * 3 + c].checked_div(n).unwrap_or(0) as u8;
        }
    }
    Ok((out_w, out_h, rgb))
}

/// The work port's answer: {"width", "height", "png"} (base64).
pub fn reply(screens: &[(Place, Frame)], max_w: u32, max_h: u32) -> Result<WorkReply> {
    let (w, h, rgb) = compose(screens, max_w, max_h)?;
    let png = pl_proto::png::rgb(w, h, &rgb)?;
    let data = serde_json::json!({
        "width": w,
        "height": h,
        "png": base64::engine::general_purpose::STANDARD.encode(png),
    });
    Ok(WorkReply { ok: true, data: Some(data), ..WorkReply::default() })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screen(x: i32, y: i32, w: u32, h: u32, bgr: [u8; 3]) -> (Place, Frame) {
        let mut data = vec![0u8; w as usize * h as usize * 4];
        for px in data.chunks_mut(4) {
            px[..3].copy_from_slice(&bgr);
        }
        (Place { x, y, width: w, height: h, primary: x == 0 }, Frame { width: w, height: h, stride: w as usize * 4, data })
    }

    #[test]
    fn one_screen_scaled_down_with_its_shape() {
        let (w, h, rgb) = compose(&[screen(0, 0, 1920, 1080, [0, 0, 255])], 320, 320).unwrap();
        assert_eq!((w, h), (320, 180));
        assert_eq!(&rgb[..3], &[255, 0, 0], "red stays red (BGRX in, RGB out)");
        assert!(rgb.chunks(3).all(|p| p == [255, 0, 0]));
    }

    #[test]
    fn two_screens_side_by_side_at_their_places() {
        let s = [screen(0, 0, 1920, 1080, [255, 0, 0]), screen(1920, 0, 1920, 1080, [0, 255, 0])];
        let (w, h, rgb) = compose(&s, 400, 400).unwrap();
        assert_eq!((w, h), (400, 113));
        let at = |x: u32, y: u32| &rgb[(y as usize * w as usize + x as usize) * 3..][..3];
        assert_eq!(at(10, 50), &[0, 0, 255], "the first screen (blue) on the left");
        assert_eq!(at(390, 50), &[0, 255, 0], "the second (green) on the right");
        // The whole picture is a valid PNG.
        let r = reply(&s, 400, 400).unwrap();
        let png = base64::engine::general_purpose::STANDARD.decode(r.data.unwrap()["png"].as_str().unwrap()).unwrap();
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
    }

    #[test]
    fn a_small_screen_is_never_made_bigger() {
        let (w, h, _) = compose(&[screen(0, 0, 200, 100, [9, 9, 9])], 320, 180).unwrap();
        assert_eq!((w, h), (200, 100));
        assert!(compose(&[], 320, 180).is_err());
    }
}
