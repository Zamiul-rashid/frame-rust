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
    worker_command(wallpaper, ready_event).spawn().unwrap()
}

fn worker_command(wallpaper: &Path, ready_event: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_frame-tools"));
    command
        .arg("run-wallpaper")
        .arg(wallpaper)
        .args(["--no-tray", "--fps", "30", "--volume", "0", "--mute"])
        .args(["--ready-event", ready_event])
        .stdin(Stdio::null())
        .stdout(Stdio::null());
    command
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

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("frame-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Runs `ffmpeg` on a synthetic input; `args` is split at spaces and `out` is appended.
fn ffmpeg(args: &str, out: &Path) {
    let status = Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
        .args(args.split(' '))
        .arg(out)
        .status()
        .expect("ffmpeg is needed to make the test media");
    assert!(status.success(), "ffmpeg {args}");
}

#[test]
#[ignore = "needs the isolated headless GNOME shell and ffmpeg"]
fn media_without_a_picture_fails_and_is_never_ready() {
    let dir = scratch("bad");
    std::fs::write(dir.join("empty.png"), b"").unwrap();
    std::fs::write(dir.join("text.jpg"), b"hello\n").unwrap();
    ffmpeg("sine=duration=2 -c:a aac", &dir.join("audio.mp4"));
    for (index, name) in ["empty.png", "text.jpg", "audio.mp4"].iter().enumerate() {
        let event_name = format!("b{}-{index}", std::process::id());
        let event = NamedEvent::create(&event_name).unwrap();
        let mut worker = spawn_worker(&dir.join(name), &event_name);
        let start = Instant::now();
        let status = loop {
            if let Some(status) = worker.try_wait().unwrap() {
                break status;
            }
            if start.elapsed() > Duration::from_secs(15) {
                let _ = worker.kill();
                panic!("{name}: the worker kept running");
            }
            thread::sleep(Duration::from_millis(20));
        };
        println!("{name}: {status} after {:?}", start.elapsed());
        assert_eq!(status.code(), Some(1), "{name}");
        assert!(!event.is_signaled(), "{name}: ready was signalled");
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
#[ignore = "needs the isolated headless GNOME shell and ffmpeg"]
fn animated_webp_becomes_ready() {
    let dir = scratch("webp");
    let image = dir.join("anim.webp");
    ffmpeg(
        "testsrc2=size=480x270:rate=10:duration=2 -c:v libwebp_anim -loop 0",
        &image,
    );
    let name = format!("w{}", std::process::id());
    let event = NamedEvent::create(&name).unwrap();
    let mut worker = spawn_worker(&image, &name);
    println!(
        "anim.webp: ready after {:?}",
        wait_ready(&event, &mut worker)
    );
    let status = terminate(&mut worker);
    assert_eq!(status.code(), Some(0), "{status}");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
#[ignore = "needs the isolated headless GNOME shell and ffmpeg"]
fn a_saved_monitor_that_is_not_connected_does_not_stop_the_wallpaper() {
    let dir = scratch("undocked");
    let image = dir.join("still.png");
    ffmpeg("testsrc2=size=480x270:duration=1 -frames:v 1", &image);
    let config = dir.join("settings.json");
    std::fs::write(&config, r#"{"default_monitor": "\\\\.\\DISPLAY1"}"#).unwrap();
    let name = format!("u{}", std::process::id());
    let event = NamedEvent::create(&name).unwrap();
    let mut worker = worker_command(&image, &name)
        .arg("--config")
        .arg(&config)
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    wait_ready(&event, &mut worker);
    let status = terminate(&mut worker);
    let mut log = String::new();
    std::io::Read::read_to_string(&mut worker.stderr.take().unwrap(), &mut log).unwrap();
    assert_eq!(status.code(), Some(0), "{status}: {log}");
    assert!(log.contains("is not connected"), "{log}");
    let _ = std::fs::remove_dir_all(dir);
}
