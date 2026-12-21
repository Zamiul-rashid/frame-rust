//! Named one-shot events between the UI and its wallpaper workers, over Unix datagram sockets.
//!
//! Linux counterpart of the Win32 `CreateEventW` / `SetEvent` pair behind `--ready-event`: the
//! owner binds `$XDG_RUNTIME_DIR/frame-rust/events/<name>.sock` and [`signal_named_event`] sends
//! one datagram to it.

use std::cell::Cell;
use std::fs::{self, DirBuilder};
use std::io;
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::net::UnixDatagram;
use std::path::{Path, PathBuf};

/// Owner side of a named event. Manual-reset: once signaled it stays signaled.
///
/// Dropping it removes the socket, so later signals are ignored.
#[derive(Debug)]
pub struct NamedEvent {
    socket: UnixDatagram,
    path: PathBuf,
    signaled: Cell<bool>,
}

impl NamedEvent {
    /// Creates the event `name`, replacing a stale socket of the same name.
    ///
    /// # Errors
    ///
    /// Fails when `XDG_RUNTIME_DIR` is not an absolute path or the socket cannot be bound.
    pub fn create(name: &str) -> io::Result<Self> {
        Self::create_in(&events_dir()?, name)
    }

    fn create_in(dir: &Path, name: &str) -> io::Result<Self> {
        DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
        let path = socket_path(dir, name)?;
        match fs::remove_file(&path) {
            Err(err) if err.kind() != io::ErrorKind::NotFound => return Err(err),
            _ => {}
        }
        let socket = UnixDatagram::bind(&path)?;
        socket.set_nonblocking(true)?;
        Ok(Self {
            socket,
            path,
            signaled: Cell::new(false),
        })
    }

    /// Returns `true` once [`signal_named_event`] was called with this event's name.
    #[must_use]
    pub fn is_signaled(&self) -> bool {
        if !self.signaled.get() && self.socket.recv(&mut [0_u8; 1]).is_ok() {
            self.signaled.set(true);
        }
        self.signaled.get()
    }
}

impl Drop for NamedEvent {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// Signals the event `name`; does nothing when no process owns it.
pub fn signal_named_event(name: &str) {
    if name.is_empty() {
        return;
    }
    if let Err(err) = events_dir().and_then(|dir| signal_in(&dir, name)) {
        tracing::debug!(name, error = %err, "named event not signaled");
    }
}

fn signal_in(dir: &Path, name: &str) -> io::Result<()> {
    let socket = UnixDatagram::unbound()?;
    socket.set_nonblocking(true)?;
    socket.send_to(&[1], socket_path(dir, name)?).map(|_| ())
}

fn events_dir() -> io::Result<PathBuf> {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join("frame-rust/events"))
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "XDG_RUNTIME_DIR is not set"))
}

/// Maps a Win32-style name (`Local\\frame-rust-ready-1-2`) to one file name inside `dir`.
fn socket_path(dir: &Path, name: &str) -> io::Result<PathBuf> {
    if name.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "empty event name",
        ));
    }
    let file: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    Ok(dir.join(format!("{file}.sock")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!("frame-event-{}-{tag}", std::process::id()))
    }

    #[test]
    fn signal_latches_and_drop_removes_the_socket() {
        let dir = temp_dir("latch");
        let event = NamedEvent::create_in(&dir, "Local\\ready-1").unwrap();
        assert!(!event.is_signaled());
        signal_in(&dir, "Local\\ready-1").unwrap();
        assert!(event.is_signaled());
        assert!(event.is_signaled());
        drop(event);
        assert!(signal_in(&dir, "Local\\ready-1").is_err());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn stale_socket_is_replaced() {
        let dir = temp_dir("stale");
        fs::create_dir_all(&dir).unwrap();
        drop(UnixDatagram::bind(dir.join("a.sock")).unwrap());
        assert!(NamedEvent::create_in(&dir, "a").is_ok());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn names_never_escape_the_directory() {
        let path = socket_path(Path::new("/run"), "../a/b").unwrap();
        assert_eq!(path, Path::new("/run/___a_b.sock"));
        assert!(socket_path(Path::new("/run"), "").is_err());
    }
}
