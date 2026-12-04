//! The remote computer's sound here, and this device's microphone there (20/11/2026; see `pl_audio`).
//!
//! A connection of its own to the agent's audio port, next to the RDP session, opened once the session is
//! connected. The sound is on from the start: the mute button turns it off, and the agent then sends
//! nothing. The microphone is off until its button is pressed, and only then is it opened here.
//!
//! What happens goes to the session's events: `{"event":"audio", "sound":…, "mic":…, "sound_error":…,
//! "mic_error":…, "mic_name":…}`.

use std::io::{BufReader, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, Mutex};

use anyhow::{Context as _, Result};
use pl_audio::buffer::PlayBuffer;
use pl_audio::codec::{Decoder, Encoder};
use pl_audio::wire::{self, State, Wish};
use serde_json::json;

use crate::events::Events;
use crate::record::RecordSlot;

/// Packets waiting for the network; past it the newest microphone sound is dropped.
const SEND_QUEUE: usize = 25;

type Outbox = SyncSender<(u8, Vec<u8>)>;

/// The sound card's side, while the sound is on.
struct Speaker {
    _out: Output,
}

/// This device's microphone, while its button is on.
struct Microphone {
    _input: Input,
}

#[cfg(target_os = "linux")]
type Output = (pl_audio::pulse::Pulse, pl_audio::pulse::PlaybackStream);
#[cfg(target_os = "linux")]
type Input = (pl_audio::pulse::Pulse, pl_audio::pulse::RecordStream);
#[cfg(any(windows, target_os = "android"))]
type Output = pl_audio::device::Running;
#[cfg(any(windows, target_os = "android"))]
type Input = pl_audio::device::Running;

struct Inner {
    wish: Wish,
    state: State,
    out: Option<Outbox>,
    speaker: Option<Speaker>,
    mic: Option<Microphone>,
    /// Why there is no microphone here (this device's side), for the user.
    local_mic_error: Option<String>,
    local_sound_error: Option<String>,
}

pub struct Audio {
    inner: Mutex<Inner>,
    buffer: Arc<Mutex<PlayBuffer>>,
    events: Arc<Events>,
    /// A copy of the connection, to end it from here.
    conn: Mutex<Option<Box<dyn Conn>>>,
    /// The session's recording (M14): the computer's sound and this microphone go to it too.
    record: RecordSlot,
    /// The sound plays here (false: a tab behind that is being recorded keeps the sound coming, unheard).
    play: AtomicBool,
}

trait Conn: Send {
    fn end(&self);
}

#[cfg(unix)]
impl Conn for std::os::unix::net::UnixStream {
    fn end(&self) {
        let _ = self.shutdown(std::net::Shutdown::Both);
    }
}

impl Conn for std::net::TcpStream {
    fn end(&self) {
        let _ = self.shutdown(std::net::Shutdown::Both);
    }
}

/// Where the sound comes from.
pub enum AudioTo {
    /// The computer's audio port through the tailnet (the normal way).
    Tailnet(String, Arc<pl_tailnet::Tailnet>),
    /// A computer without the agent (M11, 25/11/2026): the console port of the bridge at this tailnet address,
    /// asked for the sound of the computer it keeps by this id.
    Bridge(String, Arc<pl_tailnet::Tailnet>, String),
    /// "address:port" over plain TCP: TESTS ONLY (an agent with `--lan-test` has it at its RDP port + 3).
    Tcp(String),
}

impl Audio {
    /// Connect to the computer's audio port, in the background.
    pub fn start(to: AudioTo, events: Arc<Events>, record: RecordSlot) -> Arc<Self> {
        let audio = Arc::new(Self {
            inner: Mutex::new(Inner {
                wish: Wish { sound: true, mic: false },
                state: State::default(),
                out: None,
                speaker: None,
                mic: None,
                local_mic_error: None,
                local_sound_error: None,
            }),
            buffer: Arc::new(Mutex::new(PlayBuffer::new(pl_audio::SOUND_CHANNELS))),
            events,
            conn: Mutex::new(None),
            record,
            play: AtomicBool::new(true),
        });
        let a = Arc::clone(&audio);
        let _ = std::thread::Builder::new().name("pl-audio".into()).spawn(move || {
            match a.run(&to) {
                Ok(()) => log!("[audio] ended"),
                Err(e) => {
                    log!("[audio] {e:#}");
                    let mut i = a.inner.lock().unwrap();
                    i.state = State {
                        sound_error: Some("No sound from this computer (its Portlight is older, or it is out of reach).".to_owned()),
                        ..State::default()
                    };
                    drop(i);
                    a.report();
                }
            }
            a.stop_local();
        });
        audio
    }

