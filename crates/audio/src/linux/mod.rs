//! Linux audio backends: PulseAudio protocol (PipeWire or PulseAudio) loopback capture and
//! other-application audio detection through a `dlopen`ed `libpulse.so.0`, and MPRIS
//! (`org.mpris.MediaPlayer2.*`) media metadata over the D-Bus session bus.
//!
//! The types keep the names and method signatures of the Windows `WasapiLoopbackCapture`,
//! `OtherAudioMonitor` and `SmtcMediaMonitor` so `frame-tools` compiles unchanged.

mod capture;
mod pulse;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;

use crate::media::MediaMetadataSnapshot;
pub use capture::WasapiLoopbackCapture;

/// Stop flag shared with a worker thread, with a condition variable to cut its waits short.
#[derive(Default)]
struct Signal {
    stop: AtomicBool,
    lock: Mutex<()>,
    cvar: Condvar,
}

impl Signal {
    fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }

    fn request_stop(&self) {
        self.stop.store(true, Ordering::Release);
        self.notify();
    }

    fn notify(&self) {
        let _guard = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        self.cvar.notify_all();
    }

    /// Sleeps up to `duration`, returning early on [`Self::notify`].
    fn wait(&self, duration: Duration) {
        let guard = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        if !self.stopped() {
            let _ = self.cvar.wait_timeout(guard, duration);
        }
    }
}

/// Linux placeholder for the other-application audio detector; never reports playback.
pub struct OtherAudioMonitor;

impl OtherAudioMonitor {
    /// Returns a placeholder monitor (per-application session detection is a later slice).
    #[must_use]
    pub fn start() -> Self {
        tracing::debug!("other-app audio detection is not supported on Linux yet");
        Self
    }

    /// Always returns `false`.
    #[must_use]
    pub fn is_other_app_playing(&self) -> bool {
        false
    }

    /// Does nothing (there is no background thread to stop).
    pub fn stop(&mut self) {}
}

/// Linux placeholder for the media session monitor; never reports a media session.
pub struct SmtcMediaMonitor;

impl SmtcMediaMonitor {
    /// Returns a placeholder monitor (MPRIS media info is a later slice).
    #[must_use]
    pub fn start() -> Self {
        tracing::debug!("media session monitoring is not supported on Linux yet");
        Self
    }

    /// Always returns `None`; `last_rev` is left untouched.
    #[must_use]
    pub fn snapshot_if_changed(&self, _last_rev: &mut u64) -> Option<MediaMetadataSnapshot> {
        None
    }

    /// Always returns `None`; `last_rev` is left untouched.
    #[must_use]
    pub fn timeline_if_changed(&self, _last_rev: &mut u64) -> Option<(f64, f64)> {
        None
    }

    /// Returns the default stopped snapshot with empty metadata.
    #[must_use]
    pub fn latest(&self) -> MediaMetadataSnapshot {
        MediaMetadataSnapshot::default()
    }

    /// Does nothing (there is no background thread to stop).
    pub fn stop(&mut self) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MediaMetadataSnapshot;

    #[test]
    fn loopback_capture_is_always_silent() {
        let mut cap = WasapiLoopbackCapture::start();
        cap.set_paused(false);
        let snap = cap.snapshot();
        assert!(snap.is_silent());
        assert_eq!(snap.peak, 0.0);
        cap.stop();
    }

    #[test]
    fn other_audio_monitor_never_reports_playback() {
        assert!(!OtherAudioMonitor::start().is_other_app_playing());
    }

    #[test]
    fn media_monitor_never_reports_changes() {
        let m = SmtcMediaMonitor::start();
        let mut rev = 0_u64;
        assert!(m.snapshot_if_changed(&mut rev).is_none());
        assert!(m.timeline_if_changed(&mut rev).is_none());
        assert_eq!(m.latest(), MediaMetadataSnapshot::default());
        assert_eq!(rev, 0);
    }
}
