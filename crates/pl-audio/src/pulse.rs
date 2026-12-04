//! Linux: the user's sound server over PulseAudio's own protocol. PulseAudio speaks it, and so does PipeWire
//! (pipewire-pulse), so one way covers both (measured 20/11/2026: Ubuntu 22.04 with PulseAudio 15.99,
//! Ubuntu 26.04 with PipeWire 1.6.2; 26.04 has no pactl or paplay, only the server). In Rust: no library of
//! the system is needed.
//!
//! The program must run as the user whose sound it is, with that user's `XDG_RUNTIME_DIR` (the socket) and
//! `HOME` (PulseAudio's cookie).

use std::ffi::{CStr, CString};
use std::io::BufReader;
use std::os::unix::net::UnixStream;
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};
use futures::executor::block_on;
use pulseaudio::protocol::stream::{BufferAttr, StreamFlags};
use pulseaudio::protocol::{self, ChannelMap, Prop, Props, SampleFormat, SampleSpec};
use pulseaudio::{AsPlaybackSource as _, Client};
pub use pulseaudio::{PlaybackStream, RecordStream};

use crate::{RATE, bytes_for_ms};

/// `log10f` of our own. The pulseaudio crate takes the log10 of an f32 (volumes in dB), and linked on a new
/// system that asks for glibc 2.43's new version of `log10f`, which Ubuntu 22.04 (glibc 2.35) does not have
/// (20/11/2026, scripts/check-glibc.sh). Defined here, the call needs no version: through `log10` (glibc
/// 2.2.5), the same to an f32's precision.
#[cfg(target_env = "gnu")]
#[unsafe(no_mangle)]
pub extern "C" fn log10f(x: f32) -> f32 {
    f64::from(x).log10() as f32
}

/// What the computer plays, as a source to record (the monitor of the default output).
pub const DEFAULT_MONITOR: &str = "@DEFAULT_MONITOR@";

fn spec(channels: usize) -> (SampleSpec, ChannelMap) {
    let spec = SampleSpec { format: SampleFormat::S16Le, channels: channels as u8, sample_rate: RATE };
    let map = if channels == 1 { ChannelMap::mono() } else { ChannelMap::stereo() };
    (spec, map)
}

fn props(name: &CStr, role: &CStr) -> Props {
    let mut p = Props::new();
    p.set(Prop::MediaName, name);
    p.set(Prop::MediaRole, role);
    p.set(Prop::ApplicationName, c"Portlight");
    p.set(Prop::ApplicationIconName, c"portlight");
    p
}

/// A connection for the streams.
pub struct Pulse {
    client: Client,
}

/// The cookie the sound server is greeted with: the user's own when there is one, else 256 zero bytes. PipeWire
/// takes any cookie of that length, and PulseAudio a client of the same user on its local socket; an empty one
/// (none found) PipeWire turns away: "Protocol error: server error: invalid" (28/11/2026, the Snap Store's
/// Portlight on Ubuntu 26.04: inside a snap HOME is the snap's own folder, the user's is SNAP_REAL_HOME).
fn cookie() -> Vec<u8> {
    const LEN: usize = 256;
    let env = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(std::path::PathBuf::from);
    let mut paths: Vec<std::path::PathBuf> = env("PULSE_COOKIE").into_iter().collect();
    for home in [env("SNAP_REAL_HOME"), env("HOME")].into_iter().flatten() {
        paths.push(home.join(".config/pulse/cookie"));
        paths.push(home.join(".pulse-cookie"));
    }
    paths.iter().filter_map(|p| std::fs::read(p).ok()).find(|c| c.len() == LEN).unwrap_or_else(|| vec![0; LEN])
}

impl Pulse {
    pub fn connect() -> Result<Self> {
        let socket_path = pulseaudio::socket_path_from_env()
            .context("the sound server (PulseAudio or PipeWire): no socket in XDG_RUNTIME_DIR")?;
        let socket = UnixStream::connect(&socket_path)
            .with_context(|| format!("the sound server (PulseAudio or PipeWire) at {}", socket_path.display()))?;
        let client = Client::new_unix(c"Portlight", socket, Some(cookie())).context("the sound server (PulseAudio or PipeWire)")?;
        Ok(Self { client })
    }