    fn run(self: &Arc<Self>, to: &AudioTo) -> Result<()> {
        let (reader, writer, remote) = connect(to, &self.conn)?;
        let (tx, rx) = sync_channel::<(u8, Vec<u8>)>(SEND_QUEUE);
        std::thread::Builder::new().name("pl-audio-send".into()).spawn(move || send_loop(writer, rx))?;
        let wish = {
            let mut i = self.inner.lock().unwrap();
            i.out = Some(tx.clone());
            i.wish
        };
        log!("[audio] connected to {remote}");
        self.apply(wish);
        let mut reader = BufReader::new(reader);
        let mut payload = Vec::new();
        let mut decoder = Decoder::new(pl_audio::SOUND_CHANNELS)?;
        let mut tally = std::env::var_os("PORTLIGHT_LOG_SOUND").is_some().then(Tally::new);
        loop {
            match wire::read(&mut reader, &mut payload) {
                Ok(wire::CONTROL) => {
                    let Ok(state) = serde_json::from_slice::<State>(&payload) else { continue };
                    // The computer said no to the microphone (Windows has none, or it failed there).
                    let lost_mic = !state.mic && state.mic_error.is_some() && self.inner.lock().unwrap().mic.is_some();
                    self.inner.lock().unwrap().state = state;
                    if lost_mic {
                        // The computer could not take it: this side closes too, and the button goes back.
                        let mut i = self.inner.lock().unwrap();
                        i.mic = None;
                        i.wish.mic = false;
                    }
                    self.report();
                }
                Ok(wire::SOUND) => match decoder.decode(&payload) {
                    Ok(pcm) => {
                        if let Some(r) = self.record.lock().unwrap().as_ref() {
                            r.sound(pcm);
                        }
                        if let Some(t) = tally.as_mut() {
                            t.packet(pcm, &self.buffer);
                        }
                        if self.play.load(Ordering::Relaxed) {
                            self.buffer.lock().unwrap().push(pcm)
                        }
                    }
                    Err(e) => log!("[audio] {e:#}"),
                },
                Ok(_) => {}
                Err(_) => return Ok(()),
            }
        }
    }

    /// Whether the sound plays here (M14: a tab behind that records keeps it coming, unheard).
    pub fn set_play(&self, on: bool) {
        self.play.store(on, Ordering::Relaxed);
        if !on {
            self.buffer.lock().unwrap().clear();
        }
    }

    /// What the app's buttons say now: the sound on or muted, the microphone on or off.
    pub fn set(self: &Arc<Self>, sound: bool, mic: bool) {
        self.apply(Wish { sound, mic });
    }

    fn apply(self: &Arc<Self>, wish: Wish) {
        let mut i = self.inner.lock().unwrap();
        i.wish = wish;
        // This device's side first: the speaker for the sound, the microphone for the microphone.
        if wish.sound && i.speaker.is_none() {
            match open_speaker(Arc::clone(&self.buffer)) {
                Ok(s) => {
                    i.speaker = Some(s);
                    i.local_sound_error = None;
                }
                Err(e) => {
                    log!("[audio] no speaker: {e:#}");
                    i.local_sound_error = Some(format!("No sound output on this device: {e:#}"));
                }
            }
        } else if !wish.sound {
            i.speaker = None;
            self.buffer.lock().unwrap().clear();
        }
        let mut wish = wish;
        if wish.mic && i.state.no_mic {
            // The computer takes no microphone (Windows): this device's stays closed, and its "why" is told.
            wish.mic = false;
            i.wish.mic = false;
        } else if wish.mic && i.mic.is_none() {
            let record = Arc::clone(&self.record);
            match i.out.clone().context("not connected yet").and_then(|out| open_microphone(out, record)) {
                Ok(m) => {
                    i.mic = Some(m);
                    i.local_mic_error = None;
                }
                Err(e) => {
                    log!("[audio] no microphone here: {e:#}");
                    i.local_mic_error = Some(format!("No microphone on this device: {e:#}"));
                    wish.mic = false;
                    i.wish.mic = false;
                }
            }
        } else if !wish.mic {
            i.mic = None;
            i.local_mic_error = None;
        }
        if let Some(out) = i.out.clone()
            && let Ok(bytes) = serde_json::to_vec(&wish)
        {
            drop(i);
            let _ = out.send((wire::CONTROL, bytes));
        } else {
            drop(i);
        }
        self.report();
    }

    /// The state for the app: the computer's side, with this device's own troubles first.
    fn report(&self) {
        let i = self.inner.lock().unwrap();
        let s = &i.state;
        self.events.push(json!({
            "event": "audio",
            "connected": i.out.is_some(),
            "sound": s.sound && i.speaker.is_some(),
            "muted": !i.wish.sound,
            "mic": s.mic && i.mic.is_some(),
            "sound_error": i.local_sound_error.as_ref().or(s.sound_error.as_ref()),
            "mic_error": i.local_mic_error.as_ref().or(s.mic_error.as_ref()),
            "mic_name": s.mic_name,
            "no_mic": s.no_mic,
        }));
    }

