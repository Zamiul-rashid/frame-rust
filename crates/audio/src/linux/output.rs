//! Scene sound output that survives a sound server restart: rodio/`cpal` ALSA streams on the
//! default PCM (`pipewire-alsa` or `alsa-plugins` PulseAudio), reopened by a supervisor thread.
//!
//! The players of a scene are connected to a [`Mixer`] that is not tied to any device, so their
//! position, volume and pause state outlive a stream. The thread owns the device stream, which
//! only pulls from that mixer. A restarted `pipewire` does not make `pipewire-alsa` report an
//! error, it just stops asking for samples, so besides `cpal`'s error callback the thread checks
//! that samples are still being pulled.

use std::io;
use std::num::NonZero;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use rodio::cpal::ErrorKind;
use rodio::mixer::{Mixer, MixerSource};
use rodio::{ChannelCount, SampleRate, Source};

use super::Signal;

const CHANNELS: ChannelCount = NonZero::new(2).unwrap();
const SAMPLE_RATE: SampleRate = NonZero::new(48_000).unwrap();
/// Samples taken from the mixer per lock (256 stereo frames, about 5 ms).
const CHUNK: usize = 512;
/// How often the thread looks at the stream.
const TICK: Duration = Duration::from_millis(100);
/// A stream that pulls nothing for this long is dead.
const STALL: Duration = Duration::from_millis(1500);
const MIN_BACKOFF: Duration = Duration::from_millis(500);
const MAX_BACKOFF: Duration = Duration::from_secs(3);
/// A stream that lived this long resets the backoff.
const HEALTHY: Duration = Duration::from_secs(5);
/// How long dropping the sink waits for a thread that is busy inside ALSA.
const STOP_WAIT: Duration = Duration::from_millis(500);

/// Stand-in for `rodio::DeviceSinkBuilder` in [`crate::sound`].
pub(crate) struct DeviceSinkBuilder;

impl DeviceSinkBuilder {
    /// Starts the output thread. Succeeds without a sound server: the thread keeps trying.
    pub(crate) fn open_default_sink() -> io::Result<MixerDeviceSink> {
        let (mixer, source) = rodio::mixer::mixer(CHANNELS, SAMPLE_RATE);
        let source = Arc::new(Mutex::new(source));
        let signal = Arc::new(Signal::default());
        let thread = {
            let signal = Arc::clone(&signal);
            thread::Builder::new()
                .name("frame-sound-output".into())
                .spawn(move || supervise(&signal, &source))?
        };
        Ok(MixerDeviceSink {
            mixer,
            signal,
            thread: Some(thread),
        })
    }
}

/// Stand-in for `rodio::MixerDeviceSink`: a mixer played on the default output, when there is one.
pub(crate) struct MixerDeviceSink {
    mixer: Mixer,
    signal: Arc<Signal>,
    thread: Option<JoinHandle<()>>,
}

impl MixerDeviceSink {
    /// The mixer that players connect to.
    pub(crate) const fn mixer(&self) -> &Mixer {
        &self.mixer
    }

    /// Nothing to do: the device streams never log on drop.
    pub(crate) const fn log_on_drop(&mut self, _enabled: bool) {}
}

impl Drop for MixerDeviceSink {
    fn drop(&mut self) {
        self.signal.request_stop();
        let Some(thread) = self.thread.take() else {
            return;
        };
        let deadline = Instant::now() + STOP_WAIT;
        while !thread.is_finished() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        // A thread still stuck in a hung server is left behind rather than blocking the caller.
        if thread.is_finished() {
            let _ = thread.join();
        }
    }
}

/// The endless source one device stream plays: whatever the scene mixer produces, else silence.
struct Feed {
    source: Arc<Mutex<MixerSource>>,
    /// Chunks handed out, the sign of life of the stream.
    pulled: Arc<AtomicU64>,
    chunk: [f32; CHUNK],
    next: usize,
}

impl Feed {
    fn new(source: Arc<Mutex<MixerSource>>, pulled: Arc<AtomicU64>) -> Self {
        Self {
            source,
            pulled,
            chunk: [0.0; CHUNK],
            next: CHUNK,
        }
    }
}

/// Fills `chunk` from the scene mixer.
fn fill(source: &Mutex<MixerSource>, chunk: &mut [f32]) {
    let mut source = source.lock().unwrap_or_else(PoisonError::into_inner);
    // An empty mixer yields `None` until a player appends again.
    chunk.fill_with(|| source.next().unwrap_or(0.0));
}

impl Iterator for Feed {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        if self.next == CHUNK {
            fill(&self.source, &mut self.chunk);
            self.pulled.fetch_add(1, Ordering::Relaxed);
            self.next = 0;
        }
        let sample = self.chunk[self.next];
        self.next += 1;
        Some(sample)
    }
}

impl Source for Feed {
    fn current_span_len(&self) -> Option<usize> {
        None
    }

    fn channels(&self) -> ChannelCount {
        CHANNELS
    }

    fn sample_rate(&self) -> SampleRate {
        SAMPLE_RATE
    }

