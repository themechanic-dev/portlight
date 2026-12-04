//! A computer's own VNC server, reached from the bridge by plain TCP (his choice of 25/11/2026, «A · Βασικό VNC»;
//! `M11-VNC-ΜΕΤΡΗΣΗ.md`): only computers of this network, with no sign-in or its VNC password, kept here like the
//! Remote Desktop ones. VNC itself does not encrypt: that stays inside the home network; from the bridge to the app
//! everything goes through the tailnet.

use std::time::Duration;

use anyhow::{Context as _, Result};
use tokio::net::tcp::OwnedReadHalf;

use super::rfb::{Client, Plain};
use super::ws::{self, Out};
use super::net;

/// VNC's port (display :0).
pub const PORT: u16 = 5900;
/// The longest a VNC server may take to let us in.
const TIMEOUT: Duration = Duration::from_secs(20);

/// A VNC server signed in to: the client, where its messages go, and the writer that sends them.
pub struct Opened {
    pub client: Client<Plain<OwnedReadHalf>>,
    pub out: Out,
    pub writer: tokio::task::JoinHandle<()>,
}

/// Connect to a computer of this network and sign in (`password` empty: a server that wants none).
pub async fn open(address: &str, password: &str) -> Result<Opened> {
    let (host, port) = net::split_address(address, PORT)?;
    let addr = net::on_own_network(&host, port)?;
    let tcp = tokio::time::timeout(TIMEOUT, tokio::net::TcpStream::connect(addr)).await
        .with_context(|| format!("{addr} did not answer"))?
        .with_context(|| format!("no VNC server at {addr}"))?;
    let _ = tcp.set_nodelay(true);
    let (rd, wr) = tcp.into_split();
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let writer = tokio::spawn(ws::write_all(wr, rx));
    let out = Out::plain(tx);
    let signed = tokio::time::timeout(TIMEOUT, Client::open(Plain(rd), out.clone(), password)).await;
    match signed {
        Ok(Ok(client)) => Ok(Opened { client, out, writer }),
        Ok(Err(e)) => {
            writer.abort();
            Err(e.context(format!("the VNC server at {addr}")))
        }
        Err(_) => {
            writer.abort();
            anyhow::bail!("the VNC server at {addr} did not let us in within {} s", TIMEOUT.as_secs())
        }
    }
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    use super::*;

    /// A VNC server of the test's own: RFB 3.8, VNC password, a 4×2 screen named «pc»; it sends one clipboard.
    async fn server(listener: tokio::net::TcpListener) -> Vec<u8> {
        let (mut s, _) = listener.accept().await.unwrap();
        s.write_all(b"RFB 003.008\n").await.unwrap();
        let mut v = [0u8; 12];
        s.read_exact(&mut v).await.unwrap();
        s.write_all(&[2, 19, 2]).await.unwrap(); // VeNCrypt and the VNC password
        let mut chosen = [0u8];
        s.read_exact(&mut chosen).await.unwrap();
        assert_eq!(chosen[0], 2);
        s.write_all(b"0123456789abcdef").await.unwrap();
        let mut answer = [0u8; 16];
        s.read_exact(&mut answer).await.unwrap();
        assert_eq!(answer, super::super::rfb::vnc_response("secret", b"0123456789abcdef"));
        s.write_all(&[0, 0, 0, 0]).await.unwrap();
        let mut shared = [0u8];
        s.read_exact(&mut shared).await.unwrap();
        let mut init = vec![0, 4, 0, 2];
        init.extend_from_slice(&[0; 16]);
        init.extend_from_slice(&[0, 0, 0, 2]);
        init.extend_from_slice(b"pc");
        s.write_all(&init).await.unwrap();
        // ServerCutText: «café».
        s.write_all(&[3, 0, 0, 0, 0, 0, 0, 4, b'c', b'a', b'f', 0xE9]).await.unwrap();
        // What the client sends after: pixel format, encodings, the first update request, and its clipboard.
        let mut got = Vec::new();
        let mut buf = [0u8; 256];
        while !got.ends_with(b"?") {
            let n = s.read(&mut buf).await.unwrap();
            if n == 0 {
                break;
            }
            got.extend_from_slice(&buf[..n]);
        }
        got
    }

    #[tokio::test]
    async fn a_vnc_server_of_this_network_signs_in_and_shares_its_clipboard() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = listener.local_addr().unwrap();
        let served = tokio::spawn(server(listener));
        let mut o = open(&at.to_string(), "secret").await.unwrap();
        assert_eq!((o.client.width, o.client.height, o.client.name.as_str()), (4, 2, "pc"));
        assert_eq!(o.client.next().await.unwrap(), [super::super::rfb::Op::Clipboard("café".into())]);
        // The app's text: Latin-1, what it cannot hold as «?».
        o.out.send(&super::super::rfb::client_cut_text("é λ"));
        let got = served.await.unwrap();
        assert!(got.ends_with(&[6, 0, 0, 0, 0, 0, 0, 3, 0xE9, b' ', b'?']), "{got:?}");
        o.writer.abort();
    }

    #[tokio::test]
    async fn a_server_that_wants_what_portlight_cannot_do_says_so() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            s.write_all(b"RFB 003.008\n").await.unwrap();
            let mut v = [0u8; 12];
            s.read_exact(&mut v).await.unwrap();
            s.write_all(&[3, 30, 33, 36]).await.unwrap(); // a Mac without a VNC password
            let mut rest = [0u8; 8];
            let _ = s.read(&mut rest).await;
        });
        let e = open(&at.to_string(), "").await.err().expect("refused");
        let text = format!("{e:#}");
        assert!(text.contains("Apple's own") && text.contains("VNC password"), "{text}");
    }
}
