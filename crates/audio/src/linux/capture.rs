//! Loopback capture of the default sink's monitor source into the shared [`SpectrumAnalyzer`].
//!
//! Mirrors the Windows WASAPI loopback thread: ~62 Hz analysis while audio plays, 20 Hz during
//! silence with the FFT skipped, the stream released while paused, and the capture re-opened
//! when the default output changes or the server goes away.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use super::Signal;
use super::pulse::{self, Connection, RecordSpec};
use crate::fft::{AudioSpectrumSnapshot, SpectrumAnalyzer};

const SAMPLE_RATE: u32 = 48_000;
/// 8 ms of stereo `float32` at [`SAMPLE_RATE`].
const FRAGMENT_BYTES: u32 = SAMPLE_RATE / 125 * 8;
/// Analysis period while audio is playing.
const ACTIVE_PERIOD: Duration = Duration::from_millis(16);
/// Analysis period during silence.
const SILENT_PERIOD: Duration = Duration::from_millis(50);
/// Without any data for this long the source counts as silent.
const STARVED_AFTER: Duration = Duration::from_millis(100);
/// How often the default sink is compared with the captured one.
const DEVICE_CHECK: Duration = Duration::from_millis(1500);
const MAX_BACKOFF: Duration = Duration::from_secs(10);

/// State shared between the handle and the capture thread.
struct Shared {
    signal: Arc<Signal>,
    paused: AtomicBool,
    snapshot: Mutex<AudioSpectrumSnapshot>,
}

impl Shared {
    fn publish(&self, snapshot: AudioSpectrumSnapshot) {
        *self.snapshot.lock().unwrap_or_else(PoisonError::into_inner) = snapshot;
    }
}

/// Live background capture of the system audio output (PipeWire or PulseAudio), producing
/// Wallpaper Engine compatible stereo FFT data. The name matches the Windows WASAPI type.
pub struct WasapiLoopbackCapture {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl WasapiLoopbackCapture {
    /// Starts capturing the default output on a background thread. Never fails: without
    /// `libpulse` or a sound server the spectrum stays silent.
    #[must_use]
    pub fn start() -> Self {
        let shared = Arc::new(Shared {
            signal: Signal::new(),
            paused: AtomicBool::new(false),
            snapshot: Mutex::new(AudioSpectrumSnapshot::SILENT),
        });
        let worker = Arc::clone(&shared);
        let thread = thread::Builder::new()
            .name("frame-audio-pulse".to_string())
            .spawn(move || capture_thread(&worker))
            .ok();
        Self { shared, thread }
    }

    /// Pauses or resumes capture; the record stream is closed while paused.
    pub fn set_paused(&self, paused: bool) {
        if self.shared.paused.swap(paused, Ordering::AcqRel) != paused {
            if paused {
                self.shared.publish(AudioSpectrumSnapshot::SILENT);
            }
            self.shared.signal.notify();
        }
    }

    /// Returns the latest stereo 64-band spectrum snapshot (non-blocking copy).
    #[must_use]
    pub fn snapshot(&self) -> AudioSpectrumSnapshot {
        if self.shared.paused.load(Ordering::Acquire) {
            return AudioSpectrumSnapshot::SILENT;
        }
        *self
            .shared
            .snapshot
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Stops the capture thread and waits for it.
    pub fn stop(&mut self) {
        self.shared.signal.request_stop();
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for WasapiLoopbackCapture {
    fn drop(&mut self) {
        self.stop();
    }
}

fn capture_thread(shared: &Shared) {
    if !pulse::available() {
        return;
    }
    let signal = &shared.signal;
    let mut backoff = Duration::from_secs(1);
    let mut warned = false;
    while !signal.stopped() {
        if shared.paused.load(Ordering::Acquire) {
            signal.wait(Duration::from_millis(500));
            continue;
        }
        let started = Instant::now();
        let result = capture_session(shared);
        shared.publish(AudioSpectrumSnapshot::SILENT);
        match result {
            // Paused, stopped or the default output changed: go again at once.
            Ok(()) => backoff = Duration::from_secs(1),
            Err(error) => {
                if started.elapsed() > MAX_BACKOFF {
                    backoff = Duration::from_secs(1);
                    warned = false;
                }
                if warned {
                    tracing::debug!(%error, "audio capture unavailable; retrying");
                } else {
                    tracing::warn!(%error, "audio capture unavailable; reporting silence");
                    warned = true;
                }
                signal.wait(backoff);
                backoff = (backoff * 2).min(MAX_BACKOFF);
            }
        }
    }
}

fn capture_session(shared: &Shared) -> Result<(), String> {
    let signal = &shared.signal;
    let conn = Connection::open(signal)?;
    let sink = conn.default_sink(signal)?.ok_or("no default output")?;
    let monitor = conn
        .monitor_of(&sink, signal)?
        .ok_or("the default output has no monitor source")?;
    let stream = conn.record(
        c"frame-rust audio visualizer",
        &monitor,
        RecordSpec {
            rate: SAMPLE_RATE,
            channels: 2,
            fragment_bytes: FRAGMENT_BYTES,
            sink_input: None,
            flags: pulse::STREAM_ADJUST_LATENCY
                | pulse::STREAM_DONT_MOVE
                | pulse::STREAM_DONT_INHIBIT_AUTO_SUSPEND,
        },
    )?;
    tracing::debug!(%monitor, "capturing system audio");

    let mut analyzer = SpectrumAnalyzer::new(SAMPLE_RATE);
    let mut samples: Vec<f32> = Vec::with_capacity(8192);
    let mut was_silent = true;
    let mut last_analysis = Instant::now();
    let mut last_data = Instant::now();
    let mut last_device_check = Instant::now();

    while !signal.stopped() && !shared.paused.load(Ordering::Acquire) {
        conn.iterate()?;
        stream.read(&mut samples)?;

        let period = if was_silent {
            SILENT_PERIOD
        } else {
            ACTIVE_PERIOD
        };
        if last_analysis.elapsed() >= period {
            if !samples.is_empty() {
                last_analysis = Instant::now();
                last_data = last_analysis;
                let silent_input = samples.iter().all(|s| *s == 0.0);
                analyzer.push_stereo(&samples);
                samples.clear();
                // An idle monitor delivers zeros; skip the FFT once the bars have settled.
                if !(silent_input && was_silent) {
                    let snap = analyzer.compute_snapshot();
                    was_silent = snap.is_silent();
                    shared.publish(snap);
                }
            } else if !was_silent && last_data.elapsed() >= STARVED_AFTER {
                last_analysis = Instant::now();
                let snap = analyzer.decay_silence();
                was_silent = snap.is_silent();
                shared.publish(snap);
            }
        }

        if last_device_check.elapsed() >= DEVICE_CHECK {
            last_device_check = Instant::now();
            if conn.default_sink(signal)?.is_some_and(|now| now != sink) {
                tracing::debug!("default audio output changed");
                return Ok(());
            }
        }

        signal.wait(if was_silent {
            Duration::from_millis(20)
        } else {
            Duration::from_millis(8)
        });
    }
    Ok(())
}
