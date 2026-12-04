//! A small WebSocket client (RFC 6455): only what Proxmox's console needs. The opening over a connection already
//! made (TLS to the server), binary messages both ways, pings answered, the close. The same as the one the
//! Proxmox Controller carries its consoles with (`core/websocket.py`, measured on PVE 9.1).
//!
//! The reading half and the writing half work apart: the reader gives whole messages, and whatever goes out
//! (the console's keys and mouse, the answers to pings) goes through one queue to one writer, as whole frames.

use anyhow::{Context as _, Result, bail};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};
use tokio::sync::mpsc::UnboundedSender;

const GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
/// The longest answer head to the opening.
const MAX_HEAD: usize = 16 * 1024;
/// The largest message taken: a whole 4K screen in raw pixels is 33 MB.
const MAX_MESSAGE: u64 = 64 << 20;

const OP_CONTINUATION: u8 = 0;
const OP_BINARY: u8 = 2;
const OP_CLOSE: u8 = 8;
const OP_PING: u8 = 9;
const OP_PONG: u8 = 10;

/// What the server answers a key with (`Sec-WebSocket-Accept`).
pub fn accept_key(key: &str) -> String {
    let digest = ring::digest::digest(&ring::digest::SHA1_FOR_LEGACY_USE_ONLY, format!("{key}{GUID}").as_bytes());
    BASE64.encode(digest.as_ref())
}

fn random<const N: usize>() -> [u8; N] {
    use ring::rand::SecureRandom as _;
    let mut b = [0u8; N];
    // The system's random numbers; a mask only needs to be unpredictable to the network on the way.
    let _ = ring::rand::SystemRandom::new().fill(&mut b);
    b
}

/// The opening: `GET path` with `headers`, answered by "101 Switching Protocols". Gives the bytes that came
/// after the answer's head (the start of the first messages). An answer other than 101 is the error, with its
/// status line ("401 No ticket").
pub async fn open<S: AsyncRead + AsyncWrite + Unpin>(stream: &mut S, host: &str, path: &str, headers: &[(&str, &str)])
                                                       -> Result<Vec<u8>> {
    let key = BASE64.encode(random::<16>());
    let mut request = format!(
        "GET {path} HTTP/1.1\r\nHost: {host}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
         Sec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Protocol: binary\r\n"
    );
    for (name, value) in headers {
        request.push_str(&format!("{name}: {value}\r\n"));
    }
    request.push_str("\r\n");
    stream.write_all(request.as_bytes()).await?;
    stream.flush().await?;

    let mut head = Vec::new();
    let end = loop {
        if let Some(i) = head.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
        if head.len() > MAX_HEAD {
            bail!("the server's answer is too long to be one");
        }
        let mut buf = [0u8; 4096];
        let n = stream.read(&mut buf).await?;
        if n == 0 {
            bail!("the server closed the connection without an answer");
        }
        head.extend_from_slice(&buf[..n]);
    };
    let text = String::from_utf8_lossy(&head[..end]).into_owned();
    let status = text.lines().next().unwrap_or("").trim().to_owned();
    let code = status.split_whitespace().nth(1).unwrap_or("");
    if code != "101" {
        bail!("{}", status.split_once(' ').map_or(status.as_str(), |(_, rest)| rest));
    }
    let accept = text
        .lines()
        .find_map(|l| l.split_once(':').filter(|(n, _)| n.trim().eq_ignore_ascii_case("sec-websocket-accept")))
        .map(|(_, v)| v.trim().to_owned())
        .context("the server did not confirm the opening")?;
    if accept != accept_key(&key) {
        bail!("the server confirmed the opening with the wrong key");
    }
    Ok(head[end..].to_vec())
}

/// One frame, as a client sends it (masked).
pub fn frame(opcode: u8, payload: &[u8]) -> Vec<u8> {
    frame_with(opcode, payload, random::<4>())
}

