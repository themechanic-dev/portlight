//! TESTS ONLY: the app's side of the sound, without a sound card. Connects to an agent's audio port, asks for
//! the computer's sound and writes it to a WAV file (nothing is played here, nothing is heard), and with
//! `--mic-tone` sends a tone as the microphone. Prints what it measures every second.
//!
//!   pl-audio-probe --tcp ADDRESS:PORT | --tailnet HOST [--tsnet-lib FILE] [--state-dir DIR] [--hostname NAME]
//!                  [--seconds N] [--wav FILE] [--mic-tone HZ] [--mic-after S] [--persistent 1]
//!   (--persistent 1: the state dir is a real device's, e.g. the app's, with its own --hostname)

use std::io::{BufReader, Read, Write};
use std::path::PathBuf;
use std::sync::mpsc::sync_channel;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};
use pl_audio::codec::{Decoder, Encoder};
use pl_audio::wire::{self, State, Wish};

struct Args {
    tcp: Option<String>,
    tailnet: Option<String>,
    tsnet_lib: PathBuf,
    state_dir: PathBuf,
    hostname: String,
    seconds: u64,
    wav: Option<PathBuf>,
    mic_tone: Option<f64>,
    mic_after: u64,
    /// The state is the app's own device (not a temporary one).
    persistent: bool,
}

fn parse() -> Result<Args> {
    let mut a = Args {
        tcp: None,
        tailnet: None,
        tsnet_lib: PathBuf::from("libpltsnet.so"),
        state_dir: PathBuf::from("pl-view-state"),
        hostname: "portlight-audio-test".into(),
        seconds: 10,
        wav: None,
        mic_tone: None,
        mic_after: 0,
        persistent: false,
    };
    let mut it = std::env::args().skip(1);
    while let Some(k) = it.next() {
        let v = it.next().with_context(|| format!("missing value for {k}"))?;
        match k.as_str() {
            "--tcp" => a.tcp = Some(v),
            "--tailnet" => a.tailnet = Some(v),
            "--tsnet-lib" => a.tsnet_lib = v.into(),
            "--state-dir" => a.state_dir = v.into(),
            "--hostname" => a.hostname = v,
            "--seconds" => a.seconds = v.parse()?,
            "--wav" => a.wav = Some(v.into()),
            "--mic-tone" => a.mic_tone = Some(v.parse()?),
            "--mic-after" => a.mic_after = v.parse()?,
            "--persistent" => a.persistent = v == "1",
            _ => bail!("unknown option {k}"),
        }
    }
    if a.tcp.is_none() && a.tailnet.is_none() {
        bail!("--tcp or --tailnet");
    }
    Ok(a)
}

type Conn = (Box<dyn Read + Send>, Box<dyn Write + Send>);

fn connect(a: &Args) -> Result<Conn> {
    if let Some(addr) = &a.tcp {
        let s = std::net::TcpStream::connect(addr).with_context(|| format!("connect {addr}"))?;
        s.set_nodelay(true)?;
        return Ok((Box::new(s.try_clone()?), Box::new(s)));
    }
    let host = a.tailnet.as_deref().unwrap_or_default();
    let tn = pl_tailnet::Tailnet::load(&a.tsnet_lib)?;
    std::fs::create_dir_all(&a.state_dir)?;
    tn.start(&a.hostname, &a.state_dir, !a.persistent)?;
    let started = Instant::now();
    loop {
        let st = tn.status()?;
        match st["state"].as_str().unwrap_or("") {
            "Running" => break,
            "NeedsLogin" => bail!("this tailnet state needs a sign-in (use the app's)"),
            "StartFailed" => bail!("tailnet: {}", st["error"]),
            _ => {}
        }
        if started.elapsed() > Duration::from_secs(60) {
            bail!("not in the tailnet after a minute");
        }
        std::thread::sleep(Duration::from_millis(300));
    }
    let remote = format!("{host}:{}", pl_proto::AGENT_AUDIO_PORT);
    #[cfg(unix)]
    {
        let fd = tn.dial_within(&remote, Duration::from_secs(10)).with_context(|| format!("reach {remote}"))?;
        let s = std::os::unix::net::UnixStream::from(fd);
        // The library stays loaded for the whole run (the connection lives in it).
        std::mem::forget(tn);
        Ok((Box::new(s.try_clone()?), Box::new(s)))
    }
    #[cfg(not(unix))]
    {
        let s = tn.dial_within(&remote, Duration::from_secs(10)).with_context(|| format!("reach {remote}"))?;
        std::mem::forget(tn);
        Ok((Box::new(s.try_clone()?), Box::new(s)))
    }
}

fn wav_header(samples: u32) -> Vec<u8> {
    let (ch, rate, bits) = (2u16, pl_audio::RATE, 16u16);
    let data = samples * 2;
    let mut h = Vec::with_capacity(44);
    h.extend_from_slice(b"RIFF");
    h.extend_from_slice(&(36 + data).to_le_bytes());
    h.extend_from_slice(b"WAVEfmt ");
    h.extend_from_slice(&16u32.to_le_bytes());
    h.extend_from_slice(&1u16.to_le_bytes());
    h.extend_from_slice(&ch.to_le_bytes());
    h.extend_from_slice(&rate.to_le_bytes());
    h.extend_from_slice(&(rate * u32::from(ch) * 2).to_le_bytes());
    h.extend_from_slice(&(ch * 2).to_le_bytes());
    h.extend_from_slice(&bits.to_le_bytes());
    h.extend_from_slice(b"data");
    h.extend_from_slice(&data.to_le_bytes());
    h
}

