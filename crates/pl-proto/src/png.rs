//! PNG pictures, written here with `fdeflate` (pure Rust): Claude's screenshots (M6), the test tool's, and the
//! computers' thumbnails (M13, made by the agent).
//!
//! The `png` crate compresses through `flate2`, and in this program `flate2` is built over the system's zlib
//! (a dependency of the RDP library asks for it): the app's library then needed libz's symbols, which the
//! check for Ubuntu 22.04 stopped (19/11/2026). A PNG is small enough to write: signature, IHDR, one IDAT
//! (rows filtered, then deflated), IEND.

/// An RGB picture (3 bytes a pixel, rows packed) as a PNG file's bytes.
pub fn rgb(width: u32, height: u32, pixels: &[u8]) -> std::io::Result<Vec<u8>> {
    let stride = width as usize * 3;
    if pixels.len() != stride * height as usize || width == 0 || height == 0 {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "the pixels do not match the size"));
    }
    let mut out = Vec::with_capacity(pixels.len() / 8 + 1024);
    out.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]); // 8 bits, RGB, deflate, filtered rows, not interlaced
    chunk(&mut out, b"IHDR", &ihdr);
    let mut z = fdeflate::Compressor::new(Vec::with_capacity(pixels.len() / 8))?;
    let zero = vec![0u8; stride];
    let mut candidates = [vec![0u8; stride + 1], vec![0u8; stride + 1], vec![0u8; stride + 1]];
    for y in 0..height as usize {
        let row = &pixels[y * stride..(y + 1) * stride];
        let above = if y == 0 { &zero[..] } else { &pixels[(y - 1) * stride..y * stride] };
        // None, Sub, Up: the one whose bytes are smallest (as signed numbers) compresses best, usually.
        candidates[0][0] = 0;
        candidates[0][1..].copy_from_slice(row);
        candidates[1][0] = 1;
        candidates[2][0] = 2;
        for i in 0..stride {
            let left = if i >= 3 { row[i - 3] } else { 0 };
            candidates[1][i + 1] = row[i].wrapping_sub(left);
            candidates[2][i + 1] = row[i].wrapping_sub(above[i]);
        }
        let cost = |c: &Vec<u8>| c[1..].iter().map(|&b| u32::from((b as i8).unsigned_abs())).sum::<u32>();
        let best = (0..3).min_by_key(|&k| cost(&candidates[k])).unwrap_or(0);
        z.write_data(&candidates[best])?;
    }
    chunk(&mut out, b"IDAT", &z.finish()?);
    chunk(&mut out, b"IEND", &[]);
    Ok(out)
}

fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let mut crc = crc32fast::Hasher::new();
    crc.update(kind);
    crc.update(data);
    out.extend_from_slice(&crc.finalize().to_be_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Read our own PNG back: chunks, CRCs, inflate, unfilter.
    fn decode(png: &[u8]) -> (u32, u32, Vec<u8>) {
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        let mut at = 8;
        let (mut w, mut h, mut idat) = (0, 0, Vec::new());
        while at < png.len() {
            let len = u32::from_be_bytes(png[at..at + 4].try_into().unwrap()) as usize;
            let kind = &png[at + 4..at + 8];
            let data = &png[at + 8..at + 8 + len];
            let crc = u32::from_be_bytes(png[at + 8 + len..at + 12 + len].try_into().unwrap());
            let mut hasher = crc32fast::Hasher::new();
            hasher.update(kind);
            hasher.update(data);
            assert_eq!(hasher.finalize(), crc, "CRC of {kind:?}");
            match kind {
                b"IHDR" => {
                    w = u32::from_be_bytes(data[0..4].try_into().unwrap());
                    h = u32::from_be_bytes(data[4..8].try_into().unwrap());
                    assert_eq!(&data[8..], &[8, 2, 0, 0, 0]);
                }
                b"IDAT" => idat.extend_from_slice(data),
                _ => {}
            }
            at += 12 + len;
        }
        let raw = miniz_oxide::inflate::decompress_to_vec_zlib(&idat).expect("a zlib stream");
        let stride = w as usize * 3;
        let mut out = vec![0u8; stride * h as usize];
        for y in 0..h as usize {
            let line = &raw[y * (stride + 1)..(y + 1) * (stride + 1)];
            for i in 0..stride {
                let left = if i >= 3 { out[y * stride + i - 3] } else { 0 };
                let up = if y > 0 { out[(y - 1) * stride + i] } else { 0 };
                out[y * stride + i] = match line[0] {
                    0 => line[i + 1],
                    1 => line[i + 1].wrapping_add(left),
                    2 => line[i + 1].wrapping_add(up),
                    f => panic!("filter {f}"),
                };
            }
        }
        (w, h, out)
    }

    #[test]
    fn a_picture_comes_back_the_same() {
        let (w, h) = (37u32, 23u32);
        let mut px = Vec::new();
        for y in 0..h {
            for x in 0..w {
                px.extend_from_slice(&[(x * 7) as u8, (y * 11) as u8, if (x / 5 + y / 3) % 2 == 0 { 255 } else { 0 }]);
            }
        }
        let png = rgb(w, h, &px).unwrap();
        assert_eq!(decode(&png), (w, h, px));
    }

    #[test]
    fn a_flat_screen_is_small() {
        let px = vec![40u8; 1280 * 720 * 3];
        let png = rgb(1280, 720, &px).unwrap();
        assert!(png.len() < 40_000, "{} bytes", png.len());
        assert!(rgb(2, 2, &[0; 5]).is_err());
    }
}