    fn total_duration(&self) -> Option<Duration> {
        None
    }
}

/// Whether opening the default PCM cannot hang: `libpipewire`, which `pipewire-alsa` uses, can
/// deadlock while giving up on a server that is not there, so where PipeWire is installed its
/// socket has to accept a connection first.
fn safe_to_open() -> bool {
    let env = |name| std::env::var_os(name).filter(|v| !v.is_empty());
    let installed = env("PATH")
        .is_some_and(|path| std::env::split_paths(&path).any(|d| d.join("pipewire").is_file()));
    if !installed {
        return true;
    }
    let dir = env("PIPEWIRE_RUNTIME_DIR").or_else(|| env("XDG_RUNTIME_DIR"));
    let remote = env("PIPEWIRE_REMOTE").unwrap_or_else(|| "pipewire-0".into());
    // `join` keeps an absolute remote as it is.
    let socket = dir.map_or_else(|| PathBuf::from(&remote), |d| Path::new(&d).join(&remote));
    UnixStream::connect(socket).is_ok()
}

/// Opens the default PCM only: probing other devices while the server is down could grab the
/// hardware itself.
fn open(failed: &Arc<AtomicBool>) -> Result<rodio::MixerDeviceSink, rodio::DeviceSinkError> {
    let failed = Arc::clone(failed);
    let mut sink = rodio::DeviceSinkBuilder::from_default_device()?
        .with_error_callback(move |error| {
            if matches!(
                error.kind(),
                ErrorKind::DeviceNotAvailable | ErrorKind::StreamInvalidated
            ) {
                failed.store(true, Ordering::Release);
            }
            tracing::debug!(%error, "scene sound stream error");
        })
        .open_sink_or_fallback()?;
    sink.log_on_drop(false);
    Ok(sink)
}

fn supervise(signal: &Signal, source: &Arc<Mutex<MixerSource>>) {
    let mut backoff = MIN_BACKOFF;
    let mut lost = false;
    while !signal.stopped() {
        let failed = Arc::new(AtomicBool::new(false));
        let attempt = if safe_to_open() {
            open(&failed).map_err(|e| e.to_string())
        } else {
            Err("PipeWire is not running".to_owned())
        };
        match attempt {
            Ok(sink) => {
                let pulled = Arc::new(AtomicU64::new(0));
                sink.mixer()
                    .add(Feed::new(Arc::clone(source), Arc::clone(&pulled)));
                let opened = Instant::now();
                let (mut seen, mut alive) = (0, opened);
                while !signal.stopped() && !failed.load(Ordering::Acquire) {
                    signal.wait(TICK);
                    let now = pulled.load(Ordering::Relaxed);
                    if now != seen {
                        if lost {
                            tracing::info!("scene sound output restored");
                            lost = false;
                        }
                        (seen, alive) = (now, Instant::now());
                    } else if alive.elapsed() > STALL {
                        break;
                    }
                }
                if signal.stopped() {
                    return;
                }
                if opened.elapsed() > HEALTHY {
                    backoff = MIN_BACKOFF;
                }
                if !lost {
                    tracing::warn!("scene sound output lost; reopening");
                    lost = true;
                }
            }
            Err(error) => {
                if lost {
                    tracing::debug!(%error, "scene sound output still unavailable");
                } else {
                    tracing::warn!(%error, "no audio output for scene sound; retrying");
                    lost = true;
                }
            }
        }
        discard(signal, source, backoff);
        backoff = (backoff * 2).min(MAX_BACKOFF);
    }
}

/// Plays into nothing for `duration`, in real time, as a muted device would: layers keep their
/// place and triggered effects do not pile up until the output is back.
fn discard(signal: &Signal, source: &Mutex<MixerSource>, duration: Duration) {
    let mut chunk = [0.0; CHUNK];
    let chunks_per_tick =
        SAMPLE_RATE.get() as usize * usize::from(CHANNELS.get()) / CHUNK * 100 / 1000;
    let end = Instant::now() + duration;
    while !signal.stopped() && Instant::now() < end {
        for _ in 0..chunks_per_tick {
            fill(source, &mut chunk);
        }
        signal.wait(TICK);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rodio::buffer::SamplesBuffer;

    #[test]
    fn the_feed_is_endless_and_picks_up_later_sources() {
        let (mixer, source) = rodio::mixer::mixer(CHANNELS, SAMPLE_RATE);
        let pulled = Arc::new(AtomicU64::new(0));
        let mut feed = Feed::new(Arc::new(Mutex::new(source)), Arc::clone(&pulled));
        assert!((&mut feed).take(CHUNK * 2).all(|s| s == 0.0));
        mixer.add(SamplesBuffer::new(CHANNELS, SAMPLE_RATE, vec![0.5; CHUNK]));
        let played: Vec<f32> = (&mut feed).take(CHUNK * 2).collect();
        assert_eq!(played.iter().filter(|s| **s == 0.5).count(), CHUNK);
        assert_eq!(pulled.load(Ordering::Relaxed), 4);
    }
}
