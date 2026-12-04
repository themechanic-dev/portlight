//! The VNC protocol (RFB 3.3–3.8), client side, as much as a Proxmox console needs: VNC authentication (the
//! password Proxmox gives for that one console), a 32-bit screen in Raw and CopyRect pieces, size changes, the
//! guest's pointer, keys and the mouse. A port of the Proxmox Controller's `core/rfb.py` (measured on PVE 9.1).
//!
//! The same for a computer's own VNC server, reached by plain TCP (his choice of 25/11/2026, «A · Βασικό VNC»;
//! `M11-VNC-ΜΕΤΡΗΣΗ.md`): no sign-in or the VNC password, and its clipboard's text (Latin-1, as RFB has it).
//!
//! The pixels are asked for as B G R X bytes: the agent's own picture format, so they go to the encoder as
//! they come. Keys go as physical key codes (QEMU's extended key event) when the console takes them: the
//! layout chosen on the viewer's side does not matter, the guest applies its own. Containers (vncterm) get key
//! symbols.

use anyhow::{Result, bail};
use des::cipher::{BlockCipherEncrypt as _, KeyInit as _};
use tokio::io::{AsyncRead, AsyncReadExt as _};

use super::ws::{Out, Reader};

/// Where the server's bytes come from, a piece at a time.
#[allow(async_fn_in_trait)] // used on one thread (the console's)
pub trait Source {
    /// The next piece, or None once the server closed.
    async fn message(&mut self) -> Result<Option<Vec<u8>>>;
}

/// A Proxmox console: WebSocket messages.
impl<R: AsyncRead + Unpin> Source for Reader<R> {
    async fn message(&mut self) -> Result<Option<Vec<u8>>> {
        Reader::message(self).await
    }
}

/// A VNC server reached by plain TCP: its bytes as they come.
pub struct Plain<R>(pub R);

impl<R: AsyncRead + Unpin> Source for Plain<R> {
    async fn message(&mut self) -> Result<Option<Vec<u8>>> {
        let mut buf = vec![0u8; 64 * 1024];
        let n = self.0.read(&mut buf).await?;
        if n == 0 {
            return Ok(None);
        }
        buf.truncate(n);
        Ok(Some(buf))
    }
}

/// The most of a clipboard taken from the server (1 MB of text).
const MAX_CLIPBOARD: usize = 1 << 20;

pub const ENC_RAW: i32 = 0;
pub const ENC_COPYRECT: i32 = 1;
pub const ENC_DESKTOP_SIZE: i32 = -223;
pub const ENC_CURSOR: i32 = -239;
pub const ENC_QEMU_EXT_KEY: i32 = -258;

/// The largest screen taken (each side): 8K.
const MAX_SIDE: u16 = 8192;

/// A piece of a screen update.
#[derive(Debug, Clone, PartialEq)]
pub enum Op {
    /// Pixels (B G R X, `w` × 4 bytes a row) for the rectangle.
    Raw { x: u16, y: u16, w: u16, h: u16, data: Vec<u8> },
    /// The rectangle at (`sx`, `sy`) copied to (`x`, `y`).
    Copy { sx: u16, sy: u16, x: u16, y: u16, w: u16, h: u16 },
    /// The screen is now this big (and black until drawn).
    Size { w: u16, h: u16 },
    /// The guest's pointer: B G R A pixels with alpha 0 or 255 (`w` = `h` = 0: no pointer shown).
    Cursor { hot_x: u16, hot_y: u16, w: u16, h: u16, bgra: Vec<u8> },
    /// Something was copied there: its text.
    Clipboard(String),
}

/// The text of RFB's clipboard messages: Latin-1, lines ending in LF (RFC 6143, 7.5.6).
pub fn latin1(text: &[u8]) -> String {
    text.iter().map(|&b| char::from(b)).collect()
}

/// The app's text as RFB takes it: Latin-1 (what it cannot hold becomes «?»), lines ending in LF.
pub fn client_cut_text(text: &str) -> Vec<u8> {
    let bytes: Vec<u8> = text.replace("\r\n", "\n").chars().map(|c| u8::try_from(u32::from(c)).unwrap_or(b'?')).collect();
    let mut m = vec![6, 0, 0, 0];
    m.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
    m.extend_from_slice(&bytes);
    m
}

