//! The sound of a computer without the agent (his choice of 25/11/2026, «Και τα τρία»; `M11-ΗΧΟΣ-ΠΡΟΧΕΙΡΟ-ΜΕΤΡΗΣΗ.md`).
//!
//! The computer plays into its RDP sound channel (`rdpsnd`): PCM, 44.1 kHz, stereo. The bridge makes it what the
//! agent sends (48 kHz, Opus packets of 20 ms, `pl_audio`) and sends it on a connection of its own, as the agent
//! does on its audio port: the app opens the bridge's console port again, asks for `RemoteSound` of the computer,
//! and `pl_audio::wire` follows. Not inside the console's RDP: there the sound would wait behind the pictures.
//!
//! One `Hub` per console of a computer; the newest sound connection wins. No microphone to the computer yet:
//! IronRDP has no channel for it.

use std::borrow::Cow;
use std::sync::{Arc, Mutex, Weak};

use anyhow::{Context as _, Result};
use ironrdp_rdpsnd::client::RdpsndClientHandler;
use ironrdp_rdpsnd::pdu::{AudioFormat, PitchPdu, VolumePdu, WaveFormat};
use pl_audio::codec::Encoder;
use pl_audio::resample::{Resampler, to_f32, to_i16};
use pl_audio::wire::{self, State, Wish};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWriteExt as _};
use tokio::sync::mpsc;

use super::console::Stream;

/// The computer's rate: the one format asked of it.
const COMPUTER_RATE: u32 = 44_100;
/// Packets waiting for the network; past it the newest sound is dropped (it would come late anyway).
const SEND_QUEUE: usize = 25;
const NO_MIC: &str = "No microphone to a computer without the Portlight agent yet.";

/// The one format asked of the computer: PCM, 44.1 kHz, stereo, 16 bits, which Windows (and FreeRDP's servers,
/// GNOME's among them) always offer. Only one, so the wave's format number can only mean it: IronRDP keeps the
/// formats both sides have in a set, in no order.
fn format() -> AudioFormat {
    AudioFormat {
        format: WaveFormat::PCM,
        n_channels: 2,
        n_samples_per_sec: COMPUTER_RATE,
        n_avg_bytes_per_sec: COMPUTER_RATE * 4,
        n_block_align: 4,
        bits_per_sample: 16,
        data: None,
    }
}

/// A console's sound: from the computer's channel (`Handler`) to the app's sound connection (`serve`).
#[derive(Default)]
pub struct Hub {
    inner: Mutex<HubInner>,
}

#[derive(Default)]
struct HubInner {
    /// The app's sound connection now (the newest wins), by its number.
    out: Option<(u64, mpsc::Sender<Vec<u8>>)>,
    next: u64,
    /// The app wants the sound (it is not muted).
    wanted: bool,
    /// Why there is no sound, for the app.
    error: Option<String>,
    /// Packets dropped because the network was behind (told now and then).
    dropped: u64,
}

/// The consoles of computers open now, by the computer's id there.
static HUBS: Mutex<Vec<(String, Weak<Hub>)>> = Mutex::new(Vec::new());

/// A new console of `computer`: its sound goes through this hub (and a newer console of it takes the place).
pub fn open(computer: &str) -> Arc<Hub> {
    let hub = Arc::new(Hub::default());
    let mut hubs = HUBS.lock().unwrap();
    hubs.retain(|(c, h)| c != computer && h.strong_count() > 0);
    hubs.push((computer.to_owned(), Arc::downgrade(&hub)));
    hub
}

/// The console of `computer` open now.
pub fn of(computer: &str) -> Result<Weak<Hub>> {
    let hubs = HUBS.lock().unwrap();
    let hub = hubs.iter().rev().find(|(c, h)| c == computer && h.strong_count() > 0).map(|(_, h)| Weak::clone(h));
    hub.context("this computer's Remote Desktop is not open through this bridge now")
}

