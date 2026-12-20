//! Linux placeholders for loopback capture, other-app audio detection and media session
//! monitoring until the PipeWire / MPRIS slice lands.
//!
//! These types keep the same names and method signatures as the Windows `WasapiLoopbackCapture`,
//! `OtherAudioMonitor` and `SmtcMediaMonitor` so `frame-tools` compiles unchanged. They never
//! start a thread: the spectrum is always silent, no other app is ever reported as playing and
//! no media session is ever reported.

use crate::fft::AudioSpectrumSnapshot;
use crate::media::MediaMetadataSnapshot;

/// Linux placeholder for the WASAPI loopback capture; always reports a silent spectrum.
pub struct WasapiLoopbackCapture;

impl WasapiLoopbackCapture {
    /// Returns a placeholder capture that never produces audio (PipeWire capture is a later slice).
    #[must_use]
    pub fn start() -> Self {
        tracing::debug!("audio loopback capture is not supported on Linux yet; reporting silence");
        Self
    }

    /// Accepts a pause request and ignores it (there is no capture stream to pause).
    pub fn set_paused(&self, _paused: bool) {}

    /// Returns an all-zero silent spectrum snapshot.
    #[must_use]
    pub fn snapshot(&self) -> AudioSpectrumSnapshot {
        AudioSpectrumSnapshot::default()
    }

    /// Does nothing (there is no background thread to stop).
    pub fn stop(&mut self) {}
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
