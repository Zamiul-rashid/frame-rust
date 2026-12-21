//! Live test: a video worker whose compositor dies must exit with an error and without panics.
//!
//! **Kills the compositor**, so it is ignored by default and refuses to run unless
//! `FRAME_COMPOSITOR_PID` names a `gnome-shell --headless` serving this `WAYLAND_DISPLAY`. Start a
//! throwaway isolated shell, run it once, then stop the shell:
//!
//! ```sh
//! linux/scripts/headless-gnome.sh start lost --monitor 1920x1080 --monitor 1280x720
//! pid=$(pgrep -f '^(\S*/)?gnome-shell .*--wayland-display=frame-lost-0')
//! linux/scripts/headless-gnome.sh run lost -- env FRAME_COMPOSITOR_PID=$pid \
//!     cargo test -p frame-tools --test linux_compositor_lost -- --ignored
//! linux/scripts/headless-gnome.sh stop lost
//! ```

#![cfg(target_os = "linux")]

use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use frame_desktop_host::NamedEvent;

#[test]
#[ignore = "kills the compositor; see the module documentation"]
fn video_worker_reports_a_lost_compositor() {
    let pid = std::env::var("FRAME_COMPOSITOR_PID").expect("FRAME_COMPOSITOR_PID");
    let display = std::env::var("WAYLAND_DISPLAY").expect("WAYLAND_DISPLAY");
    let cmdline = std::fs::read_to_string(format!("/proc/{pid}/cmdline")).unwrap();
    let args: Vec<&str> = cmdline.split('\0').collect();
    assert!(
        args.contains(&"--headless")
            && args.contains(&format!("--wayland-display={display}").as_str()),
        "{pid} is not the headless shell of {display}"
    );

    let video = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/linux/media/loop-1080p.mp4");
    let name = format!("l{}", std::process::id());
    let event = NamedEvent::create(&name).unwrap();
    let mut worker = Command::new(env!("CARGO_BIN_EXE_frame-tools"))
        .arg("run-video")
        .arg(video)
        .args(["--mute", "--no-tray", "--ready-event", &name])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let start = Instant::now();
    while !event.is_signaled() {
        assert!(worker.try_wait().unwrap().is_none(), "worker exited early");
        assert!(start.elapsed() < Duration::from_secs(20), "no ready event");
        thread::sleep(Duration::from_millis(10));
    }

    let killed = Command::new("kill").args(["-KILL", &pid]).status().unwrap();
    assert!(killed.success());
    let start = Instant::now();
    let status = loop {
        if let Some(status) = worker.try_wait().unwrap() {
            break status;
        }
        if start.elapsed() > Duration::from_secs(10) {
            let _ = worker.kill();
            panic!("the worker hangs after the compositor died");
        }
        thread::sleep(Duration::from_millis(20));
    };
    let mut stderr = String::new();
    worker
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .unwrap();
    assert_eq!(status.code(), Some(1), "{status}: {stderr}");
    assert!(!stderr.contains("panic"), "{stderr}");
    assert_eq!(
        stderr.lines().last(),
        Some("Error: lost connection to the compositor"),
        "{stderr}"
    );
}