impl Hub {
    /// No sound will come, and why.
    pub fn fail(&self, why: String) {
        self.inner.lock().unwrap().error = Some(why);
    }

    fn listening(&self) -> bool {
        let i = self.inner.lock().unwrap();
        i.wanted && i.out.is_some()
    }

    fn send(&self, packet: &[u8]) {
        let mut i = self.inner.lock().unwrap();
        if !i.wanted {
            return;
        }
        let sent = i.out.as_ref().map(|(_, out)| out.try_send(packet.to_vec()));
        if let Some(Err(mpsc::error::TrySendError::Full(_))) = sent {
            i.dropped += 1;
            if i.dropped.is_power_of_two() {
                eprintln!("[bridge] the network is slow: {} packets of sound dropped", i.dropped);
            }
        }
    }

    /// A new sound connection: the one before ends (its packets stop: their sender goes).
    fn attach(&self, out: mpsc::Sender<Vec<u8>>) -> u64 {
        let mut i = self.inner.lock().unwrap();
        i.next += 1;
        let id = i.next;
        i.out = Some((id, out));
        i.wanted = false;
        i.dropped = 0;
        id
    }

    fn detach(&self, id: u64) {
        let mut i = self.inner.lock().unwrap();
        if i.out.as_ref().is_some_and(|(n, _)| *n == id) {
            i.out = None;
            i.wanted = false;
        }
    }

    /// The app's wish (connection `id`), and how it is now.
    fn wish(&self, id: u64, wish: Wish) -> State {
        let mut i = self.inner.lock().unwrap();
        if i.out.as_ref().is_some_and(|(n, _)| *n == id) {
            i.wanted = wish.sound;
        }
        State {
            sound: wish.sound && i.error.is_none(),
            mic: false,
            sound_error: i.error.clone(),
            mic_error: wish.mic.then(|| NO_MIC.to_owned()),
            mic_name: None,
            // Never one through a bridge: the app opens none of its own.
            no_mic: true,
        }
    }
}

/// The computer's sound channel's end: each wave to Opus, to the hub.
pub struct Handler {
    hub: Arc<Hub>,
    formats: Vec<AudioFormat>,
    resampler: Resampler,
    encoder: Encoder,
    /// The computer's volume (its own slider): its waves come at full scale.
    volume: (f32, f32),
    floats: Vec<f32>,
    resampled: Vec<f32>,
    /// Samples at 48 kHz not yet a whole packet.
    pending: Vec<i16>,
    /// A wave in another format was told once.
    told: bool,
    /// The computer plays now (for the log: its start and its end).
    playing: bool,
}

impl std::fmt::Debug for Handler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("sound")
    }
}

impl Handler {
    pub fn new(hub: Arc<Hub>) -> Result<Self> {
        Ok(Self {
            hub,
            formats: vec![format()],
            resampler: Resampler::new(COMPUTER_RATE, pl_audio::RATE, pl_audio::SOUND_CHANNELS),
            encoder: Encoder::sound()?,
            volume: (1.0, 1.0),
            floats: Vec::new(),
            resampled: Vec::new(),
            pending: Vec::new(),
            told: false,
            playing: false,
        })
    }
}

/// RDP's volume (0 to 0xFFFF a side) as a scale.
fn scale(v: u16) -> f32 {
    f32::from(v) / f32::from(u16::MAX)
}

impl RdpsndClientHandler for Handler {
    fn get_formats(&self) -> &[AudioFormat] {
        &self.formats
    }

