//! The computer's sound to the app, and the app's microphone to the computer (20/11/2026).
//!
//! The tailnet's audio port (`pl_proto::AGENT_AUDIO_PORT`, the owner's devices only) is forwarded to a Unix
//! socket in root's own folder, as the work port is. The sound belongs to the user on the screen, and only a
//! program of theirs may use their sound server: for each connection the agent starts a helper — itself
//! again, `--audio-helper`, as that user — and hands the connection over. The newest connection wins.
//!
//! The helper speaks `pl_audio::wire`:
//! - sound on: it records what the computer plays (the monitor of the default output) and sends it in Opus;
//! - microphone on: a source «Portlight Microphone» appears (`module-pipe-source`, fed by the helper) and
//!   becomes the default input. Off, or the end of the connection, and it is gone, with the default input as
//!   it was before.

use std::fs::File;
use std::io::{BufReader, Write as _};
use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd};
use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use pl_audio::buffer::PlayBuffer;
use pl_audio::codec::{Decoder, Encoder};
use pl_audio::pulse::{self, Control, Pulse};
use pl_audio::wire::{self, State, Wish};

/// The audio socket: its folder is root's alone (0700), shared with the work socket.
pub const SOCKET: &str = "/run/portlight-agent/audio.sock";
/// The microphone's source, and what the user sees.
const MIC_SOURCE: &str = "portlight_mic";
const MIC_NAME: &str = "Portlight Microphone";
/// The most of the microphone waiting in the source's pipe; past it the helper waits.
const MIC_PIPE_MS: u32 = 40;
/// Packets waiting for the network; past it the newest sound is dropped (it would come late anyway).
const SEND_QUEUE: usize = 25;

static READY: AtomicBool = AtomicBool::new(false);

/// Whether the audio socket listens (the agent then says "audio" in its info).
pub fn ready() -> bool {
    READY.load(Ordering::Relaxed)
}

// --- the agent's side (root) ------------------------------------------------------------------------------

/// Listen on `path` (made only root's); each connection goes to a new helper, and the one before ends.
pub fn start(path: &Path) -> Result<()> {
    let dir = path.parent().context("the socket's folder")?;
    std::fs::create_dir_all(dir)?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    let _ = std::fs::remove_file(path);
    let listener = UnixListener::bind(path).with_context(|| format!("listen on {}", path.display()))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    std::thread::Builder::new().name("audio".into()).spawn(move || serve_viewers(listener.incoming()))?;
    READY.store(true, Ordering::Relaxed);
    eprintln!("[audio] sound and microphone on {}", path.display());
    Ok(())
}

/// TESTS ONLY (`--lan-test`): also plain connections from the local network on `addr`.
pub fn start_lan(addr: std::net::SocketAddr) -> Result<()> {
    let listener = std::net::TcpListener::bind(addr).with_context(|| format!("listen on {addr}"))?;
    std::thread::Builder::new().name("audio-lan".into()).spawn(move || {
        serve_viewers(listener.incoming().inspect(|c| {
            if let Ok(c) = c {
                let _ = c.set_nodelay(true);
            }
        }))
    })?;
    READY.store(true, Ordering::Relaxed);
    eprintln!("[audio] TEST MODE: sound and microphone also on {addr}");
    Ok(())
}

/// A connection the helper can be handed.
trait Viewer: std::os::fd::AsFd {
    fn end(&self);
}

impl Viewer for UnixStream {
    fn end(&self) {
        let _ = self.shutdown(std::net::Shutdown::Both);
    }
}

impl Viewer for std::net::TcpStream {
    fn end(&self) {
        let _ = self.shutdown(std::net::Shutdown::Both);
    }
}