    /// Record `source` (`DEFAULT_MONITOR`: what the computer plays) as 48 kHz 16-bit with `channels`, in
    /// pieces of about `latency`; `sink` gets each piece.
    pub fn record(&self, source: &str, channels: usize, latency: Duration, name: &CStr,
                  sink: impl FnMut(&[u8]) + Send + 'static) -> Result<RecordStream> {
        let (sample_spec, channel_map) = spec(channels);
        let fragment = bytes_for_ms(latency.as_millis() as u32, channels) as u32;
        let params = protocol::RecordStreamParams {
            source_name: Some(CString::new(source)?),
            sample_spec,
            channel_map,
            buffer_attr: BufferAttr { fragment_size: fragment, ..BufferAttr::default() },
            flags: StreamFlags { adjust_latency: true, ..StreamFlags::default() },
            props: props(name, c"phone"),
            ..Default::default()
        };
        block_on(self.client.create_record_stream(params, sink)).with_context(|| format!("record {source}"))
    }

    /// Play 48 kHz 16-bit sound with `channels` on `sink` (None: the default output). `fill` fills the bytes
    /// asked for and says how many; it must never say 0 (that ends the stream): silence when there is nothing.
    /// About `latency` waits in the server.
    pub fn play(&self, sink: Option<&str>, channels: usize, latency: Duration, name: &CStr, role: &CStr,
                fill: impl FnMut(&mut [u8]) -> usize + Send + 'static) -> Result<PlaybackStream> {
        let (sample_spec, channel_map) = spec(channels);
        let target = bytes_for_ms(latency.as_millis() as u32, channels) as u32;
        let params = protocol::PlaybackStreamParams {
            sink_name: Some(match sink {
                Some(s) => CString::new(s)?,
                None => protocol::DEFAULT_SINK.to_owned(),
            }),
            sample_spec,
            channel_map,
            buffer_attr: BufferAttr {
                target_length: target,
                pre_buffering: bytes_for_ms(20, channels) as u32,
                minimum_request_length: bytes_for_ms(10, channels) as u32,
                ..BufferAttr::default()
            },
            flags: StreamFlags { adjust_latency: true, ..StreamFlags::default() },
            props: props(name, role),
            ..Default::default()
        };
        block_on(self.client.create_playback_stream(params, fill.as_playback_source())).context("play")
    }
}

/// The module index LoadModule answers with.
struct ModuleIndex(u32);

impl protocol::TagStructRead for ModuleIndex {
    fn read(ts: &mut protocol::TagStructReader<'_>, _version: u16) -> Result<Self, protocol::ProtocolError> {
        Ok(Self(ts.read_u32()?))
    }
}

impl protocol::TagStructWrite for ModuleIndex {
    fn write(&self, ts: &mut protocol::TagStructWriter<'_>, _version: u16) -> Result<(), protocol::ProtocolError> {
        ts.write_u32(self.0)
    }
}

impl protocol::CommandReply for ModuleIndex {}

/// Commands the stream connection does not have (modules, the default source), on a connection of their own,
/// one at a time.
pub struct Control {
    sock: BufReader<UnixStream>,
    version: u16,
    seq: u32,
}

impl Control {
    pub fn connect() -> Result<Self> {
        let path = pulseaudio::socket_path_from_env().context("no sound server socket (XDG_RUNTIME_DIR)")?;
        let cookie = pulseaudio::cookie_path_from_env().and_then(|p| std::fs::read(p).ok()).unwrap_or_default();
        let sock = UnixStream::connect(&path).with_context(|| format!("connect {}", path.display()))?;
        sock.set_read_timeout(Some(Duration::from_secs(5)))?;
        let mut c = Self { sock: BufReader::new(sock), version: protocol::MAX_VERSION, seq: 0 };
        let auth = protocol::AuthParams { version: protocol::MAX_VERSION, supports_shm: false, supports_memfd: false, cookie };
        let reply: protocol::AuthReply = c.call(protocol::Command::Auth(auth))?;
        c.version = protocol::MAX_VERSION.min(reply.version);
        let mut p = Props::new();
        p.set(Prop::ApplicationName, c"Portlight");
        let _: protocol::SetClientNameReply = c.call(protocol::Command::SetClientName(p))?;
        Ok(c)
    }

