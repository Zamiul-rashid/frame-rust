//! Live test: a scene wallpaper that starts paused still paints one frame on every monitor.
//!
//! Ignored by default. Run it in an isolated shell, whose system bus is private; the test starts
//! `linux/scripts/dbus-mock-system.py` there to report a low battery:
//!
//! ```sh
//! linux/scripts/headless-gnome.sh start paused --monitor 1920x1080 --monitor 1280x720
//! linux/scripts/headless-gnome.sh run paused -- cargo test -p frame-tools --test linux_paused_start -- --ignored
//! linux/scripts/headless-gnome.sh stop paused
//! ```

#![cfg(target_os = "linux")]

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::Duration;

/// Kills the process when the test ends, also by panic.
struct Owned(Child);

impl Drop for Owned {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn set_mock(name: &str, on: bool) -> bool {
    Command::new("gdbus")
        .args(["call", "--system", "--dest", "local.FrameRustMockSystem"])
        .args(["--object-path", "/mock", "--method"])
        .args(["local.FrameRustMockSystem.Set", name, &on.to_string()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// Surfaces that were given a buffer, and how many times in total.
fn attaches(trace: &Path) -> (HashSet<String>, usize) {
    let text = std::fs::read_to_string(trace).unwrap_or_default();
    let surfaces: Vec<String> = text
        .lines()
        .filter_map(|line| {
            let (head, _) = line.split_once(".attach(wl_buffer")?;
            let surface = &head[head.rfind("wl_surface")?..];
            Some(surface.to_owned())
        })
        .collect();
    (surfaces.iter().cloned().collect(), surfaces.len())
}

#[test]
#[ignore = "needs the isolated headless GNOME shell with two monitors"]
fn a_scene_started_on_battery_paints_every_monitor() {
    let runtime = std::env::var("XDG_RUNTIME_DIR").expect("XDG_RUNTIME_DIR");
    let system_bus = std::env::var("DBUS_SYSTEM_BUS_ADDRESS").expect("private system bus");
    assert_eq!(
        system_bus,
        format!("unix:path={runtime}/system-bus"),
        "refusing to run outside the isolated shell"
    );
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let _mock = Owned(
        Command::new(root.join("linux/scripts/dbus-mock-system.py"))
            .spawn()
            .unwrap(),
    );
    assert!(
        (0..100).any(|_| {
            thread::sleep(Duration::from_millis(50));
            set_mock("battery", true)
        }),
        "the mock did not start"
    );
    assert!(set_mock("saver", true));

    // Default settings: pause on battery saver.
    let dir = PathBuf::from(&runtime).join(format!("paused-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let trace = dir.join("trace");
    let mut worker = Owned(
        Command::new(env!("CARGO_BIN_EXE_frame-tools"))
            .arg("run-wallpaper")
            .arg(root.join("tests/fixtures/linux/scene-nowe"))
            .args(["--no-tray", "--mute", "--fps", "30"])
            .env("XDG_CONFIG_HOME", &dir)
            .env("WAYLAND_DEBUG", "client")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(&trace).unwrap())
            .spawn()
            .unwrap(),
    );
    thread::sleep(Duration::from_secs(5));
    let (surfaces, frames) = attaches(&trace);
    assert_eq!(surfaces.len(), 2, "monitors painted while paused");
    assert_eq!(frames, 2, "one still frame per monitor");
    thread::sleep(Duration::from_secs(2));
    assert_eq!(attaches(&trace).1, frames, "painting went on while paused");

    assert!(set_mock("battery", false));
    thread::sleep(Duration::from_secs(3));
    assert!(attaches(&trace).1 > frames + 10, "did not resume");
    assert!(worker.0.try_wait().unwrap().is_none(), "worker exited");
    let _ = std::fs::remove_dir_all(dir);
}