fn serve_viewers<V: Viewer>(incoming: impl Iterator<Item = std::io::Result<V>>) {
    let mut current: Option<(Child, V)> = None;
    for conn in incoming {
        let Ok(conn) = conn else { continue };
        if let Some((child, old)) = current.take() {
            end_helper(child, &old);
        }
        match spawn_helper(&conn) {
            Ok(child) => {
                eprintln!("[audio] a viewer: helper {} as the user on the screen", child.id());
                current = Some((child, conn));
            }
            Err(e) => {
                eprintln!("[audio] no helper: {e:#}");
                let state = State {
                    sound_error: Some(format!("No sound from this computer: {e:#}")),
                    mic_error: Some("No microphone on this computer now.".to_owned()),
                    ..State::default()
                };
                if let Ok(fd) = conn.as_fd().try_clone_to_owned() {
                    let _ = wire::write_json(&mut File::from(fd), &state);
                }
            }
        }
    }
}

/// The helper as the user whose session is on the screen, with the connection as its stdin and stdout.
fn spawn_helper(conn: &impl Viewer) -> Result<Child> {
    let (uid, gid) = crate::layout::screen_user().context("nobody is signed in on the screen")?;
    let home = crate::work::by_uid(uid).map(|u| u.home).unwrap_or_else(|| PathBuf::from("/"));
    let input: OwnedFd = conn.as_fd().try_clone_to_owned()?;
    let output: OwnedFd = conn.as_fd().try_clone_to_owned()?;
    Command::new(crate::linux_main::OWN_PROGRAM)
        .arg0("portlight-agent")
        .arg("--audio-helper")
        .env_clear()
        .env("XDG_RUNTIME_DIR", format!("/run/user/{uid}"))
        .env("HOME", home)
        .env("PATH", "/usr/bin:/bin")
        .uid(uid)
        .gid(gid)
        .stdin(Stdio::from(input))
        .stdout(Stdio::from(output))
        .stderr(Stdio::inherit())
        .spawn()
        .context("start the audio helper")
}

