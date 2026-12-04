//! The computer's sound to the app (20/11/2026), from the service itself: WASAPI loopback of the default
//! output works as SYSTEM in session 0, and hears what the signed-in user plays (measured 20/11 on VM 300).
//! A computer with no sound output (a virtual machine without an audio device) has nothing to hear: the app
//! is told so.
//!
//! No microphone to Windows: it would need a sound driver of our own, signed by Microsoft (a paid
//! certificate). His decision, 20/11/2026: «Χωρίς μικρόφωνο». The app is told so.
//!
//! The service listens on 127.0.0.1 and takes only its own tailnet forwarder, as for the work port. The
//! newest connection wins.

use std::io::BufReader;
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Result;
use pl_audio::codec::Encoder;
use pl_audio::device::{self, Running};
use pl_audio::wire::{self, State, Wish};

/// Packets waiting for the network; past it the newest sound is dropped (it would come late anyway).
const SEND_QUEUE: usize = 25;
const NO_MIC: &str = "Portlight has no microphone for Windows computers.";

type Outbox = SyncSender<(u8, Vec<u8>)>;

/// Listen on 127.0.0.1 (a port of its own); only this process may connect (its tailnet forwarder).
pub fn start() -> Result<u16> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    let me = std::process::id();
    std::thread::Builder::new().name("audio".into()).spawn(move || {
        let mut current: Option<TcpStream> = None;
        for conn in listener.incoming().flatten() {
            let Ok(peer) = conn.peer_addr() else { continue };
            if super::session::owner_pid(peer, port) != Some(me) {
                eprintln!("[audio] refused {peer}: not this agent's tailnet forwarder");
                continue;
            }
            if let Some(old) = current.take() {
                let _ = old.shutdown(std::net::Shutdown::Both);
            }
            current = conn.try_clone().ok();
            let _ = std::thread::Builder::new().name("audio-viewer".into()).spawn(move || serve(conn));
        }
    })?;
    eprintln!("[audio] the computer's sound on 127.0.0.1:{port}");
    Ok(port)
}

fn serve(conn: TcpStream) {
    let _ = conn.set_nodelay(true);
    let Ok(output) = conn.try_clone() else { return };
    let (tx, rx) = sync_channel::<(u8, Vec<u8>)>(SEND_QUEUE);
    let writer = std::thread::spawn(move || send_loop(output, rx));
    let sound: Arc<Mutex<Option<Running>>> = Arc::new(Mutex::new(None));
    let wanted = Arc::new(AtomicBool::new(false));
    let alive = Arc::new(AtomicBool::new(true));
    // No microphone, and the app knows it from the first word (it then never opens its own).
    let state = Arc::new(Mutex::new(State { no_mic: true, mic_error: Some(NO_MIC.to_owned()), ..State::default() }));
    // A broken loopback (the default output changed, a device went away) is started again.
    let watchdog = {
        let (sound, wanted, alive, state, tx) = (Arc::clone(&sound), Arc::clone(&wanted), Arc::clone(&alive), Arc::clone(&state), tx.clone());
        std::thread::spawn(move || {
            while alive.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_secs(1));
                let (running, broken) = {
                    let s = sound.lock().unwrap();
                    (s.is_some(), s.as_ref().is_some_and(|r| r.failed.load(Ordering::Relaxed)))
                };
                let missing = !running && state.lock().unwrap().sound_error.is_some();
                if wanted.load(Ordering::Relaxed) && (broken || missing) {
                    *sound.lock().unwrap() = None;
                    start_sound(&sound, &state, &tx, false);
                }
            }
        })
    };
    let mut reader = BufReader::new(conn);
    let mut payload = Vec::new();
    while let Ok(kind) = wire::read(&mut reader, &mut payload) {
        if kind != wire::CONTROL {
            continue; // microphone packets: none are asked for
        }
        let Ok(wish) = serde_json::from_slice::<Wish>(&payload) else { continue };
        wanted.store(wish.sound, Ordering::Relaxed);
        {
            let mut st = state.lock().unwrap();
            st.mic = false;
        }
        let running = sound.lock().unwrap().is_some();
        if wish.sound && !running {
            start_sound(&sound, &state, &tx, true);
        } else if !wish.sound {
            *sound.lock().unwrap() = None;
            let mut st = state.lock().unwrap();
            st.sound = false;
            st.sound_error = None;
        }
        tell(&state, &tx);
    }
    alive.store(false, Ordering::Relaxed);
    *sound.lock().unwrap() = None;
    let _ = watchdog.join();
    drop(tx);
    let _ = writer.join();
}

/// Start the loopback; `quiet_until_told`: the caller tells the app (else this does, on a change). Locks are
/// taken one at a time (never `state` while holding `sound`, or the other way).
fn start_sound(sound: &Mutex<Option<Running>>, state: &Mutex<State>, tx: &Outbox, quiet_until_told: bool) {
    let result = Encoder::sound().and_then(|encoder| loopback(encoder, tx.clone()));
    let before = state.lock().unwrap().clone();
    let mut after = before.clone();
    match result {
        Ok(r) => {
            eprintln!("[audio] sound on: what {} plays", r.name);
            *sound.lock().unwrap() = Some(r);
            after.sound = true;
            after.sound_error = None;
        }
        Err(e) => {
            if before.sound_error.is_none() {
                eprintln!("[audio] no sound: {e:#}");
            }
            after.sound = false;
            after.sound_error = Some(format!("No sound from this computer: {e:#}"));
        }
    }
    let changed = after != before;
    {
        let mut st = state.lock().unwrap();
        st.sound = after.sound;
        st.sound_error = after.sound_error;
    }
    if changed && !quiet_until_told {
        tell(state, tx);
    }
}

fn loopback(mut encoder: Encoder, tx: Outbox) -> Result<Running> {
    let mut pending: Vec<i16> = Vec::with_capacity(encoder.frame_samples() * 4);
    let mut dropped = 0u64;
    device::loopback(pl_audio::SOUND_CHANNELS, move |pcm: &[i16]| {
        pending.extend_from_slice(pcm);
        let frame = encoder.frame_samples();
        let mut used = 0;
        while pending.len() - used >= frame {
            if let Ok(packet) = encoder.encode(&pending[used..used + frame]) {
                if let Err(TrySendError::Full(_)) = tx.try_send((wire::SOUND, packet.to_vec())) {
                    dropped += 1;
                    if dropped.is_power_of_two() {
                        eprintln!("[audio] the network is slow: {dropped} packets of sound dropped");
                    }
                }
            }
            used += frame;
        }
        pending.drain(..used);
    })
}

fn tell(state: &Mutex<State>, tx: &Outbox) {
    if let Ok(bytes) = serde_json::to_vec(&*state.lock().unwrap()) {
        let _ = tx.send((wire::CONTROL, bytes));
    }
}

fn send_loop(mut output: TcpStream, rx: Receiver<(u8, Vec<u8>)>) {
    for (kind, bytes) in rx {
        if wire::write(&mut output, kind, &bytes).is_err() {
            return;
        }
    }
}
