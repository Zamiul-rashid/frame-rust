//! Gets a video's sound back after the sound server restarts: watches libmpv's `current-ao`
//! and reselects the audio track (`aid`) when mpv has given up on the output.
//!
//! mpv tries to reopen a lost `ao` once, at once; while the server is still down it then drops
//! the audio track for good. Volume, mute and pause are core properties and survive. A thread of
//! its own does the polling, so neither the render thread nor the caller ever waits on mpv.

use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::mpv_ffi::BorrowedHandle;

const INTERVAL: Duration = Duration::from_secs(1);
const MAX_INTERVAL: Duration = Duration::from_secs(2);

type Stop = Arc<(Mutex<bool>, Condvar)>;

/// A watch thread, stopped and joined on drop.
pub(crate) struct Watch {
    stop: Stop,
    thread: Option<JoinHandle<()>>,
}

impl Watch {
    /// Watches the audio output; `None` (logged) if the thread cannot be spawned.
    pub(super) fn audio(mpv: BorrowedHandle) -> Option<Self> {
        Self::spawn("frame-video-audio", move |stop| watch(&mpv, stop))
    }

    /// Runs `body` on a thread of its own; it must return once [`wait`] returns `false`.
    pub(super) fn spawn(
        name: &str,
        body: impl FnOnce(&(Mutex<bool>, Condvar)) + Send + 'static,
    ) -> Option<Self> {
        let stop = Stop::default();
        let thread_stop = Arc::clone(&stop);
        let spawned = thread::Builder::new()
            .name(name.to_owned())
            .spawn(move || body(&thread_stop));
        match spawned {
            Ok(thread) => Some(Self {
                stop,
                thread: Some(thread),
            }),
            Err(error) => {
                tracing::warn!(%error, name, "cannot start a video watch thread");
                None
            }
        }
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        let (flag, wake) = &*self.stop;
        *flag.lock().unwrap_or_else(PoisonError::into_inner) = true;
        wake.notify_all();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Returns `true` when `duration` passed, `false` when asked to stop.
pub(super) fn wait((flag, wake): &(Mutex<bool>, Condvar), duration: Duration) -> bool {
    let guard = flag.lock().unwrap_or_else(PoisonError::into_inner);
    let (guard, _) = wake
        .wait_timeout_while(guard, duration, |stop| !*stop)
        .unwrap_or_else(PoisonError::into_inner);
    !*guard
}

/// Whether a file with sound has no audio output. The watch only runs for players that are
/// meant to have sound (muting does not close the output).
fn output_missing(current_ao: Option<&str>, has_audio_track: bool) -> bool {
    has_audio_track && current_ao.is_none_or(str::is_empty)
}

fn watch(mpv: &BorrowedHandle, stop: &(Mutex<bool>, Condvar)) {
    let mut interval = INTERVAL;
    // Two looks in a row, so that an output still being opened is left alone.
    let mut missing = 0u32;
    let mut lost = false;
    while wait(stop, interval) {
        let tracks = mpv
            .get_property_string("track-list/count")
            .and_then(|n| n.parse::<u32>().ok())
            .unwrap_or(0);
        let has_audio = (0..tracks).any(|i| {
            mpv.get_property_string(&format!("track-list/{i}/type"))
                .as_deref()
                == Some("audio")
        });
        let current = mpv.get_property_string("current-ao");
        if !output_missing(current.as_deref(), has_audio) {
            if lost && current.is_some() {
                tracing::info!("video sound output restored");
                lost = false;
            }
            (missing, interval) = (0, INTERVAL);
            continue;
        }
        missing += 1;
        if missing < 2 {
            continue;
        }
        if lost {
            interval = (interval * 2).min(MAX_INTERVAL);
        } else {
            tracing::warn!("no audio output for the video's sound; retrying");
            lost = true;
        }
        // mpv leaves `aid` at `no` when it gives up. Setting the value a property already has
        // does nothing, so a track that is still selected is deselected first.
        let aid = mpv
            .get_property_string("aid")
            .filter(|aid| aid != "no")
            .unwrap_or_else(|| "auto".to_owned());
        for value in ["no", &aid] {
            if let Err(error) = mpv.set_property_string("aid", value) {
                tracing::debug!(%error, "cannot reselect the audio track");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_files_with_sound_and_no_output_need_help() {
        assert!(output_missing(None, true));
        assert!(output_missing(Some(""), true));
        assert!(!output_missing(Some("pipewire"), true));
        assert!(!output_missing(None, false), "silent file");
    }
}
