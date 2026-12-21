//! Bounded `std::thread` joins, so that a thread stuck in a D-Bus wait cannot stop the worker
//! from exiting.

use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// How long shutdown waits for one watcher thread.
const JOIN_TIMEOUT: Duration = Duration::from_secs(1);

/// Joins `thread` if it ends within [`JOIN_TIMEOUT`], else leaves it detached. `what` names it
/// in the log.
pub(crate) fn join_bounded(thread: JoinHandle<()>, what: &str) {
    let deadline = Instant::now() + JOIN_TIMEOUT;
    while !thread.is_finished() {
        if Instant::now() >= deadline {
            tracing::warn!(
                thread = what,
                "a watcher thread did not stop; leaving it behind"
            );
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    if thread.join().is_err() {
        tracing::warn!(thread = what, "a watcher thread panicked");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stuck_thread_does_not_block_the_caller() {
        let (release, blocked) = std::sync::mpsc::channel::<()>();
        let thread = std::thread::spawn(move || {
            let _ = blocked.recv();
        });
        let started = Instant::now();
        join_bounded(thread, "test");
        assert!(started.elapsed() < JOIN_TIMEOUT + Duration::from_secs(1));
        drop(release);
    }

    #[test]
    fn a_finished_thread_is_joined_at_once() {
        let started = Instant::now();
        join_bounded(std::thread::spawn(|| {}), "test");
        assert!(started.elapsed() < JOIN_TIMEOUT);
    }
}