    fn wave(&mut self, format_no: usize, _ts: u32, data: Cow<'_, [u8]>) {
        if format_no != 0 {
            if !std::mem::replace(&mut self.told, true) {
                eprintln!("[bridge] the computer's sound came in format {format_no}, not the one asked: left out");
            }
            return;
        }
        if !std::mem::replace(&mut self.playing, true) {
            eprintln!("[bridge] the computer plays sound");
        }
        if !self.hub.listening() {
            self.pending.clear();
            return;
        }
        let (left, right) = self.volume;
        self.floats.clear();
        self.floats.extend(data.as_chunks::<2>().0.iter().enumerate().map(|(n, b)| {
            to_f32(i16::from_le_bytes(*b)) * if n % 2 == 0 { left } else { right }
        }));
        self.resampled.clear();
        self.resampler.process(&self.floats, &mut self.resampled);
        self.pending.extend(self.resampled.iter().map(|&s| to_i16(s)));
        let frame = self.encoder.frame_samples();
        let mut used = 0;
        while self.pending.len() - used >= frame {
            if let Ok(packet) = self.encoder.encode(&self.pending[used..used + frame]) {
                self.hub.send(packet);
            }
            used += frame;
        }
        self.pending.drain(..used);
    }

    fn set_volume(&mut self, volume: VolumePdu) {
        self.volume = (scale(volume.volume_left), scale(volume.volume_right));
    }

    fn set_pitch(&mut self, _pitch: PitchPdu) {}

    /// The computer stopped playing: the next sound starts afresh.
    fn close(&mut self) {
        if std::mem::take(&mut self.playing) {
            eprintln!("[bridge] the computer stopped playing");
        }
        self.pending.clear();
        self.resampler = Resampler::new(COMPUTER_RATE, pl_audio::RATE, pl_audio::SOUND_CHANNELS);
    }
}

/// One wire message (see `pl_audio::wire`).
async fn read(r: &mut (impl AsyncRead + Unpin), payload: &mut Vec<u8>) -> std::io::Result<u8> {
    let mut head = [0u8; 3];
    r.read_exact(&mut head).await?;
    payload.resize(usize::from(u16::from_le_bytes([head[1], head[2]])), 0);
    r.read_exact(payload).await?;
    Ok(head[0])
}