/// The connection ends (a newer one came): the helper sees it close and tidies up (the microphone goes),
/// or is killed after 3 seconds.
fn end_helper(mut child: Child, conn: &impl Viewer) {
    conn.end();
    let until = Instant::now() + Duration::from_secs(3);
    while Instant::now() < until {
        if let Ok(Some(_)) = child.try_wait() {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    eprintln!("[audio] helper {} did not end: killed", child.id());
    let _ = child.kill();
    let _ = child.wait();
}

// --- the helper's side (as the user) ------------------------------------------------------------------------

type Outbox = SyncSender<(u8, Vec<u8>)>;

/// `portlight-agent --audio-helper`: serves the connection on stdin/stdout until it ends.
pub fn helper_main() -> Result<()> {
    // SAFETY: the agent made fds 0 and 1 the connection; nothing else in this process uses them.
    let (input, output) = unsafe { (File::from_raw_fd(0), File::from_raw_fd(1)) };
    let (tx, rx) = sync_channel::<(u8, Vec<u8>)>(SEND_QUEUE);
    let writer = std::thread::Builder::new().name("audio-send".into()).spawn(move || send_loop(output, rx))?;
    let mut helper = Helper { out: tx, sound: None, mic: None, state: State::default(), told: false };
    let mut reader = BufReader::new(input);
    let mut payload = Vec::new();
    loop {
        match wire::read(&mut reader, &mut payload) {
            Ok(wire::CONTROL) => match serde_json::from_slice::<Wish>(&payload) {
                Ok(wish) => helper.apply(wish),
                Err(e) => eprintln!("[audio] not a wish: {e}"),
            },
            Ok(wire::MIC) => helper.mic_packet(&payload),
            Ok(_) => {}
            Err(_) => break, // the viewer left
        }
    }
    drop(helper); // the microphone goes, the default input comes back
    let _ = writer.join();
    Ok(())
}

fn send_loop(mut output: File, rx: Receiver<(u8, Vec<u8>)>) {
    for (kind, bytes) in rx {
        if wire::write(&mut output, kind, &bytes).is_err() {
            return;
        }
    }
}

struct Helper {
    out: Outbox,
    sound: Option<Sound>,
    mic: Option<Mic>,
    state: State,
    /// The app has heard how it is at least once.
    told: bool,
}

impl Helper {
    fn apply(&mut self, wish: Wish) {
        let mut state = self.state.clone();
        if wish.sound && self.sound.is_none() {
            match Sound::start(self.out.clone()) {
                Ok(s) => {
                    self.sound = Some(s);
                    state.sound = true;
                    state.sound_error = None;
                }
                Err(e) => {
                    eprintln!("[audio] no sound: {e:#}");
                    state.sound = false;
                    state.sound_error = Some(format!("No sound from this computer: {e:#}"));
                }
            }
        } else if !wish.sound && self.sound.is_some() {
            self.sound = None;
            state.sound = false;
        }
        if wish.mic && self.mic.is_none() {
            match Mic::start() {
                Ok(m) => {
                    eprintln!("[audio] microphone on: «{MIC_NAME}» is the default input");
                    self.mic = Some(m);
                    state.mic = true;
                    state.mic_error = None;
                    state.mic_name = Some(MIC_NAME.to_owned());
                }
                Err(e) => {
                    eprintln!("[audio] no microphone: {e:#}");
                    state.mic = false;
                    state.mic_error = Some(format!("The microphone could not be added on this computer: {e:#}"));
                }
            }
        } else if !wish.mic && self.mic.is_some() {
            self.mic = None;
            state.mic = false;
            state.mic_name = None;
        }
        if state != self.state || !self.told {
            self.state = state;
            self.told = true;
            if let Ok(bytes) = serde_json::to_vec(&self.state) {
                // The state matters more than a packet of sound: it waits for room.
                let _ = self.out.send((wire::CONTROL, bytes));
            }
        }
    }

    fn mic_packet(&mut self, packet: &[u8]) {
        if let Some(m) = self.mic.as_mut() {
            m.packet(packet);
        }
    }
}

/// What the computer plays, recorded and sent.
struct Sound {
    _stream: pulse::RecordStream,
    _pulse: Pulse,
}

impl Sound {
    fn start(out: Outbox) -> Result<Self> {
        let pulse = Pulse::connect()?;
        let mut encoder = Encoder::sound()?;
        let mut pending: Vec<i16> = Vec::with_capacity(encoder.frame_samples() * 4);
        let mut dropped = 0u64;
        let stream = pulse.record(pulse::DEFAULT_MONITOR, pl_audio::SOUND_CHANNELS, Duration::from_millis(20),
                                  c"Sound for Portlight", move |bytes: &[u8]| {
            pl_audio::samples_from_bytes(bytes, &mut pending);
            let frame = encoder.frame_samples();
            let mut used = 0;
            while pending.len() - used >= frame {
                if let Ok(packet) = encoder.encode(&pending[used..used + frame]) {
                    match out.try_send((wire::SOUND, packet.to_vec())) {
                        Ok(()) => {}
                        Err(TrySendError::Full(_)) => {
                            dropped += 1;
                            if dropped.is_power_of_two() {
                                eprintln!("[audio] the network is slow: {dropped} packets of sound dropped");
                            }
                        }
                        Err(TrySendError::Disconnected(_)) => {}
                    }
                }
                used += frame;
            }
            pending.drain(..used);
        })?;
        eprintln!("[audio] sound on: recording what the computer plays");
        Ok(Self { _stream: stream, _pulse: pulse })
    }
}

/// «Portlight Microphone» on this computer, fed with the app's microphone.
struct Mic {
    module: u32,
    previous: Option<String>,
    decoder: Decoder,
    buffer: Arc<Mutex<PlayBuffer>>,
    stop: Arc<AtomicBool>,
    feeder: Option<std::thread::JoinHandle<()>>,
}

impl Mic {
    fn start() -> Result<Self> {
        let runtime = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").context("no XDG_RUNTIME_DIR")?);
        let fifo = runtime.join("portlight-mic.fifo");
        let mut control = Control::connect()?;
        // One left by a helper that did not end well.
        if let Some(old) = control.source_info(MIC_SOURCE)?
            && let Some(module) = old.owner_module_index
        {
            eprintln!("[audio] an old «{MIC_NAME}» (module {module}): removed");
            let _ = control.unload_module(module);
        }
        let previous = control
            .server_info()?
            .default_source_name
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|n| n != MIC_SOURCE);
        let _ = std::fs::remove_file(&fifo);
        let args = format!(
            "source_name={MIC_SOURCE} file={} format=s16le rate={} channels=1 source_properties='device.description={} device.icon_name=audio-input-microphone'",
            fifo.display(),
            pl_audio::RATE,
            pulse::quoted(MIC_NAME)
        );
        let module = control.load_module("module-pipe-source", &args)?;
        let pipe = match std::fs::OpenOptions::new().write(true).custom_flags(libc::O_NONBLOCK).open(&fifo) {
            Ok(p) => p,
            Err(e) => {
                let _ = control.unload_module(module);
                return Err(e).with_context(|| format!("open {}", fifo.display()));
            }
        };
        if let Err(e) = control.set_default_source(MIC_SOURCE) {
            eprintln!("[audio] «{MIC_NAME}» is there, but not the default input: {e:#}");
        }
        let buffer = Arc::new(Mutex::new(PlayBuffer::new(1)));
        let stop = Arc::new(AtomicBool::new(false));
        let feeder = {
            let (buffer, stop) = (Arc::clone(&buffer), Arc::clone(&stop));
            std::thread::Builder::new().name("audio-mic".into()).spawn(move || feed(pipe, &buffer, &stop))?
        };
        Ok(Self { module, previous, decoder: Decoder::new(1)?, buffer, stop, feeder: Some(feeder) })
    }

    fn packet(&mut self, packet: &[u8]) {
        match self.decoder.decode(packet) {
            Ok(pcm) => self.buffer.lock().unwrap().push(pcm),
            Err(e) => eprintln!("[audio] a microphone packet: {e:#}"),
        }
    }
}

/// Keeps the source's pipe a little ahead: 10 ms at a time, while less than `MIC_PIPE_MS` waits in it.
/// Silence when the app's sound has not come (a recording program must not stall).
fn feed(mut pipe: File, buffer: &Mutex<PlayBuffer>, stop: &AtomicBool) {
    let piece = pl_audio::samples_for_ms(10, 1);
    let mut pcm = vec![0i16; piece];
    let mut bytes = vec![0u8; piece * 2];
    let most = pl_audio::bytes_for_ms(MIC_PIPE_MS, 1) as libc::c_int;
    while !stop.load(Ordering::Relaxed) {
        let mut waiting: libc::c_int = 0;
        // SAFETY: FIONREAD writes one int, the bytes waiting in the pipe.
        let asked = unsafe { libc::ioctl(pipe.as_raw_fd(), libc::FIONREAD, &mut waiting) };
        if asked == 0 && waiting < most {
            buffer.lock().unwrap().fill(&mut pcm);
            pl_audio::bytes_from_samples(&pcm, &mut bytes);
            // Non-blocking: a full pipe (nobody reads it) drops this piece.
            let _ = pipe.write(&bytes);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

impl Drop for Mic {
    fn drop(&mut self) {
        eprintln!("[audio] microphone off: «{MIC_NAME}» goes");
        self.stop.store(true, Ordering::Relaxed);
        if let Some(f) = self.feeder.take() {
            let _ = f.join();
        }
        match Control::connect() {
            Ok(mut c) => {
                if let Err(e) = c.unload_module(self.module) {
                    eprintln!("[audio] remove «{MIC_NAME}»: {e:#}");
                }
                if let Some(p) = &self.previous
                    && let Err(e) = c.set_default_source(p)
                {
                    eprintln!("[audio] the default input back to {p}: {e:#}");
                }
            }
            Err(e) => eprintln!("[audio] remove «{MIC_NAME}»: {e:#}"),
        }
    }
}
