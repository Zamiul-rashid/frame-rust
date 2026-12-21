//! Live tests of `run-wallpaper` against a Wayland compositor with the GNOME Shell extension.
//!
//! Ignored by default because they map wallpaper windows. Run them only inside the isolated
//! shell: `linux/scripts/headless-gnome.sh run NAME -- cargo test -p frame-tools --test
//! linux_desktop -- --ignored`. They need the gitignored fixtures in `tests/fixtures/linux`.

#![cfg(target_os = "linux")]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use frame_desktop_host::NamedEvent;

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/linux")
}

fn spawn_worker(wallpaper: &Path, ready_event: &str) -> Child {
    Command::new(env!("CARGO_BIN_EXE_frame-tools"))
        .arg("run-wallpaper")
        .arg(wallpaper)
        .args(["--no-tray", "--fps", "30", "--volume", "0", "--mute"])
        .args(["--ready-event", ready_event])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .spawn()
        .unwrap()
}

fn wait_ready(event: &NamedEvent, worker: &mut Child) -> Duration {
    let start = Instant::now();
    while !event.is_signaled() {
        assert!(worker.try_wait().unwrap().is_none(), "worker exited early");
        assert!(start.elapsed() < Duration::from_secs(20), "no ready event");
        thread::sleep(Duration::from_millis(10));
    }
    start.elapsed()
}

fn terminate(worker: &mut Child) -> ExitStatus {
    let killed = Command::new("kill")
        .args(["-TERM", &worker.id().to_string()])
        .status()
        .unwrap();
    assert!(killed.success());
    let start = Instant::now();
    loop {
        if let Some(status) = worker.try_wait().unwrap() {
            return status;
        }
        assert!(start.elapsed() < Duration::from_secs(10), "SIGTERM ignored");
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
#[ignore = "needs the isolated headless GNOME shell and local fixtures"]
fn overlapping_workers_hand_off_and_stop_on_sigterm() {
    let media = fixtures().join("media");
    let wallpapers = [
        fixtures().join("scene-nowe"),
        media.join("loop-1080p.mp4"),
        media.join("anim.gif"),
        media.join("still.png"),
    ];
    let mut previous: Option<Child> = None;
    for (index, wallpaper) in wallpapers.iter().enumerate() {
        // Short on purpose: the isolated runtime directory is long and socket paths are limited.
        let name = format!("t{}-{index}", std::process::id());
        let event = NamedEvent::create(&name).unwrap();
        let mut worker = spawn_worker(wallpaper, &name);
        let after = wait_ready(&event, &mut worker);
        println!("{}: ready after {after:?}", wallpaper.display());
        if let Some(mut old) = previous.replace(worker) {
            let status = terminate(&mut old);
            assert_eq!(status.code(), Some(0), "old worker: {status}");
        }
    }
    let status = terminate(&mut previous.unwrap());
    assert_eq!(status.code(), Some(0), "{status}");
}

#[test]
#[ignore = "needs the isolated headless GNOME shell and local fixtures"]
fn unknown_monitor_is_named_in_the_error() {
    let output = Command::new(env!("CARGO_BIN_EXE_frame-tools"))
        .arg("run-wallpaper")
        .arg(fixtures().join("media/still.png"))
        .args(["--monitor", "NOPE-1", "--mute"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(
        error.contains("unknown monitor `NOPE-1` (connected monitors: "),
        "{error}"
    );
}