/// The sign-ins a VNC server offers, in words: what Portlight cannot do yet is named.
fn security_names(types: &[u8]) -> String {
    let names: Vec<String> = types
        .iter()
        .map(|t| match t {
            1 => "none".into(),
            2 => "VNC password".into(),
            5 | 6 => "RealVNC's own".into(),
            16 => "Tight".into(),
            18 => "TLS".into(),
            19 => "VeNCrypt (TLS)".into(),
            30..=36 => "Apple's own".into(),
            129 => "RSA-AES".into(),
            other => format!("type {other}"),
        })
        .collect();
    let mut seen = Vec::new();
    for n in names {
        if !seen.contains(&n) {
            seen.push(n);
        }
    }
    seen.join(", ")
}

/// The answer to a VNC authentication challenge. VNC's quirk: the key is the password's first 8 bytes, each
/// with its bits in reverse order.
pub fn vnc_response(password: &str, challenge: &[u8; 16]) -> [u8; 16] {
    let mut key = [0u8; 8];
    for (k, b) in key.iter_mut().zip(password.bytes()) {
        *k = b.reverse_bits();
    }
    let cipher = des::Des::new(&key.into());
    let mut out = *challenge;
    for block in out.as_chunks_mut::<8>().0 {
        cipher.encrypt_block(block.into());
    }
    out
}

/// The pointer's pixels with alpha from its bitmask (one bit a pixel, a row padded to whole bytes); where the
/// mask is off, the colour is zero too.
pub fn cursor_bgra(pixels: &[u8], mask: &[u8], w: usize, h: usize) -> Vec<u8> {
    let mut out = pixels.to_vec();
    let row = w.div_ceil(8);
    for y in 0..h {
        for x in 0..w {
            let on = mask.get(y * row + x / 8).is_some_and(|m| m & (0x80 >> (x % 8)) != 0);
            let p = &mut out[(y * w + x) * 4..(y * w + x) * 4 + 4];
            if on {
                p[3] = 0xFF;
            } else {
                p.copy_from_slice(&[0, 0, 0, 0]);
            }
        }
    }
    out
}

// --- what the client sends -------------------------------------------------------------------------------

/// B G R X little-endian: 32 bits, depth 24, true colour, red at bit 16, green at 8, blue at 0.
pub fn set_pixel_format() -> Vec<u8> {
    let mut m = vec![0u8, 0, 0, 0];
    m.extend_from_slice(&[32, 24, 0, 1]); // bits per pixel, depth, big-endian: no, true colour: yes
    m.extend_from_slice(&255u16.to_be_bytes());
    m.extend_from_slice(&255u16.to_be_bytes());
    m.extend_from_slice(&255u16.to_be_bytes());
    m.extend_from_slice(&[16, 8, 0, 0, 0, 0]);
    m
}

pub fn set_encodings(encodings: &[i32]) -> Vec<u8> {
    let mut m = vec![2u8, 0];
    m.extend_from_slice(&(encodings.len() as u16).to_be_bytes());
    for e in encodings {
        m.extend_from_slice(&e.to_be_bytes());
    }
    m
}

pub fn update_request(incremental: bool, w: u16, h: u16) -> Vec<u8> {
    let mut m = vec![3u8, u8::from(incremental), 0, 0, 0, 0];
    m.extend_from_slice(&w.to_be_bytes());
    m.extend_from_slice(&h.to_be_bytes());
    m
}

/// A key by its symbol (X11 keysym).
pub fn key_event(down: bool, keysym: u32) -> Vec<u8> {
    let mut m = vec![4u8, u8::from(down), 0, 0];
    m.extend_from_slice(&keysym.to_be_bytes());
    m
}

