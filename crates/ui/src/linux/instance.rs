//! Single-instance enforcement: a held `flock` on a lock file plus a Unix datagram socket in
//! `$XDG_RUNTIME_DIR/frame-rust`. A second launch sends its `XDG_ACTIVATION_TOKEN` (possibly
//! empty) to the socket and exits, and the first instance restores its window. The wakeup flag
//! is cleared each time it is consumed, so every later launch is noticed again.

use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::os::unix::net::UnixDatagram;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use rustix::fs::{FlockOperation, flock};

const LOCK_NAME: &str = "ui.lock";
const SOCKET_NAME: &str = "ui.sock";
/// Datagram that ends the listener thread; tokens never start with a NUL byte.
const QUIT: &[u8] = b"\0quit";

static TOKEN: Mutex<Option<String>> = Mutex::new(None);

/// Flag raised when a duplicate launch asks this instance to show its window.
pub type ActivateEvent = Arc<AtomicBool>;

/// Takes the activation token sent by the most recent duplicate launch, if any.
#[must_use]
pub fn take_activation_token() -> Option<String> {
    TOKEN.lock().unwrap_or_else(PoisonError::into_inner).take()
}

/// RAII guard holding the per-user instance lock and activation socket.
pub struct SingleInstanceGuard {
    socket_path: PathBuf,
    activate_event: ActivateEvent,
    listener: Option<std::thread::JoinHandle<()>>,
    /// Opened close-on-exec (the `std` default), so workers never inherit the lock.
    _lock: File,
}

impl SingleInstanceGuard {
    /// Attempts to claim the `frame-rust` UI instance lock.
    ///
    /// Returns `Ok(Some(guard))` for the first instance and `Ok(None)` after signaling an
    /// already running one.
    pub fn acquire() -> Result<Option<Self>, String> {
        let dir = std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .filter(|dir| dir.is_absolute())
            .ok_or_else(|| "XDG_RUNTIME_DIR is not set".to_string())?
            .join("frame-rust");
        let token = ["XDG_ACTIVATION_TOKEN", "DESKTOP_STARTUP_ID"]
            .iter()
            .find_map(|name| std::env::var(name).ok())
            .unwrap_or_default();
        Self::acquire_in(&dir, &token).map_err(|e| format!("instance lock failed: {e}"))
    }

    fn acquire_in(dir: &Path, token: &str) -> io::Result<Option<Self>> {
        DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .mode(0o600)
            .open(dir.join(LOCK_NAME))?;
        let socket_path = dir.join(SOCKET_NAME);
        match flock(&lock, FlockOperation::NonBlockingLockExclusive) {
            Ok(()) => {}
            Err(rustix::io::Errno::WOULDBLOCK) => {
                signal_primary(&socket_path, token.as_bytes());
                return Ok(None);
            }
            Err(err) => return Err(err.into()),
        }
        match fs::remove_file(&socket_path) {
            Err(err) if err.kind() != io::ErrorKind::NotFound => return Err(err),
            _ => {}
        }
        let socket = UnixDatagram::bind(&socket_path)?;
        let activate_event = ActivateEvent::default();
        let flag = Arc::clone(&activate_event);
        let listener = std::thread::Builder::new()
            .name("frame-instance".into())
            .spawn(move || listen(&socket, &flag))?;
        Ok(Some(Self {
            socket_path,
            activate_event,
            listener: Some(listener),
            _lock: lock,
        }))
    }

    /// Returns the flag raised whenever a duplicate launch occurs.
    #[must_use]
    pub fn activate_event(&self) -> ActivateEvent {
        Arc::clone(&self.activate_event)
    }
}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        let sent = UnixDatagram::unbound().and_then(|s| s.send_to(QUIT, &self.socket_path));
        if sent.is_ok()
            && let Some(listener) = self.listener.take()
        {
            let _ = listener.join();
        }
        let _ = fs::remove_file(&self.socket_path);
    }
}

fn listen(socket: &UnixDatagram, flag: &AtomicBool) {
    let mut buf = [0_u8; 1024];
    loop {
        let len = match socket.recv(&mut buf) {
            Ok(len) => len,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => {
                tracing::warn!("instance socket failed: {err}");
                return;
            }
        };
        let message = &buf[..len];
        if message == QUIT {
            return;
        }
        let token = String::from_utf8_lossy(message);
        *TOKEN.lock().unwrap_or_else(PoisonError::into_inner) =
            (!token.is_empty()).then(|| token.into_owned());
        flag.store(true, Ordering::Release);
        crate::window::wake_main_loop();
    }
}

/// Sends the wake datagram, retrying while a primary that just took the lock binds its socket.
fn signal_primary(socket_path: &Path, token: &[u8]) {
    for _ in 0..20 {
        match UnixDatagram::unbound().and_then(|s| s.send_to(token, socket_path)) {
            Ok(_) => return,
            Err(_) => std::thread::sleep(Duration::from_millis(50)),
        }
    }
    tracing::warn!("the running frame-rust instance did not accept the activation request");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn consumed(event: &ActivateEvent) -> bool {
        (0..100).any(|_| {
            std::thread::sleep(Duration::from_millis(10));
            event.swap(false, Ordering::AcqRel)
        })
    }

    #[test]
    fn every_duplicate_launch_wakes_the_primary_once() {
        let dir = std::env::temp_dir().join(format!("frame-instance-{}", std::process::id()));
        let primary = SingleInstanceGuard::acquire_in(&dir, "")
            .unwrap()
            .expect("first instance owns the guard");
        let event = primary.activate_event();
        for token in ["token-1", "token-2"] {
            assert!(
                SingleInstanceGuard::acquire_in(&dir, token)
                    .unwrap()
                    .is_none()
            );
            assert!(consumed(&event));
            assert!(!event.load(Ordering::Acquire), "the wakeup must not latch");
            assert_eq!(take_activation_token().as_deref(), Some(token));
        }
        drop(primary);
        assert!(SingleInstanceGuard::acquire_in(&dir, "").unwrap().is_some());
        fs::remove_dir_all(&dir).unwrap();
    }
}