/// The app's sound connection, to its end: the app's wishes in, the state and the sound out. It ends when the app
/// goes, a newer connection takes its place, or the console ends.
pub async fn serve(stream: &mut Box<dyn Stream>, hub: Weak<Hub>) -> Result<String> {
    let (mut rd, mut wr) = tokio::io::split(stream);
    let (sound_tx, mut sound) = mpsc::channel::<Vec<u8>>(SEND_QUEUE);
    let (state_tx, mut states) = mpsc::unbounded_channel::<Vec<u8>>();
    let id = hub.upgrade().context("the console ended")?.attach(sound_tx);
    // Counted here: the hub may be gone first (the console ended), 25/11/2026 «0 packets sent» after sound was heard.
    let mut sent = 0u64;
    let writer = async {
        let mut buf = Vec::new();
        loop {
            let (kind, bytes) = tokio::select! {
                biased;
                Some(s) = states.recv() => (wire::CONTROL, s),
                p = sound.recv() => match p {
                    Some(p) => {
                        sent += 1;
                        (wire::SOUND, p)
                    }
                    None if hub.strong_count() == 0 => return Ok::<_, std::io::Error>("the console ended"),
                    None => return Ok("another sound connection took its place"),
                },
            };
            buf.clear();
            wire::write(&mut buf, kind, &bytes)?;
            wr.write_all(&buf).await?;
        }
    };
    let reader = async {
        let mut payload = Vec::new();
        loop {
            // The microphone's packets are left: none to the computer yet.
            if read(&mut rd, &mut payload).await? != wire::CONTROL {
                continue;
            }
            let Ok(wish) = serde_json::from_slice::<Wish>(&payload) else { continue };
            let Some(hub) = hub.upgrade() else { return Ok::<_, anyhow::Error>("the console ended") };
            let state = hub.wish(id, wish);
            let _ = state_tx.send(serde_json::to_vec(&state)?);
        }
    };
    let why = tokio::select! {
        w = writer => match w {
            Ok(why) => why.to_owned(),
            Err(e) => format!("the app's sound connection ended: {e}"),
        },
        r = reader => match r {
            Ok(why) => why.to_owned(),
            Err(e) => format!("the app's sound connection ended: {e:#}"),
        },
    };
    if let Some(hub) = hub.upgrade() {
        hub.detach(id);
    }
    Ok(format!("{why} ({sent} packets of sound sent)"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A second of a 441 Hz tone at 44.1 kHz, stereo, 16 bits.
    fn tone() -> Vec<u8> {
        (0..COMPUTER_RATE as usize)
            .flat_map(|n| {
                let s = ((n as f32 * 441.0 * std::f32::consts::TAU / COMPUTER_RATE as f32).sin() * 12_000.0) as i16;
                [s.to_le_bytes(), s.to_le_bytes()].concat()
            })
            .collect()
    }

    #[test]
    fn a_second_of_the_computers_sound_is_fifty_packets_once_the_app_listens() {
        let hub = open("c1");
        let mut h = Handler::new(Arc::clone(&hub)).unwrap();
        assert_eq!(h.get_formats(), [format()]);
        // Nobody listens: nothing is made.
        h.wave(0, 0, Cow::Owned(tone()));
        let (tx, mut rx) = mpsc::channel(100);
        let id = hub.attach(tx);
        let state = hub.wish(id, Wish { sound: true, mic: true });
        assert!(state.sound && !state.mic && state.mic_error.is_some());
        h.wave(0, 0, Cow::Owned(tone()));
        let mut packets = Vec::new();
        while let Ok(p) = rx.try_recv() {
            packets.push(p);
        }
        // 44 100 samples → 48 000 (±1), 960 to a packet.
        assert!((49..=50).contains(&packets.len()), "{}", packets.len());
        // They are Opus: they decode to 20 ms with sound in them.
        let mut dec = pl_audio::codec::Decoder::new(2).unwrap();
        let pcm = dec.decode(&packets[10]).unwrap();
        assert_eq!(pcm.len(), 1920);
        assert!(pcm.iter().any(|&s| s.abs() > 3000));
        // Muted: nothing more. Another format: left out.
        hub.wish(id, Wish { sound: false, mic: false });
        h.wave(0, 0, Cow::Owned(tone()));
        hub.wish(id, Wish { sound: true, mic: false });
        h.wave(1, 0, Cow::Owned(tone()));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn the_newest_console_and_connection_win() {
        let first = open("c2");
        let second = open("c2");
        assert!(Arc::ptr_eq(&of("c2").unwrap().upgrade().unwrap(), &second));
        drop(second);
        assert!(of("c2").is_err(), "the newest console ended: no older one comes back");
        drop(first);
        assert!(of("c3").is_err());

        let hub = open("c4");
        let (tx1, mut rx1) = mpsc::channel(4);
        let (tx2, _rx2) = mpsc::channel(4);
        let one = hub.attach(tx1);
        let two = hub.attach(tx2);
        // The first connection's packets stop: its sender went.
        assert!(matches!(rx1.try_recv(), Err(mpsc::error::TryRecvError::Disconnected)));
        hub.detach(one);
        assert!(hub.inner.lock().unwrap().out.as_ref().is_some_and(|(n, _)| *n == two), "an old one does not detach the new");
        hub.fail("no encoder".into());
        assert_eq!(hub.wish(two, Wish { sound: true, mic: false }).sound_error.as_deref(), Some("no encoder"));
    }

    /// The app's side, as its core does it: the target line, the answer line, then the wire messages.
    #[cfg(unix)]
    fn ask(computer: &str) -> (std::os::unix::net::UnixStream, serde_json::Value, std::thread::JoinHandle<()>) {
        use std::io::{Read as _, Write as _};
        let (bridge, mut app) = std::os::unix::net::UnixStream::pair().unwrap();
        let served = std::thread::spawn(move || {
            super::super::console::serve(bridge, |c| {
                c.set_nonblocking(true)?;
                Ok(Box::new(tokio::net::UnixStream::from_std(c)?))
            }, std::env::temp_dir());
        });
        app.write_all(format!("{{\"kind\":\"remote_sound\",\"computer\":\"{computer}\"}}\n").as_bytes()).unwrap();
        let mut answer = Vec::new();
        let mut b = [0u8];
        while app.read(&mut b).unwrap() == 1 && b[0] != b'\n' {
            answer.push(b[0]);
        }
        (app, serde_json::from_slice(&answer).unwrap(), served)
    }

    #[cfg(unix)]
    #[test]
    fn the_app_asks_the_bridge_for_the_sound_and_gets_it_until_the_console_ends() {
        let (_, answer, served) = ask("nobody");
        assert_eq!(answer["ok"], false, "{answer}");
        served.join().unwrap();

        let hub = open("c6");
        let mut h = Handler::new(Arc::clone(&hub)).unwrap();
        let (mut app, answer, served) = ask("c6");
        assert_eq!(answer["ok"], true, "{answer}");
        wire::write_json(&mut app, &Wish { sound: true, mic: false }).unwrap();
        let mut payload = Vec::new();
        assert_eq!(wire::read(&mut app, &mut payload).unwrap(), wire::CONTROL);
        let state: State = serde_json::from_slice(&payload).unwrap();
        assert!(state.sound && state.sound_error.is_none(), "{state:?}");
        h.wave(0, 0, Cow::Owned(tone()));
        assert_eq!(wire::read(&mut app, &mut payload).unwrap(), wire::SOUND);
        // The console ends: the sound connection ends after what was on its way.
        drop(h);
        drop(hub);
        let mut more = 0;
        while wire::read(&mut app, &mut payload).is_ok() {
            more += 1;
        }
        assert!(more < 50, "{more}");
        served.join().unwrap();
    }

    /// The console ends before the sound connection: what went out is still counted (25/11/2026: «0 packets of
    /// sound sent» was logged after the sound had been heard on the phone).
    #[tokio::test]
    async fn what_went_out_is_counted_when_the_console_ends_first() {
        use tokio::io::AsyncWriteExt as _;
        let hub = open("c7");
        let (bridge, mut app) = tokio::io::duplex(1 << 16);
        let weak = Arc::downgrade(&hub);
        let served = tokio::spawn(async move {
            let mut stream: Box<dyn Stream> = Box::new(bridge);
            serve(&mut stream, weak).await.unwrap()
        });
        let mut wish = Vec::new();
        wire::write_json(&mut wish, &Wish { sound: true, mic: false }).unwrap();
        app.write_all(&wish).await.unwrap();
        let mut payload = Vec::new();
        assert_eq!(read(&mut app, &mut payload).await.unwrap(), wire::CONTROL);
        for _ in 0..3 {
            hub.send(&[1, 2, 3]);
            assert_eq!(read(&mut app, &mut payload).await.unwrap(), wire::SOUND);
        }
        drop(hub);
        assert_eq!(served.await.unwrap(), "the console ended (3 packets of sound sent)");
    }

    #[test]
    fn the_computers_volume_scales_its_sound() {
        let hub = open("c5");
        let mut h = Handler::new(Arc::clone(&hub)).unwrap();
        let (tx, mut rx) = mpsc::channel(100);
        let id = hub.attach(tx);
        hub.wish(id, Wish { sound: true, mic: false });
        h.set_volume(VolumePdu { volume_left: 0, volume_right: 0 });
        h.wave(0, 0, Cow::Owned(tone()));
        let mut dec = pl_audio::codec::Decoder::new(2).unwrap();
        let p = rx.try_recv().unwrap();
        assert!(dec.decode(&p).unwrap().iter().all(|&s| s.abs() < 50), "silent at volume 0");
    }
}
