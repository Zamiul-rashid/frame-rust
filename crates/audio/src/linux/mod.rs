//! Linux audio backends: PulseAudio protocol (PipeWire or PulseAudio) loopback capture and
//! other-application audio detection through a `dlopen`ed `libpulse.so.0`, and MPRIS
//! (`org.mpris.MediaPlayer2.*`) media metadata over the D-Bus session bus.
//!
//! The types keep the names and method signatures of the Windows `WasapiLoopbackCapture`,
//! `OtherAudioMonitor` and `SmtcMediaMonitor` so `frame-tools` compiles unchanged.

mod capture;
mod mpris;
pub(crate) mod output;
mod pulse;
mod sessions;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;

pub use capture::WasapiLoopbackCapture;
pub use mpris::SmtcMediaMonitor;
pub use sessions::OtherAudioMonitor;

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