/// A key by its physical code (QEMU's number: the PC scan code, 0x80 on the extended keys) and its symbol.
pub fn ext_key_event(down: bool, keysym: u32, qnum: u32) -> Vec<u8> {
    let mut m = vec![255u8, 0];
    m.extend_from_slice(&u16::from(down).to_be_bytes());
    m.extend_from_slice(&keysym.to_be_bytes());
    m.extend_from_slice(&qnum.to_be_bytes());
    m
}

/// The pointer at (`x`, `y`) with these buttons down (bit 0 left, 1 middle, 2 right, 3/4 the wheel up/down).
pub fn pointer_event(buttons: u8, x: u16, y: u16) -> Vec<u8> {
    let mut m = vec![5u8, buttons];
    m.extend_from_slice(&x.to_be_bytes());
    m.extend_from_slice(&y.to_be_bytes());
    m
}

// --- the client ------------------------------------------------------------------------------------------

/// A console after its opening: its size and name, and the updates as they come.
pub struct Client<S> {
    src: S,
    out: Out,
    /// Bytes of messages taken and not used yet.
    buf: Vec<u8>,
    at: usize,
    pub width: u16,
    pub height: u16,
    pub name: String,
    /// The console said it takes physical key codes.
    pub ext_keys: bool,
}

impl<S: Source> Client<S> {
    async fn read(&mut self, n: usize) -> Result<Vec<u8>> {
        while self.buf.len() - self.at < n {
            let Some(message) = self.src.message().await? else { bail!("the console was closed") };
            if self.at > 0 {
                self.buf.drain(..self.at);
                self.at = 0;
            }
            self.buf.extend_from_slice(&message);
        }
        let out = self.buf[self.at..self.at + n].to_vec();
        self.at += n;
        Ok(out)
    }

    async fn u8(&mut self) -> Result<u8> {
        Ok(self.read(1).await?[0])
    }

    async fn u16(&mut self) -> Result<u16> {
        Ok(u16::from_be_bytes(self.read(2).await?.try_into().expect("2 bytes")))
    }

