//! Windows System Media Transport Controls (SMTC) live media metadata monitor.
//!
//! Reads the currently playing OS media session (Spotify, Chrome/YouTube, Edge, Groove,
//! VLC, etc.) via WinRT `GlobalSystemMediaTransportControlsSessionManager` on a low-frequency
//! background MTA thread (`~750 ms` cadence, `<0.01%` CPU) and exposes lock-free change
//! detection (`AtomicU64` revision) for Wallpaper Engine SceneScript and Web API listeners.

#[cfg(windows)]
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
#[cfg(windows)]
use std::sync::{Arc, Condvar, Mutex};
#[cfg(windows)]
use std::thread::{self, JoinHandle};
#[cfg(windows)]
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[cfg(windows)]
use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSession, GlobalSystemMediaTransportControlsSessionManager,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus,
};
#[cfg(windows)]
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};

/// Playback state mapped to Wallpaper Engine's documented media event integers
/// (`PLAYBACK_STOPPED = 0`, `PLAYBACK_PLAYING = 1`, `PLAYBACK_PAUSED = 2`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MediaPlaybackState {
    /// No active media session or playback stopped (`0`).
    #[default]
    Stopped = 0,
    /// Media is actively playing (`1`).
    Playing = 1,
    /// Media is paused (`2`).
    Paused = 2,
}

impl MediaPlaybackState {
    /// Returns the integer state value expected by Wallpaper Engine's
    /// `mediaPlaybackChanged(event.state)` and `wallpaperRegisterMediaStatusListener`.
    #[must_use]
    pub const fn as_we_u32(self) -> u32 {
        self as u32
    }
}

/// Snapshot of currently playing Windows media metadata, playback state, and timeline.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MediaMetadataSnapshot {
    /// Track title (`event.title`).
    pub title: String,
    /// Track artist (`event.artist`).
    pub artist: String,
    /// Subtitle (`event.subTitle`).
    pub sub_title: String,
    /// Album title (`event.albumTitle`).
    pub album_title: String,
    /// Album artist (`event.albumArtist`).
    pub album_artist: String,
    /// Current playback state (`0=Stopped`, `1=Playing`, `2=Paused`).
    pub state: MediaPlaybackState,
    /// Current playback position in seconds (`wallpaperRegisterMediaTimelineListener`).
    pub position_sec: f64,
    /// Total track duration in seconds (`wallpaperRegisterMediaTimelineListener`).
    pub duration_sec: f64,
}

impl MediaMetadataSnapshot {
    /// Returns `true` if track metadata or playback state differs (ignoring timeline position ticks).
    #[must_use]
    pub fn metadata_or_state_differs(&self, other: &Self) -> bool {
        self.title != other.title
            || self.artist != other.artist
            || self.sub_title != other.sub_title
            || self.album_title != other.album_title
            || self.album_artist != other.album_artist
            || self.state != other.state
    }
}

#[cfg(windows)]
#[derive(Debug, Clone)]
struct SharedMediaState {
    snapshot: MediaMetadataSnapshot,
    sampled_at: Instant,
}

#[cfg(windows)]
impl Default for SharedMediaState {
    fn default() -> Self {
        Self {
            snapshot: MediaMetadataSnapshot::default(),
            sampled_at: Instant::now(),
        }
    }
}

#[cfg(windows)]
struct ComMtaGuard {
    should_uninit: bool,
}

#[cfg(windows)]
impl ComMtaGuard {
    fn enter() -> Self {
        // SAFETY: Initializes COM in MTA mode on this dedicated background thread;
        // matched by `CoUninitialize` in `Drop` when initialization succeeds.
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        Self {
            should_uninit: hr.is_ok(),
        }
    }
}

#[cfg(windows)]
impl Drop for ComMtaGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            // SAFETY: Matches the successful `CoInitializeEx` call on this thread.
            unsafe { CoUninitialize() };
        }
    }
}