    fn stop_local(&self) {
        let mut i = self.inner.lock().unwrap();
        i.out = None;
        i.speaker = None;
        i.mic = None;
    }

    /// End it (the session ended).
    pub fn close(&self) {
        if let Some(c) = self.conn.lock().unwrap().as_ref() {
            c.end();
        }
        self.stop_local();
    }

    /// How far behind the sound plays here, for the stats.
    pub fn stats(&self) -> serde_json::Value {
        let b = self.buffer.lock().unwrap();
        json!({"waiting_ms": b.waiting_ms(), "target_ms": b.target_ms(), "underruns": b.underruns, "dropped": b.dropped})
    }
}

impl Drop for Audio {
    fn drop(&mut self) {
        self.close();
    }
}

/// `PORTLIGHT_LOG_SOUND=1` (tests): once a second, what came from the computer and how the waiting sound
/// is doing here.
struct Tally {
    since: std::time::Instant,
    packets: u32,
    silent_runs: u32,
}

impl Tally {
    fn new() -> Self {
        Self { since: std::time::Instant::now(), packets: 0, silent_runs: 0 }
    }

    fn packet(&mut self, pcm: &[i16], buffer: &Mutex<PlayBuffer>) {
        self.packets += 1;
        // A millisecond or more of exact silence inside a packet that has sound: a gap the computer sent.
        if pcm.iter().any(|&s| s != 0) {
            let mut run = 0;
            for frame in pcm.chunks(pl_audio::SOUND_CHANNELS) {
                if frame.iter().all(|&s| s == 0) {
                    run += 1;
                    if run == pl_audio::RATE as usize / 1000 {
                        self.silent_runs += 1;
                    }
                } else {
                    run = 0;
                }
            }
        }
        if self.since.elapsed() >= std::time::Duration::from_secs(1) {
            let b = buffer.lock().unwrap();
            log!("[sound] {} packets, {} gaps inside them; waiting here {} ms (target {} ms), underruns {}, dropped {} samples",
                      self.packets, self.silent_runs, b.waiting_ms(), b.target_ms(), b.underruns, b.dropped);
            drop(b);
            *self = Self::new();
        }
    }
}

type Reader = Box<dyn Read + Send>;
type Writer = Box<dyn Write + Send>;

/// Ask the bridge for a computer's sound (as the session asks it for the console): the target as a JSON line, its
/// answer a JSON line; the sound's own messages follow.
fn ask_bridge(conn: &mut (impl Read + Write), computer: &str) -> Result<()> {
    let mut line = serde_json::to_vec(&pl_proto::ConsoleTarget::RemoteSound { computer: computer.to_owned() })?;
    line.push(b'\n');
    conn.write_all(&line)?;
    conn.flush()?;
    // Byte by byte: what follows the answer is the sound's.
    let mut answer = Vec::new();
    let mut b = [0u8];
    loop {
        if conn.read(&mut b)? == 0 {
            anyhow::bail!("the bridge closed the connection (an agent from before the sound of computers without it?)");
        }
        if b[0] == b'\n' {
            break;
        }
        answer.push(b[0]);
        if answer.len() > 64 * 1024 {
            anyhow::bail!("the bridge's answer is too long");
        }
    }
    let reply: pl_proto::WorkReply = serde_json::from_slice(&answer).context("the bridge's answer")?;
    if !reply.ok {
        anyhow::bail!("{}", reply.error.unwrap_or_else(|| "no sound from the bridge".to_owned()));
    }
    Ok(())
}

fn connect(to: &AudioTo, keep: &Mutex<Option<Box<dyn Conn>>>) -> Result<(Reader, Writer, String)> {
    let tcp = |addr: &str| -> Result<(Reader, Writer)> {
        let s = std::net::TcpStream::connect(addr).with_context(|| format!("connect {addr}"))?;
        s.set_nodelay(true)?;
        *keep.lock().unwrap() = Some(Box::new(s.try_clone()?));
        Ok((Box::new(s.try_clone()?), Box::new(s)))
    };
    match to {
        AudioTo::Tcp(addr) => {
            let (r, w) = tcp(addr)?;
            Ok((r, w, addr.clone()))
        }
        AudioTo::Tailnet(host, tn) => tailnet(tn, format!("{host}:{}", pl_proto::AGENT_AUDIO_PORT), None, keep),
        AudioTo::Bridge(host, tn, computer) => tailnet(tn, format!("{host}:{}", pl_proto::AGENT_CONSOLE_PORT), Some(computer), keep),
    }
}