    async fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_be_bytes(self.read(4).await?.try_into().expect("4 bytes")))
    }

    async fn reason(&mut self) -> Result<String> {
        let n = self.u32().await? as usize;
        Ok(String::from_utf8_lossy(&self.read(n.min(4096)).await?).into_owned())
    }

    fn send(&self, m: &[u8]) -> Result<()> {
        if !self.out.send(m) {
            bail!("the console's connection ended");
        }
        Ok(())
    }

    /// The opening: the version, the sign-in with `password`, the screen's size and name; then the pixel
    /// format and the pieces asked for, and a first whole update.
    pub async fn open(src: S, out: Out, password: &str) -> Result<Self> {
        let mut c = Self { src, out, buf: Vec::new(), at: 0, width: 0, height: 0, name: String::new(), ext_keys: false };
        let version = c.read(12).await?;
        if !version.starts_with(b"RFB ") {
            bail!("this is not a VNC server");
        }
        let num = |a: &[u8]| std::str::from_utf8(a).ok().and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
        let (major, minor) = (num(&version[4..7]), num(&version[8..11]));
        let minor = if (major, minor) >= (3, 8) { 8 } else if (major, minor) >= (3, 7) { 7 } else { 3 };
        c.send(format!("RFB 003.{minor:03}\n").as_bytes())?;
        let chosen = if minor >= 7 {
            let count = c.u8().await? as usize;
            if count == 0 {
                bail!("{}", c.reason().await?);
            }
            let offered = c.read(count).await?;
            let chosen = if offered.contains(&2) && !password.is_empty() {
                2
            } else if offered.contains(&1) {
                1
            } else if offered.contains(&2) {
                bail!("it wants its VNC password");
            } else {
                bail!("it offers only sign-ins Portlight does not know yet ({}): give it a VNC password, and allow it there",
                      security_names(&offered));
            };
            c.send(&[chosen])?;
            chosen
        } else {
            let chosen = c.u32().await?;
            if chosen == 0 {
                bail!("{}", c.reason().await?);
            }
            chosen as u8
        };
        if chosen == 2 {
            let challenge: [u8; 16] = c.read(16).await?.try_into().expect("16 bytes");
            c.send(&vnc_response(password, &challenge))?;
        }
        if (chosen == 2 || minor >= 8) && c.u32().await? != 0 {
            if minor >= 8 {
                bail!("{}", c.reason().await?);
            }
            bail!("the VNC password is not right");
        }
        c.send(&[1])?; // ClientInit: share the screen with other viewers (the Proxmox page, for one)
        c.width = c.u16().await?;
        c.height = c.u16().await?;
        c.read(16).await?; // the server's pixel format: replaced below
        c.name = c.reason().await?;
        if c.width == 0 || c.height == 0 || c.width > MAX_SIDE || c.height > MAX_SIDE {
            bail!("the console's screen is {}x{}", c.width, c.height);
        }
        c.send(&set_pixel_format())?;
        c.send(&set_encodings(&[ENC_COPYRECT, ENC_RAW, ENC_DESKTOP_SIZE, ENC_CURSOR, ENC_QEMU_EXT_KEY]))?;
        c.send(&update_request(false, c.width, c.height))?;
        Ok(c)
    }

    /// The pieces of the next screen update (the next one is asked for at once, so the server works meanwhile).
    pub async fn next(&mut self) -> Result<Vec<Op>> {
        loop {
            match self.u8().await? {
                0 => {
                    self.read(1).await?;
                    let count = self.u16().await?;
                    let mut ops = Vec::with_capacity(usize::from(count));
                    for _ in 0..count {
                        let (x, y, w, h) = (self.u16().await?, self.u16().await?, self.u16().await?, self.u16().await?);
                        let enc = self.u32().await? as i32;
                        match enc {
                            ENC_RAW => {
                                if u32::from(x) + u32::from(w) > u32::from(self.width)
                                    || u32::from(y) + u32::from(h) > u32::from(self.height)
                                {
                                    bail!("the console drew outside its screen");
                                }
                                let data = self.read(usize::from(w) * usize::from(h) * 4).await?;
                                ops.push(Op::Raw { x, y, w, h, data });
                            }
                            ENC_COPYRECT => {
                                let (sx, sy) = (self.u16().await?, self.u16().await?);
                                ops.push(Op::Copy { sx, sy, x, y, w, h });
                            }
                            ENC_DESKTOP_SIZE => {
                                if w == 0 || h == 0 || w > MAX_SIDE || h > MAX_SIDE {
                                    bail!("the console's screen became {w}x{h}");
                                }
                                self.width = w;
                                self.height = h;
                                ops.push(Op::Size { w, h });
                            }
                            ENC_CURSOR => {
                                let (cw, ch) = (usize::from(w), usize::from(h));
                                let pixels = self.read(cw * ch * 4).await?;
                                let mask = self.read(cw.div_ceil(8) * ch).await?;
                                ops.push(Op::Cursor { hot_x: x, hot_y: y, w, h, bgra: cursor_bgra(&pixels, &mask, cw, ch) });
                            }
                            ENC_QEMU_EXT_KEY => self.ext_keys = true,
                            other => bail!("the console sent a picture format this agent does not know ({other})"),
                        }
                    }
                    self.send(&update_request(true, self.width, self.height))?;
                    return Ok(ops);
                }
                1 => {
                    // Colour map entries: unused with true colour.
                    self.read(1).await?;
                    let _first = self.u16().await?;
                    let count = self.u16().await?;
                    self.read(usize::from(count) * 6).await?;
                }
                2 => {} // the bell
                3 => {
                    // Something was copied there (Latin-1 text); a clipboard too big is left out, whole.
                    self.read(3).await?;
                    let n = self.u32().await? as usize;
                    let mut left = n;
                    let mut text = Vec::new();
                    while left > 0 {
                        let piece = self.read(left.min(64 * 1024)).await?;
                        left -= piece.len();
                        if n <= MAX_CLIPBOARD {
                            text.extend_from_slice(&piece);
                        }
                    }
                    if n <= MAX_CLIPBOARD {
                        return Ok(vec![Op::Clipboard(latin1(&text))]);
                    }
                }
                other => bail!("the console sent a message this agent does not know ({other})"),
            }
        }
    }
}

// --- keys ------------------------------------------------------------------------------------------------