    fn send(&mut self, cmd: &protocol::Command) -> Result<u32> {
        let seq = self.seq;
        self.seq += 1;
        protocol::write_command_message(self.sock.get_mut(), seq, cmd, self.version)?;
        Ok(seq)
    }

    fn call<R: protocol::CommandReply>(&mut self, cmd: protocol::Command) -> Result<R> {
        let seq = self.send(&cmd)?;
        let (got, reply) = protocol::read_reply_message::<R>(&mut self.sock, self.version)
            .map_err(|e| anyhow!("{cmd:?}: {e}"))?;
        if got != seq {
            bail!("the sound server answered out of turn");
        }
        Ok(reply)
    }

    fn call_ack(&mut self, cmd: protocol::Command) -> Result<()> {
        let seq = self.send(&cmd)?;
        let got = protocol::read_ack_message(&mut self.sock).map_err(|e| anyhow!("{cmd:?}: {e}"))?;
        if got != seq {
            bail!("the sound server answered out of turn");
        }
        Ok(())
    }

    pub fn server_info(&mut self) -> Result<protocol::ServerInfo> {
        self.call(protocol::Command::GetServerInfo)
    }

    /// Load a module of the server (`args` as pactl would take them); its index, for `unload_module`.
    pub fn load_module(&mut self, name: &str, args: &str) -> Result<u32> {
        let params = protocol::LoadModuleParams { name: CString::new(name)?, arguments: Some(CString::new(args)?) };
        let ModuleIndex(i) = self.call(protocol::Command::LoadModule(params)).with_context(|| format!("load {name}"))?;
        Ok(i)
    }

    pub fn unload_module(&mut self, index: u32) -> Result<()> {
        self.call_ack(protocol::Command::UnloadModule(index))
    }

    /// A source by name, if there is one.
    pub fn source_info(&mut self, name: &str) -> Result<Option<protocol::SourceInfo>> {
        let ask = protocol::GetSourceInfo { index: None, name: Some(CString::new(name)?) };
        let seq = self.send(&protocol::Command::GetSourceInfo(ask))?;
        match protocol::read_reply_message::<protocol::SourceInfo>(&mut self.sock, self.version) {
            Ok((got, info)) if got == seq => Ok(Some(info)),
            Ok(_) => bail!("the sound server answered out of turn"),
            Err(protocol::ProtocolError::ServerError(protocol::PulseError::NoEntity)) => Ok(None),
            Err(e) => Err(anyhow!("source {name}: {e}")),
        }
    }

    pub fn set_default_source(&mut self, name: &str) -> Result<()> {
        self.call_ack(protocol::Command::SetDefaultSource(CString::new(name)?))
    }

    pub fn set_default_sink(&mut self, name: &str) -> Result<()> {
        self.call_ack(protocol::Command::SetDefaultSink(CString::new(name)?))
    }
}

/// The name a module argument may carry: quoted for the server's own parser, with nothing in it that would
/// end the quotes.
pub fn quoted(s: &str) -> String {
    let clean: String = s.chars().filter(|c| !matches!(c, '"' | '\'' | '\\')).collect();
    format!("\"{clean}\"")
}

#[cfg(test)]
mod tests {
    #[test]
    fn names_in_module_arguments_cannot_break_out() {
        assert_eq!(super::quoted("Portlight Microphone"), "\"Portlight Microphone\"");
        assert_eq!(super::quoted("a\" b='c'\\"), "\"a b=c\"");
    }
}