fn main() -> Result<()> {
    let a = parse()?;
    let t0 = Instant::now();
    let (reader, mut writer) = connect(&a)?;
    eprintln!("[probe] connected in {} ms", t0.elapsed().as_millis());
    let (tx, rx) = sync_channel::<(u8, Vec<u8>)>(50);
    let sender = std::thread::spawn(move || {
        for (k, b) in rx {
            if wire::write(&mut writer, k, &b).is_err() {
                return;
            }
        }
    });
    let wish = |mic: bool| serde_json::to_vec(&Wish { sound: true, mic }).unwrap();
    tx.send((wire::CONTROL, wish(a.mic_tone.is_some() && a.mic_after == 0)))?;

    // The microphone: a tone, at the pace of real time, 20 ms a packet.
    if let Some(hz) = a.mic_tone {
        let tx = tx.clone();
        let (seconds, after) = (a.seconds, a.mic_after);
        std::thread::spawn(move || {
            if after > 0 {
                std::thread::sleep(Duration::from_secs(after));
                let _ = tx.send((wire::CONTROL, serde_json::to_vec(&Wish { sound: true, mic: true }).unwrap()));
            }
            let mut enc = Encoder::mic().expect("encoder");
            let start = Instant::now();
            let mut n: u64 = 0;
            while start.elapsed() < Duration::from_secs(seconds.saturating_sub(after)) {
                let pcm: Vec<i16> = (0..pl_audio::FRAME)
                    .map(|i| {
                        let t = (n as f64 * pl_audio::FRAME as f64 + i as f64) / f64::from(pl_audio::RATE);
                        ((t * hz * 2.0 * std::f64::consts::PI).sin() * 8000.0) as i16
                    })
                    .collect();
                let packet = enc.encode(&pcm).expect("encode").to_vec();
                let _ = tx.try_send((wire::MIC, packet));
                n += 1;
                let next = start + Duration::from_millis(n * 20);
                if let Some(wait) = next.checked_duration_since(Instant::now()) {
                    std::thread::sleep(wait);
                }
            }
        });
    }

    let mut reader = BufReader::new(reader);
    let mut payload = Vec::new();
    let mut dec = Decoder::new(2)?;
    let mut all: Vec<i16> = Vec::new();
    let (mut packets, mut bytes, mut sec_samples) = (0u64, 0u64, Vec::<i16>::new());
    let mut tick = Instant::now();
    let end = Instant::now() + Duration::from_secs(a.seconds);
    // Reads block: a reader thread hands messages over.
    let (mtx, mrx) = std::sync::mpsc::channel::<(u8, Vec<u8>)>();
    std::thread::spawn(move || {
        while let Ok(k) = wire::read(&mut reader, &mut payload) {
            if mtx.send((k, payload.clone())).is_err() {
                return;
            }
        }
    });
    while Instant::now() < end {
        match mrx.recv_timeout(Duration::from_millis(100)) {
            Ok((wire::CONTROL, b)) => {
                let st: State = serde_json::from_slice(&b).unwrap_or_default();
                eprintln!("[probe] {:.1}s state {}", t0.elapsed().as_secs_f64(), serde_json::to_string(&st)?);
            }
            Ok((wire::SOUND, b)) => {
                packets += 1;
                bytes += b.len() as u64;
                let pcm = dec.decode(&b)?;
                sec_samples.extend_from_slice(pcm);
                all.extend_from_slice(pcm);
            }
            Ok(_) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(_) => {
                eprintln!("[probe] the agent closed the connection");
                break;
            }
        }
        if tick.elapsed() >= Duration::from_secs(1) {
            let rms = if sec_samples.is_empty() {
                0.0
            } else {
                (sec_samples.iter().map(|&s| f64::from(s).powi(2)).sum::<f64>() / sec_samples.len() as f64).sqrt()
            };
            // The tone's pitch from the left channel's zero crossings.
            let left: Vec<i16> = sec_samples.iter().step_by(2).copied().collect();
            let crossings = left.windows(2).filter(|w| (w[0] < 0) != (w[1] < 0)).count();
            let secs = left.len() as f64 / f64::from(pl_audio::RATE);
            let hz = if secs > 0.0 { crossings as f64 / 2.0 / secs } else { 0.0 };
            eprintln!("[probe] {:.0}s: {packets} packets, {:.0} kbit/s, {:.2} s of sound, rms {rms:.0}, ~{hz:.0} Hz",
                      t0.elapsed().as_secs_f64(), bytes as f64 * 8.0 / 1000.0, secs);
            packets = 0;
            bytes = 0;
            sec_samples.clear();
            tick = Instant::now();
        }
    }
    drop(tx);
    if let Some(path) = &a.wav {
        let mut f = std::fs::File::create(path)?;
        f.write_all(&wav_header(all.len() as u32))?;
        let mut b = vec![0u8; all.len() * 2];
        pl_audio::bytes_from_samples(&all, &mut b);
        f.write_all(&b)?;
        eprintln!("[probe] {} s of sound in {}", all.len() / 2 / pl_audio::RATE as usize, path.display());
    }
    let _ = sender;
    Ok(())
}