/// QEMU's number for an RDP key (the PC scan code; the extended keys with 0x80).
pub fn qnum(code: u8, extended: bool) -> u32 {
    u32::from(code & 0x7F) | if extended { 0x80 } else { 0 }
}

/// The X11 key symbol of an RDP key on a US keyboard (unshifted), for consoles that take symbols only, and for
/// QEMU's own use of it (the lock keys). 0 when unknown.
pub fn keysym(code: u8, extended: bool) -> u32 {
    if extended {
        return match code {
            0x1C => 0xFF8D, // keypad Enter
            0x1D => 0xFFE4, // right Ctrl
            0x35 => 0xFFAF, // keypad /
            0x37 => 0xFF61, // Print Screen
            0x38 => 0xFFEA, // right Alt
            0x47 => 0xFF50, // Home
            0x48 => 0xFF52, // Up
            0x49 => 0xFF55, // Page Up
            0x4B => 0xFF51, // Left
            0x4D => 0xFF53, // Right
            0x4F => 0xFF57, // End
            0x50 => 0xFF54, // Down
            0x51 => 0xFF56, // Page Down
            0x52 => 0xFF63, // Insert
            0x53 => 0xFFFF, // Delete
            0x5B => 0xFFEB, // left Windows
            0x5C => 0xFFEC, // right Windows
            0x5D => 0xFF67, // Menu
            _ => 0,
        };
    }
    const ROW1: &[u8] = b"1234567890-=";
    const ROW2: &[u8] = b"qwertyuiop[]";
    const ROW3: &[u8] = b"asdfghjkl;'`";
    const ROW4: &[u8] = b"\\zxcvbnm,./";
    match code {
        0x01 => 0xFF1B, // Escape
        0x02..=0x0D => u32::from(ROW1[usize::from(code - 0x02)]),
        0x0E => 0xFF08, // Backspace
        0x0F => 0xFF09, // Tab
        0x10..=0x1B => u32::from(ROW2[usize::from(code - 0x10)]),
        0x1C => 0xFF0D, // Enter
        0x1D => 0xFFE3, // left Ctrl
        0x1E..=0x29 => u32::from(ROW3[usize::from(code - 0x1E)]),
        0x2A => 0xFFE1, // left Shift
        0x2B..=0x35 => u32::from(ROW4[usize::from(code - 0x2B)]),
        0x36 => 0xFFE2, // right Shift
        0x37 => 0xFFAA, // keypad *
        0x38 => 0xFFE9, // left Alt
        0x39 => 0x20,   // space
        0x3A => 0xFFE5, // Caps Lock
        0x3B..=0x44 => 0xFFBE + u32::from(code - 0x3B), // F1–F10
        0x45 => 0xFF7F, // Num Lock
        0x46 => 0xFF14, // Scroll Lock
        0x47 => 0xFFB7, // keypad 7
        0x48 => 0xFFB8,
        0x49 => 0xFFB9,
        0x4A => 0xFFAD, // keypad -
        0x4B => 0xFFB4,
        0x4C => 0xFFB5,
        0x4D => 0xFFB6,
        0x4E => 0xFFAB, // keypad +
        0x4F => 0xFFB1,
        0x50 => 0xFFB2,
        0x51 => 0xFFB3,
        0x52 => 0xFFB0, // keypad 0
        0x53 => 0xFFAE, // keypad .
        0x56 => u32::from(b'<'),
        0x57 => 0xFFC8, // F11
        0x58 => 0xFFC9, // F12
        _ => 0,
    }
}