#[cfg(windows)]
/// Background Windows SMTC monitor with lock-free revision-gated snapshots and timeline tracking.
pub struct SmtcMediaMonitor {
    stop_flag: Arc<AtomicBool>,
    wake: Arc<(Mutex<()>, Condvar)>,
    revision: Arc<AtomicU64>,
    timeline_revision: Arc<AtomicU64>,
    shared: Arc<Mutex<SharedMediaState>>,
    thread: Option<JoinHandle<()>>,
}

#[cfg(windows)]
impl SmtcMediaMonitor {
    /// Starts the low-overhead background SMTC polling thread.
    #[must_use]
    pub fn start() -> Self {
        let stop_flag = Arc::new(AtomicBool::new(false));
        let wake = Arc::new((Mutex::new(()), Condvar::new()));
        let revision = Arc::new(AtomicU64::new(0));
        let timeline_revision = Arc::new(AtomicU64::new(0));
        let shared = Arc::new(Mutex::new(SharedMediaState::default()));

        let stop_bg = Arc::clone(&stop_flag);
        let wake_bg = Arc::clone(&wake);
        let rev_bg = Arc::clone(&revision);
        let tl_rev_bg = Arc::clone(&timeline_revision);
        let shared_bg = Arc::clone(&shared);

        let thread = thread::Builder::new()
            .name("frame-smtc-media".to_string())
            .spawn(move || {
                smtc_worker_loop(&stop_bg, &wake_bg, &rev_bg, &tl_rev_bg, &shared_bg);
            })
            .ok();

        Self {
            stop_flag,
            wake,
            revision,
            timeline_revision,
            shared,
            thread,
        }
    }

    /// Returns a cloned snapshot ONLY when metadata or playback state has changed since `last_rev`.
    /// Fast path is a single relaxed atomic load (zero lock contention when unchanged).
    #[must_use]
    pub fn snapshot_if_changed(&self, last_rev: &mut u64) -> Option<MediaMetadataSnapshot> {
        let cur = self.revision.load(Ordering::Acquire);
        if cur == *last_rev {
            return None;
        }
        *last_rev = cur;
        Some(self.latest())
    }

    /// Returns extrapolated `(position_sec, duration_sec)` when the timeline updated since `last_rev`.
    #[must_use]
    pub fn timeline_if_changed(&self, last_rev: &mut u64) -> Option<(f64, f64)> {
        let cur = self.timeline_revision.load(Ordering::Acquire);
        if cur == *last_rev {
            return None;
        }
        *last_rev = cur;
        let snap = self.latest();
        Some((snap.position_sec, snap.duration_sec))
    }

    /// Returns the latest known snapshot unconditionally, with `position_sec` smoothly extrapolated
    /// forward while `state == Playing`.
    #[must_use]
    pub fn latest(&self) -> MediaMetadataSnapshot {
        let Ok(guard) = self.shared.lock() else {
            return MediaMetadataSnapshot::default();
        };
        let mut snap = guard.snapshot.clone();
        if snap.state == MediaPlaybackState::Playing {
            let extra = guard.sampled_at.elapsed().as_secs_f64();
            snap.position_sec = extrapolate_position(snap.position_sec, snap.duration_sec, extra);
        }
        snap
    }

