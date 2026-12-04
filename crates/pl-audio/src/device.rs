//! Windows and Android: the sound card through cpal (WASAPI, AAudio). The card says its own rate, channels
//! and kind of samples; here they become 48 kHz 16-bit, and back.
//!
//! Each stream lives on a thread of its own (a cpal stream may not move between threads on every system);
//! dropping the `Running` ends it.

/// A line for the app's log: like `eprintln!`, but a failed write (an output nobody reads) is let go, never a
/// panic (03/12/2026: a panicking print stopped a connection without a word).
macro_rules! say {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stderr(), $($arg)*);
    }};
}

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;

use anyhow::{Context as _, Result, anyhow, bail};
use cpal::traits::{DeviceTrait as _, HostTrait as _, StreamTrait as _};
use cpal::{ErrorKind, FromSample, SampleFormat, SizedSample, StreamConfig};

use crate::RATE;
use crate::resample::{Resampler, channels as map_channels, to_f32, to_i16};

/// A stream that runs until this is dropped.
pub struct Running {
    stop: Option<mpsc::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
    /// The device's name.
    pub name: String,
    /// The stream broke (the device went away, the default changed): start a new one.
    pub failed: Arc<AtomicBool>,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.stop.take();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn run(what: &'static str, build: impl FnOnce(Arc<AtomicBool>) -> Result<(cpal::Stream, String)> + Send + 'static)
       -> Result<Running> {
    let failed = Arc::new(AtomicBool::new(false));
    let broke = Arc::clone(&failed);
    let (stop_tx, stop_rx) = mpsc::channel::<()>();
    let (ready_tx, ready_rx) = mpsc::channel::<Result<String>>();
    let thread = std::thread::Builder::new()
        .name(format!("audio-{what}"))
        .spawn(move || match build(broke) {
            Ok((stream, name)) => {
                if let Err(e) = stream.play() {
                    let _ = ready_tx.send(Err(anyhow!("start {what}: {e}")));
                    return;
                }
                let _ = ready_tx.send(Ok(name));
                let _ = stop_rx.recv();
                drop(stream);
            }
            Err(e) => {
                let _ = ready_tx.send(Err(e));
            }
        })?;
    let name = ready_rx.recv().map_err(|_| anyhow!("{what}: the stream's thread ended"))??;
    Ok(Running { stop: Some(stop_tx), thread: Some(thread), name, failed })
}

/// What a stream does with cpal's errors. Only those that end the stream mark it broken (to be started
/// again). A glitch (xrun) or a rerouting it followed by itself does not: WASAPI loopback reports an xrun
/// on its first buffer, so treating that as broken started the stream again every second, with a gap each
/// time (measured 20/11/2026 on VM 300).
fn on_error(what: &'static str, failed: Arc<AtomicBool>) -> impl FnMut(cpal::Error) + Send + 'static {
    let mut glitches = 0u64;
    move |e| match e.kind() {
        ErrorKind::Xrun => {
            glitches += 1;
            if glitches.is_power_of_two() {
                say!("[audio] {what}: {glitches} glitch(es) so far");
            }
        }
        ErrorKind::DeviceChanged | ErrorKind::RealtimeDenied => say!("[audio] {what}: {e}"),
        _ => {
            say!("[audio] {what}: {e} (starting it again)");
            failed.store(true, Ordering::Relaxed);
        }
    }
}

/// `PORTLIGHT_LOG_SOUND=1` (tests): once a second, how the sound card asked for sound.
pub fn log_sound() -> bool {
    std::env::var_os("PORTLIGHT_LOG_SOUND").is_some()
}

/// The sound card's calls for more, counted for `PORTLIGHT_LOG_SOUND`.
struct CardTiming {
    since: std::time::Instant,
    last: Option<std::time::Instant>,
    calls: u32,
    least: usize,
    most: usize,
    longest: std::time::Duration,
}

impl CardTiming {
    fn new() -> Self {
        Self { since: std::time::Instant::now(), last: None, calls: 0, least: usize::MAX, most: 0, longest: Default::default() }
    }

    fn tick(&mut self, frames: usize) {
        let now = std::time::Instant::now();
        if let Some(last) = self.last {
            self.longest = self.longest.max(now - last);
        }
        self.last = Some(now);
        self.calls += 1;
        self.least = self.least.min(frames);
        self.most = self.most.max(frames);
        if now - self.since >= std::time::Duration::from_secs(1) {
            say!("[sound] card: {} calls, {}-{} frames each, longest wait between calls {:.1} ms", self.calls,
                      self.least, self.most, self.longest.as_secs_f64() * 1000.0);
            *self = Self { last: Some(now), ..Self::new() };
        }
    }
}

fn device_name(d: &cpal::Device) -> String {
    d.description().map(|d| d.to_string()).unwrap_or_else(|_| "the sound card".to_owned())
}

/// Windows: the sound card's ring for what we play, in milliseconds. cpal's default asks WASAPI for the
/// smallest one (about one 10 ms period): whenever the sound thread is late, Windows plays silence in its
/// place, and the sound keeps it as a delay. Measured 20/11/2026 on VM 300: 8 ms of silence about once a
/// second without the audio priority (Cargo.toml, cpal "realtime"); with it, clean with either ring. The
/// 40 ms are the margin for busy computers (about 30 ms more delay). `PORTLIGHT_SOUND_RING_MS` changes it
/// (tests; 0 = cpal's).
#[cfg(windows)]
const RING_MS: u32 = 40;

/// Play 48 kHz 16-bit sound with `channels`: `fill` is asked for more and must always fill it all (silence
/// when it has nothing).
pub fn play(channels: usize, fill: impl FnMut(&mut [i16]) + Send + 'static) -> Result<Running> {
    run("play", move |failed| {
        let device = cpal::default_host().default_output_device().context("no sound output on this device")?;
        let config = device.default_output_config().context("the sound output's settings")?;
        let name = device_name(&device);
        let format = config.sample_format();
        #[allow(unused_mut)]
        let mut config = config.config();
        #[cfg(windows)]
        {
            let ms = std::env::var("PORTLIGHT_SOUND_RING_MS").ok().and_then(|v| v.parse::<u32>().ok()).unwrap_or(RING_MS);
            if ms > 0 {
                config.buffer_size = cpal::BufferSize::Fixed(config.sample_rate * ms / 1000);
            }
            if log_sound() {
                say!("[sound] {name}: {} Hz, {} channels, {format:?}, ring {:?}", config.sample_rate, config.channels,
                          config.buffer_size);
            }
        }
        let stream = match format {
            SampleFormat::F32 => output::<f32>(&device, config, channels, fill, failed)?,
            SampleFormat::I16 => output::<i16>(&device, config, channels, fill, failed)?,
            SampleFormat::I32 => output::<i32>(&device, config, channels, fill, failed)?,
            other => bail!("{name}: samples of {other:?}"),
        };
        Ok((stream, name))
    })
}

fn output<T>(device: &cpal::Device, config: StreamConfig, channels: usize, mut fill: impl FnMut(&mut [i16]) + Send + 'static,
             failed: Arc<AtomicBool>) -> Result<cpal::Stream>
where
    T: SizedSample + FromSample<f32>,
{
    let dev_ch = usize::from(config.channels);
    let mut resampler = Resampler::new(RATE, config.sample_rate, dev_ch);
    // 10 ms at a time from `fill`, made the card's, waiting here until the card takes it.
    let piece = (RATE / 100) as usize * channels;
    let mut pcm = vec![0i16; piece];
    let (mut as_f32, mut mapped, mut resampled) = (Vec::new(), Vec::new(), Vec::new());
    let mut ready: VecDeque<f32> = VecDeque::new();
    let mut timing = log_sound().then(CardTiming::new);
    let stream = device.build_output_stream::<T, _, _>(
        config,
        move |data: &mut [T], _| {
            if let Some(t) = timing.as_mut() {
                t.tick(data.len() / dev_ch);
            }
            while ready.len() < data.len() {
                fill(&mut pcm);
                as_f32.clear();
                as_f32.extend(pcm.iter().map(|&s| to_f32(s)));
                mapped.clear();
                map_channels(&as_f32, channels, dev_ch, &mut mapped);
                resampled.clear();
                resampler.process(&mapped, &mut resampled);
                ready.extend(&resampled);
            }
            let n = data.len();
            for (d, s) in data.iter_mut().zip(ready.drain(..n)) {
                *d = T::from_sample(s);
            }
        },
        on_error("sound output", failed),
        None,
    ).map_err(|e| anyhow!("open the sound output: {e}"))?;
    Ok(stream)
}

/// Record the default microphone as 48 kHz 16-bit with `channels`; `on_sound` gets each piece.
pub fn record(channels: usize, on_sound: impl FnMut(&[i16]) + Send + 'static) -> Result<Running> {
    run("record", move |failed| {
        let device = cpal::default_host().default_input_device().context("no microphone on this device")?;
        let config = device.default_input_config().context("the microphone's settings")?;
        let name = device_name(&device);
        Ok((input_stream(&device, config, channels, on_sound, &name, failed)?, name))
    })
}

/// What this computer plays (WASAPI loopback of the default output), as 48 kHz 16-bit with `channels`.
/// Nothing comes while nothing plays.
#[cfg(windows)]
pub fn loopback(channels: usize, on_sound: impl FnMut(&[i16]) + Send + 'static) -> Result<Running> {
    run("loopback", move |failed| {
        let device = cpal::default_host()
            .default_output_device()
            .context("this computer has no sound output (a virtual machine needs an audio device)")?;
        let config = device.default_output_config().context("the sound output's settings")?;
        let name = device_name(&device);
        // An input stream on an output device: cpal opens it in loopback.
        Ok((input_stream(&device, config, channels, on_sound, &name, failed)?, name))
    })
}

fn input_stream(device: &cpal::Device, config: cpal::SupportedStreamConfig, channels: usize,
                on_sound: impl FnMut(&[i16]) + Send + 'static, name: &str, failed: Arc<AtomicBool>) -> Result<cpal::Stream> {
    let format = config.sample_format();
    let config = config.config();
    match format {
        SampleFormat::F32 => input::<f32>(device, config, channels, on_sound, failed),
        SampleFormat::I16 => input::<i16>(device, config, channels, on_sound, failed),
        SampleFormat::I32 => input::<i32>(device, config, channels, on_sound, failed),
        other => bail!("{name}: samples of {other:?}"),
    }
}

fn input<T>(device: &cpal::Device, config: StreamConfig, channels: usize, mut on_sound: impl FnMut(&[i16]) + Send + 'static,
            failed: Arc<AtomicBool>) -> Result<cpal::Stream>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let dev_ch = usize::from(config.channels);
    let mut resampler = Resampler::new(config.sample_rate, RATE, channels);
    let (mut as_f32, mut mapped, mut resampled, mut pcm) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let stream = device.build_input_stream::<T, _, _>(
        config,
        move |data: &[T], _| {
            as_f32.clear();
            as_f32.extend(data.iter().map(|&s| s.to_sample::<f32>()));
            mapped.clear();
            map_channels(&as_f32, dev_ch, channels, &mut mapped);
            resampled.clear();
            resampler.process(&mapped, &mut resampled);
            pcm.clear();
            pcm.extend(resampled.iter().map(|&s| to_i16(s)));
            if !pcm.is_empty() {
                on_sound(&pcm);
            }
        },
        on_error("sound input", failed),
        None,
    ).map_err(|e| anyhow!("open the sound input: {e}"))?;
    Ok(stream)
}