/// The key symbol of an RDP key on a US keyboard with Shift down: the character it types then. QEMU takes the
/// symbol as the truth: with Shift down and a lowercase letter's symbol it turns the guest's Caps Lock on to
/// type that lowercase letter, and leaves it on (measured 23/11/2026 on PVE 9.2: «OK» arrived as «ok», and the
/// next «kt» through the agent as «KT»). So a console gets the symbol of what the key types, as noVNC sends it.
pub fn keysym_shifted(code: u8, extended: bool) -> u32 {
    if extended {
        return keysym(code, extended);
    }
    const ROW1: &[u8] = b"!@#$%^&*()_+";
    const ROW2: &[u8] = b"QWERTYUIOP{}";
    const ROW3: &[u8] = b"ASDFGHJKL:\"~";
    const ROW4: &[u8] = b"|ZXCVBNM<>?";
    match code {
        0x02..=0x0D => u32::from(ROW1[usize::from(code - 0x02)]),
        0x10..=0x1B => u32::from(ROW2[usize::from(code - 0x10)]),
        0x1E..=0x29 => u32::from(ROW3[usize::from(code - 0x1E)]),
        0x2B..=0x35 => u32::from(ROW4[usize::from(code - 0x2B)]),
        0x56 => u32::from(b'>'),
        _ => keysym(code, extended),
    }
}

/// A character a US keyboard types with Shift.
pub fn needs_shift(c: char) -> bool {
    c.is_ascii_uppercase() || "~!@#$%^&*()_+{}|:\"<>?".contains(c)
}