/// `remote` through the tailnet; for a bridge, the computer's sound asked of it first.
fn tailnet(tn: &pl_tailnet::Tailnet, remote: String, computer: Option<&str>, keep: &Mutex<Option<Box<dyn Conn>>>)
           -> Result<(Reader, Writer, String)> {
    #[cfg(unix)]
    let mut s = {
        let fd = tn.dial_within(&remote, std::time::Duration::from_secs(10)).with_context(|| format!("reach {remote}"))?;
        std::os::unix::net::UnixStream::from(fd)
    };
    #[cfg(not(unix))]
    let mut s = tn.dial_within(&remote, std::time::Duration::from_secs(10)).with_context(|| format!("reach {remote}"))?;
    *keep.lock().unwrap() = Some(Box::new(s.try_clone()?));
    if let Some(c) = computer {
        ask_bridge(&mut s, c)?;
    }
    Ok((Box::new(s.try_clone()?), Box::new(s), remote))
}

fn send_loop(mut writer: Writer, rx: Receiver<(u8, Vec<u8>)>) {
    for (kind, bytes) in rx {
        if wire::write(&mut writer, kind, &bytes).is_err() {
            return;
        }
    }
}

/// 20 ms frames of the microphone, encoded and sent (the newest dropped when the network is behind).
fn mic_sender(out: Outbox, record: RecordSlot) -> Result<impl FnMut(&[i16]) + Send + 'static> {
    let mut encoder = Encoder::mic()?;
    let mut pending: Vec<i16> = Vec::with_capacity(encoder.frame_samples() * 4);
    Ok(move |pcm: &[i16]| {
        // The recording hears what the computer hears (M14).
        if let Some(r) = record.lock().unwrap().as_ref() {
            r.mic(pcm);
        }
        pending.extend_from_slice(pcm);
        let frame = encoder.frame_samples();
        let mut used = 0;
        while pending.len() - used >= frame {
            if let Ok(packet) = encoder.encode(&pending[used..used + frame]) {
                // Full: the network is behind, this piece goes. Gone: the connection ended.
                let _ = out.try_send((wire::MIC, packet.to_vec()));
            }
            used += frame;
        }
        pending.drain(..used);
    })
}

#[cfg(target_os = "linux")]
fn open_speaker(buffer: Arc<Mutex<PlayBuffer>>) -> Result<Speaker> {
    use pl_audio::pulse::Pulse;
    let pulse = Pulse::connect()?;
    let mut pcm: Vec<i16> = Vec::new();
    let stream = pulse.play(None, pl_audio::SOUND_CHANNELS, std::time::Duration::from_millis(40), c"Remote computer", c"video",
                            move |bytes: &mut [u8]| {
        let n = bytes.len() / 2 / pl_audio::SOUND_CHANNELS * pl_audio::SOUND_CHANNELS;
        if n == 0 {
            // Never 0 (that would end the stream): silence.
            bytes.fill(0);
            return bytes.len();
        }
        pcm.resize(n, 0);
        buffer.lock().unwrap().fill(&mut pcm);
        pl_audio::bytes_from_samples(&pcm, &mut bytes[..n * 2]);
        n * 2
    })?;
    Ok(Speaker { _out: (pulse, stream) })
}

#[cfg(target_os = "linux")]
fn open_microphone(out: Outbox, record: RecordSlot) -> Result<Microphone> {
    use pl_audio::pulse::Pulse;
    let pulse = Pulse::connect()?;
    let mut send = mic_sender(out, record)?;
    let mut pcm: Vec<i16> = Vec::new();
    let stream = pulse.record("@DEFAULT_SOURCE@", pl_audio::MIC_CHANNELS, std::time::Duration::from_millis(20), c"Microphone to the remote computer",
                              move |bytes: &[u8]| {
        pcm.clear();
        pl_audio::samples_from_bytes(bytes, &mut pcm);
        send(&pcm);
    })?;
    Ok(Microphone { _input: (pulse, stream) })
}

#[cfg(any(windows, target_os = "android"))]
fn open_speaker(buffer: Arc<Mutex<PlayBuffer>>) -> Result<Speaker> {
    let out = pl_audio::device::play(pl_audio::SOUND_CHANNELS, move |pcm: &mut [i16]| buffer.lock().unwrap().fill(pcm))?;
    Ok(Speaker { _out: out })
}

#[cfg(any(windows, target_os = "android"))]
fn open_microphone(out: Outbox, record: RecordSlot) -> Result<Microphone> {
    let input = pl_audio::device::record(pl_audio::MIC_CHANNELS, mic_sender(out, record)?)?;
    Ok(Microphone { _input: input })
}