fn frame_with(opcode: u8, payload: &[u8], mask: [u8; 4]) -> Vec<u8> {
    let n = payload.len();
    let mut out = Vec::with_capacity(n + 14);
    out.push(0x80 | opcode);
    match n {
        0..=125 => out.push(0x80 | n as u8),
        126..=65535 => {
            out.push(0x80 | 126);
            out.extend_from_slice(&(n as u16).to_be_bytes());
        }
        _ => {
            out.push(0x80 | 127);
            out.extend_from_slice(&(n as u64).to_be_bytes());
        }
    }
    out.extend_from_slice(&mask);
    out.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
    out
}

/// Where whole messages go out, through the one writer: as WebSocket frames (a Proxmox console), or as they are
/// (a VNC server reached by plain TCP).
#[derive(Clone)]
pub struct Out {
    tx: UnboundedSender<Vec<u8>>,
    framed: bool,
}

impl Out {
    /// Messages go as WebSocket frames.
    pub fn ws(tx: UnboundedSender<Vec<u8>>) -> Self {
        Self { tx, framed: true }
    }

    /// Messages go as they are (plain TCP).
    pub fn plain(tx: UnboundedSender<Vec<u8>>) -> Self {
        Self { tx, framed: false }
    }

    /// A binary message. False once the writer is gone (the connection ended).
    pub fn send(&self, data: &[u8]) -> bool {
        self.tx.send(if self.framed { frame(OP_BINARY, data) } else { data.to_vec() }).is_ok()
    }

    fn pong(&self, data: &[u8]) {
        if self.framed {
            let _ = self.tx.send(frame(OP_PONG, data));
        }
    }

    /// The close (the other side answers and ends the connection). Plain TCP has none: its writer is stopped.
    pub fn close(&self) {
        if self.framed {
            let _ = self.tx.send(frame(OP_CLOSE, &[]));
        }
    }
}

/// Write each frame from the queue until it closes or the connection breaks.
pub async fn write_all<W: AsyncWrite + Unpin>(mut w: W, mut queue: tokio::sync::mpsc::UnboundedReceiver<Vec<u8>>) {
    while let Some(f) = queue.recv().await {
        if w.write_all(&f).await.is_err() || w.flush().await.is_err() {
            break;
        }
    }
    let _ = w.shutdown().await;
}

/// Whole messages from the server. Pings are answered through `out`.
pub struct Reader<R> {
    r: R,
    /// Bytes read already (after the opening's answer) and not used yet.
    pending: Vec<u8>,
    at: usize,
    out: Out,
}

impl<R: AsyncRead + Unpin> Reader<R> {
    pub fn new(r: R, leftover: Vec<u8>, out: Out) -> Self {
        Self { r, pending: leftover, at: 0, out }
    }

    async fn exact(&mut self, n: usize) -> Result<Vec<u8>> {
        let have = self.pending.len() - self.at;
        let mut v = Vec::with_capacity(n);
        let take = have.min(n);
        v.extend_from_slice(&self.pending[self.at..self.at + take]);
        self.at += take;
        if self.at == self.pending.len() {
            self.pending.clear();
            self.at = 0;
        }
        if v.len() < n {
            let start = v.len();
            v.resize(n, 0);
            self.r.read_exact(&mut v[start..]).await.context("the console's connection ended")?;
        }
        Ok(v)
    }

