//! YUV → RGB on the processor, for what is not shown on screen: test pictures, and later the screenshots
//! Claude asks for. On screen the graphics card does the same sum (the Linux texture's shader).
//!
//! The colour sum is the agent's: BT.709, full range (its encoder, `pl-agent::encoder`).

use crate::screens::Picture;

/// One pixel: (Y, U, V) → (R, G, B), BT.709 full range.
pub fn bt709_full(y: u8, u: u8, v: u8) -> [u8; 3] {
    let (y, u, v) = (f32::from(y), f32::from(u) - 128.0, f32::from(v) - 128.0);
    let r = y + 1.5748 * v;
    let g = y - 0.1873 * u - 0.4681 * v;
    let b = y + 1.8556 * u;
    [r, g, b].map(|c| c.round().clamp(0.0, 255.0) as u8)
}

/// The whole picture as RGB, 3 bytes a pixel, rows packed.
pub fn to_rgb(p: &Picture) -> Vec<u8> {
    let (w, h) = (p.width as usize, p.height as usize);
    let mut out = Vec::with_capacity(w * h * 3);
    for row in 0..h {
        for col in 0..w {
            let y = p.y[row * p.y_stride + col];
            let c = (row / 2) * p.uv_stride + col / 2;
            out.extend_from_slice(&bt709_full(y, p.u[c], p.v[c]));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn greys_and_primaries() {
        assert_eq!(bt709_full(0, 128, 128), [0, 0, 0]);
        assert_eq!(bt709_full(255, 128, 128), [255, 255, 255]);
        // Pure red in BT.709 full range: Y 54.2, U 99.0, V 255.5 (rounded 54, 99, 255).
        let [r, g, b] = bt709_full(54, 99, 255);
        assert!(r >= 253 && g <= 2 && b <= 3, "{r} {g} {b}");
    }
}