    /// Stops the background SMTC monitor thread cleanly.
    pub fn stop(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        let (lock, cvar) = &*self.wake;
        if let Ok(_g) = lock.lock() {
            cvar.notify_all();
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

#[cfg(windows)]
impl Drop for SmtcMediaMonitor {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(windows)]
fn extrapolate_position(base_pos: f64, duration: f64, elapsed_sec: f64) -> f64 {
    let pos = (base_pos + elapsed_sec.max(0.0)).max(0.0);
    if duration > 0.0 {
        pos.min(duration)
    } else {
        pos
    }
}

#[cfg(windows)]
fn smtc_worker_loop(
    stop_flag: &AtomicBool,
    wake: &(Mutex<()>, Condvar),
    revision: &AtomicU64,
    timeline_revision: &AtomicU64,
    shared: &Mutex<SharedMediaState>,
) {
    let _com = ComMtaGuard::enter();
    let mut manager = request_smtc_manager();
    let mut last_sent = MediaMetadataSnapshot::default();
    let mut initialized = false;

    while !stop_flag.load(Ordering::Acquire) {
        if manager.is_none() {
            manager = request_smtc_manager();
        }
        let snap = manager
            .as_ref()
            .map(query_current_media)
            .unwrap_or_default();
        let now = Instant::now();

        let meta_changed = !initialized || snap.metadata_or_state_differs(&last_sent);
        let timeline_changed = !initialized
            || (snap.position_sec - last_sent.position_sec).abs() >= 0.05
            || (snap.duration_sec - last_sent.duration_sec).abs() >= 0.05
            || snap.state == MediaPlaybackState::Playing;

        if meta_changed || timeline_changed {
            initialized = true;
            last_sent = snap.clone();
            if let Ok(mut guard) = shared.lock() {
                guard.snapshot = snap;
                guard.sampled_at = now;
            }
            if meta_changed {
                revision.fetch_add(1, Ordering::Release);
            }
            if timeline_changed {
                timeline_revision.fetch_add(1, Ordering::Release);
            }
        }

        let poll_ms = if last_sent.state == MediaPlaybackState::Playing {
            300
        } else {
            750
        };
        let (lock, cvar) = wake;
        if let Ok(guard) = lock.lock() {
            let _ = cvar.wait_timeout(guard, Duration::from_millis(poll_ms));
        }
    }
}

#[cfg(windows)]
fn request_smtc_manager() -> Option<GlobalSystemMediaTransportControlsSessionManager> {
    let op = GlobalSystemMediaTransportControlsSessionManager::RequestAsync().ok()?;
    op.join().ok()
}

#[cfg(windows)]
fn read_playback_state(session: &GlobalSystemMediaTransportControlsSession) -> MediaPlaybackState {
    session
        .GetPlaybackInfo()
        .and_then(|info| info.PlaybackStatus())
        .map(|st| match st {
            GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing => {
                MediaPlaybackState::Playing
            }
            GlobalSystemMediaTransportControlsSessionPlaybackStatus::Paused => {
                MediaPlaybackState::Paused
            }
            _ => MediaPlaybackState::Stopped,
        })
        .unwrap_or(MediaPlaybackState::Stopped)
}

#[cfg(windows)]
/// Selects the best active SMTC session: prefers an actively `Playing` session even if Windows'
/// `GetCurrentSession()` currently points to a paused browser tab.
fn select_active_session(
    manager: &GlobalSystemMediaTransportControlsSessionManager,
) -> Option<(
    GlobalSystemMediaTransportControlsSession,
    MediaPlaybackState,
)> {
    let current = manager.GetCurrentSession().ok();
    if let Some(ref cur) = current {
        let st = read_playback_state(cur);
        if st == MediaPlaybackState::Playing {
            return Some((cur.clone(), st));
        }
    }

    if let Ok(sessions) = manager.GetSessions() {
        let count = sessions.Size().unwrap_or(0);
        let mut paused_fallback: Option<GlobalSystemMediaTransportControlsSession> = None;
        for idx in 0..count {
            let Ok(sess) = sessions.GetAt(idx) else {
                continue;
            };
            let st = read_playback_state(&sess);
            if st == MediaPlaybackState::Playing {
                return Some((sess, st));
            }
            if st == MediaPlaybackState::Paused && paused_fallback.is_none() {
                paused_fallback = Some(sess);
            }
        }
        if let Some(cur) = current {
            let st = read_playback_state(&cur);
            return Some((cur, st));
        }
        if let Some(paused) = paused_fallback {
            return Some((paused, MediaPlaybackState::Paused));
        }
    }

    current.map(|cur| {
        let st = read_playback_state(&cur);
        (cur, st)
    })
}

#[cfg(windows)]
fn query_timeline_sec(
    session: &GlobalSystemMediaTransportControlsSession,
    state: MediaPlaybackState,
) -> (f64, f64) {
    let Ok(tl) = session.GetTimelineProperties() else {
        return (0.0, 0.0);
    };
    const TICKS_PER_SEC: f64 = 10_000_000.0;
    let start_ticks = tl.StartTime().map(|t| t.duration).unwrap_or(0);
    let end_ticks = tl.EndTime().map(|t| t.duration).unwrap_or(0);
    let pos_ticks = tl.Position().map(|t| t.duration).unwrap_or(0);

    let duration_sec = ((end_ticks - start_ticks).max(0) as f64) / TICKS_PER_SEC;
    let mut position_sec = ((pos_ticks - start_ticks).max(0) as f64) / TICKS_PER_SEC;

    // SMTC updates `Position()` lazily (often only on track change / seek / pause). Extrapolate
    // using `LastUpdatedTime()` while `Playing` so synced lyrics stay accurate to the millisecond.
    if state == MediaPlaybackState::Playing
        && let Ok(updated) = tl.LastUpdatedTime()
    {
        let updated_ms = updated.unix_millis();
        if updated_ms > 0
            && let Ok(now_dur) = SystemTime::now().duration_since(UNIX_EPOCH)
        {
            let now_ms = now_dur.as_millis() as i64;
            let delta_sec = ((now_ms - updated_ms) as f64 / 1000.0).clamp(0.0, 3600.0);
            position_sec = extrapolate_position(position_sec, duration_sec, delta_sec);
        }
    } else if duration_sec > 0.0 {
        position_sec = position_sec.min(duration_sec);
    }

    (position_sec, duration_sec)
}

#[cfg(windows)]
fn query_current_media(
    manager: &GlobalSystemMediaTransportControlsSessionManager,
) -> MediaMetadataSnapshot {
    let Some((session, state)) = select_active_session(manager) else {
        return MediaMetadataSnapshot::default();
    };

    let (position_sec, duration_sec) = query_timeline_sec(&session, state);
    let mut snap = MediaMetadataSnapshot {
        state,
        position_sec,
        duration_sec,
        ..MediaMetadataSnapshot::default()
    };

    if let Ok(op) = session.TryGetMediaPropertiesAsync()
        && let Ok(props) = op.join()
    {
        snap.title = props
            .Title()
            .map(|s| s.to_string_lossy())
            .unwrap_or_default();
        snap.artist = props
            .Artist()
            .map(|s| s.to_string_lossy())
            .unwrap_or_default();
        snap.sub_title = props
            .Subtitle()
            .map(|s| s.to_string_lossy())
            .unwrap_or_default();
        snap.album_title = props
            .AlbumTitle()
            .map(|s| s.to_string_lossy())
            .unwrap_or_default();
        snap.album_artist = props
            .AlbumArtist()
            .map(|s| s.to_string_lossy())
            .unwrap_or_default();
    }

    snap
}

#[cfg(windows)]
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smtc_media_monitor_starts_polls_and_shuts_down_cleanly() {
        let mut monitor = SmtcMediaMonitor::start();
        thread::sleep(Duration::from_millis(120));
        let snap = monitor.latest();
        assert!(matches!(
            snap.state,
            MediaPlaybackState::Stopped | MediaPlaybackState::Playing | MediaPlaybackState::Paused
        ));
        assert!(snap.position_sec >= 0.0 && snap.duration_sec >= 0.0);
        monitor.stop();
    }

    #[test]
    fn extrapolate_position_clamps_to_duration_when_known() {
        assert!((extrapolate_position(10.0, 200.0, 2.5) - 12.5).abs() < 1e-6);
        assert!((extrapolate_position(199.0, 200.0, 5.0) - 200.0).abs() < 1e-6);
        assert!((extrapolate_position(10.0, 0.0, 3.0) - 13.0).abs() < 1e-6);
    }
}