    /// The next whole message (its data), or None when the server closed.
    pub async fn message(&mut self) -> Result<Option<Vec<u8>>> {
        let mut message = Vec::new();
        loop {
            let h = self.exact(2).await?;
            let (fin, opcode, masked) = (h[0] & 0x80 != 0, h[0] & 0x0F, h[1] & 0x80 != 0);
            let mut len = u64::from(h[1] & 0x7F);
            if len == 126 {
                len = u64::from(u16::from_be_bytes(self.exact(2).await?.try_into().expect("2 bytes")));
            } else if len == 127 {
                len = u64::from_be_bytes(self.exact(8).await?.try_into().expect("8 bytes"));
            }
            if len + message.len() as u64 > MAX_MESSAGE {
                bail!("the console sent a message too big to take ({len} bytes)");
            }
            let mask = if masked { Some(self.exact(4).await?) } else { None };
            let mut payload = self.exact(len as usize).await?;
            if let Some(m) = mask {
                for (i, b) in payload.iter_mut().enumerate() {
                    *b ^= m[i % 4];
                }
            }
            match opcode {
                OP_CLOSE => return Ok(None),
                OP_PING => self.out.pong(&payload),
                OP_PONG => {}
                OP_CONTINUATION | 1 | OP_BINARY => {
                    message.extend_from_slice(&payload);
                    if fin {
                        return Ok(Some(message));
                    }
                }
                other => bail!("the console sent a frame this agent does not know ({other})"),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_accept_key_is_the_one_of_the_rfc() {
        // RFC 6455, section 1.3.
        assert_eq!(accept_key("dGhlIHNhbXBsZSBub25jZQ=="), "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=");
    }

    #[test]
    fn frames_carry_their_length_and_mask() {
        let f = frame_with(OP_BINARY, b"Hello", [0x37, 0xfa, 0x21, 0x3d]);
        // RFC 6455, section 5.7: a masked "Hello".
        assert_eq!(f, [0x82, 0x85, 0x37, 0xfa, 0x21, 0x3d, 0x7f, 0x9f, 0x4d, 0x51, 0x58]);
        assert_eq!(&frame_with(OP_BINARY, &[0; 300], [0; 4])[1..4], &[0x80 | 126, 1, 44]);
        assert_eq!(frame_with(OP_BINARY, &vec![0; 70000], [0; 4])[1], 0x80 | 127);
    }

    #[tokio::test]
    async fn messages_come_whole_and_pings_are_answered() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        // From the server (not masked): a ping, a message in two pieces, then the close.
        let mut wire = vec![0x89, 0x02, b'h', b'i'];
        wire.extend_from_slice(&[0x02, 0x03, b'a', b'b', b'c']);
        wire.extend_from_slice(&[0x80, 0x02, b'd', b'e']);
        wire.extend_from_slice(&[0x88, 0x00]);
        let (first, rest) = wire.split_at(5);
        let mut r = Reader::new(rest, first.to_vec(), Out::ws(tx));
        assert_eq!(r.message().await.unwrap().as_deref(), Some(&b"abcde"[..]));
        assert_eq!(r.message().await.unwrap(), None);
        let pong = rx.recv().await.unwrap();
        assert_eq!(pong[0], 0x80 | OP_PONG);
        assert_eq!(pong.len(), 2 + 4 + 2);
    }

    #[tokio::test]
    async fn the_opening_checks_the_servers_answer() {
        let (mut client, mut server) = tokio::io::duplex(8192);
        let task = tokio::spawn(async move {
            let mut buf = vec![0u8; 4096];
            let n = server.read(&mut buf).await.unwrap();
            let request = String::from_utf8_lossy(&buf[..n]).into_owned();
            assert!(request.starts_with("GET /api2/json/x HTTP/1.1\r\n"), "{request}");
            assert!(request.contains("Authorization: PVEAPIToken=a@pve!b=c\r\n"));
            let key = request.lines().find_map(|l| l.strip_prefix("Sec-WebSocket-Key: ")).unwrap().to_owned();
            let answer = format!("HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
                                  Sec-WebSocket-Accept: {}\r\n\r\nRFB 003.008\n", accept_key(&key));
            server.write_all(answer.as_bytes()).await.unwrap();
        });
        let left = open(&mut client, "pve:8006", "/api2/json/x", &[("Authorization", "PVEAPIToken=a@pve!b=c")]).await.unwrap();
        assert_eq!(left, b"RFB 003.008\n");
        task.await.unwrap();

        let (mut client, mut server) = tokio::io::duplex(8192);
        tokio::spawn(async move {
            let mut buf = vec![0u8; 4096];
            let _ = server.read(&mut buf).await;
            server.write_all(b"HTTP/1.1 401 No ticket\r\n\r\n").await.unwrap();
        });
        let e = open(&mut client, "pve:8006", "/x", &[]).await.unwrap_err();
        assert_eq!(e.to_string(), "401 No ticket");
    }
}