/// The key symbol of a typed character (the phone's keyboard sends characters, not keys).
pub fn keysym_of_char(c: char) -> u32 {
    let cp = u32::from(c);
    match c {
        '\n' | '\r' => 0xFF0D,
        '\t' => 0xFF09,
        '\u{8}' => 0xFF08,
        _ if (0x20..=0x7E).contains(&cp) || (0xA0..=0xFF).contains(&cp) => cp,
        _ => 0x0100_0000 | cp,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncWriteExt as _;

    fn hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }

    #[test]
    fn the_vnc_answer_is_the_one_the_controller_gives() {
        // The Proxmox Controller's answers (`core/des.py`, the one that signs in to Proxmox's consoles).
        let a = vnc_response("password", b"0123456789abcdef");
        assert_eq!(hex(&a), "5645abeb5f1e6475e8feb11beb66ea19");
        let challenge: [u8; 16] = std::array::from_fn(|i| i as u8);
        assert_eq!(hex(&vnc_response("Zx9!", &challenge)), "241f1acc6a1ca764405020ce6dfb1b99");
        assert_eq!(a, vnc_response("password-and-more", b"0123456789abcdef"), "only the first 8 bytes count");
    }

    #[test]
    fn the_pointer_takes_its_alpha_from_the_mask() {
        let pixels = [1u8, 2, 3, 0, 4, 5, 6, 0];
        let out = cursor_bgra(&pixels, &[0b1000_0000], 2, 1);
        assert_eq!(out, [1, 2, 3, 255, 0, 0, 0, 0]);
    }

    #[test]
    fn keys_map_to_their_symbols_and_codes() {
        assert_eq!(keysym(0x1E, false), u32::from(b'a'));
        assert_eq!(keysym(0x02, false), u32::from(b'1'));
        assert_eq!(keysym(0x3B, false), 0xFFBE);
        assert_eq!(keysym(0x58, false), 0xFFC9);
        assert_eq!(keysym(0x48, true), 0xFF52);
        assert_eq!((qnum(0x48, true), qnum(0x1E, false)), (0xC8, 0x1E));
        assert_eq!(keysym_of_char('A'), 0x41);
        assert_eq!(keysym_of_char('α'), 0x0100_03B1);
        assert_eq!(ext_key_event(true, 0x61, 0x1E), [255, 0, 0, 1, 0, 0, 0, 0x61, 0, 0, 0, 0x1E]);
        assert_eq!(pointer_event(1, 300, 2), [5, 1, 1, 44, 0, 2]);
    }

    #[test]
    fn shifted_keys_give_what_they_type() {
        // Every key of the four rows, unshifted and shifted, types the whole printable US set.
        let mut typed: Vec<u8> = Vec::new();
        for code in (0x02..=0x0D).chain(0x10..=0x1B).chain(0x1E..=0x29).chain(0x2B..=0x35) {
            typed.push(keysym(code, false) as u8);
            typed.push(keysym_shifted(code, false) as u8);
        }
        typed.push(b' ');
        typed.sort_unstable();
        assert_eq!(typed, (0x20..0x7F).collect::<Vec<u8>>());
        assert_eq!(keysym_shifted(0x10, false), u32::from(b'Q'));
        assert_eq!(keysym_shifted(0x28, false), u32::from(b'"'));
        assert_eq!(keysym_shifted(0x48, true), 0xFF52); // the arrows stay themselves
        assert_eq!(keysym_shifted(0x1C, false), 0xFF0D);
        let shifted: String = (0x20u8..0x7F).map(char::from).filter(|&c| needs_shift(c)).collect();
        assert_eq!(shifted, "!\"#$%&()*+:<>?@ABCDEFGHIJKLMNOPQRSTUVWXYZ^_{|}~");
    }

    /// A console, as QEMU answers: version 3.8, VNC authentication, a 4x2 screen, one Raw piece, a copy, a
    /// size change, the extended keys and a pointer.
    #[tokio::test]
    async fn a_console_opens_and_gives_its_updates() {
        let (client_io, mut server_io) = tokio::io::duplex(1 << 16);
        let server = tokio::spawn(async move {
            use tokio::io::AsyncReadExt as _;
            // Messages from the server are unmasked binary frames.
            async fn send(s: &mut tokio::io::DuplexStream, data: &[u8]) {
                let mut f = vec![0x82u8];
                if data.len() < 126 {
                    f.push(data.len() as u8);
                } else {
                    f.push(126);
                    f.extend_from_slice(&(data.len() as u16).to_be_bytes());
                }
                f.extend_from_slice(data);
                s.write_all(&f).await.unwrap();
            }
            send(&mut server_io, b"RFB 003.008\n").await;
            send(&mut server_io, &[1, 2]).await; // one type: VNC authentication
            send(&mut server_io, b"0123456789abcdef").await;
            send(&mut server_io, &[0, 0, 0, 0]).await; // accepted
            let mut init = vec![0, 4, 0, 2];
            init.extend_from_slice(&[0; 16]);
            init.extend_from_slice(&[0, 0, 0, 3]);
            init.extend_from_slice(b"vm1");
            send(&mut server_io, &init).await;
            let mut update = vec![0u8, 0, 0, 4];
            update.extend_from_slice(&[0, 0, 0, 0, 0, 2, 0, 1]);
            update.extend_from_slice(&ENC_RAW.to_be_bytes());
            update.extend_from_slice(&[9; 8]);
            update.extend_from_slice(&[0, 2, 0, 0, 0, 2, 0, 1]);
            update.extend_from_slice(&ENC_COPYRECT.to_be_bytes());
            update.extend_from_slice(&[0, 0, 0, 0]);
            update.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 0]);
            update.extend_from_slice(&ENC_QEMU_EXT_KEY.to_be_bytes());
            update.extend_from_slice(&[0, 1, 0, 1, 0, 1, 0, 1]);
            update.extend_from_slice(&ENC_CURSOR.to_be_bytes());
            update.extend_from_slice(&[7, 7, 7, 0, 0x80]);
            send(&mut server_io, &update).await;
            // What the client sent: version, the chosen type, the answer, ClientInit, then the rest.
            let mut got = vec![0u8; 4096];
            let n = server_io.read(&mut got).await.unwrap();
            assert!(n > 0);
        });
        let (rd, wr) = tokio::io::split(client_io);
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(super::super::ws::write_all(wr, rx));
        let out = Out::ws(tx);
        let mut c = Client::open(Reader::new(rd, Vec::new(), out.clone()), out, "secret").await.unwrap();
        assert_eq!((c.width, c.height, c.name.as_str()), (4, 2, "vm1"));
        let ops = c.next().await.unwrap();
        assert_eq!(ops[0], Op::Raw { x: 0, y: 0, w: 2, h: 1, data: vec![9; 8] });
        assert_eq!(ops[1], Op::Copy { sx: 0, sy: 0, x: 2, y: 0, w: 2, h: 1 });
        assert!(c.ext_keys);
        assert_eq!(ops[2], Op::Cursor { hot_x: 1, hot_y: 1, w: 1, h: 1, bgra: vec![7, 7, 7, 255] });
        server.await.unwrap();
    }
}
