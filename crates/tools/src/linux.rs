//! Linux pieces of the worker CLI: Wayland monitor diagnostics (`probe-desktop`), the libmpv/EGL
//! `bench-video` runner, the first-frame gate behind `--ready-event` for `run-video`, and the
//! process-group replacement of the Windows `KillOnCloseJob` used to stop `yt-dlp`.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::io;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use frame_desktop_host::{
    DesktopHost, DesktopHostConfig, DesktopHostError, PausePolicy, enumerate_monitors,
};
use frame_video::{
    MPV_END_FILE_REASON_ERROR, MpvEventKind, MpvLibrary, MpvRenderBackend, VideoPlayer,
    VideoPlayerConfig,
};
use rustix::process::{Pid, Signal, kill_process_group, set_parent_process_death_signal};
use tracing_subscriber::filter::{LevelFilter, Targets};
use tracing_subscriber::layer::{Layer, SubscriberExt};
use tracing_subscriber::util::SubscriberInitExt;

use crate::{parse_str_flag, parse_u64_flag, resolve_video_input};

/// Error text of `run-app` and of Application wallpapers started through `run-wallpaper`.
pub(crate) const APP_UNSUPPORTED: &str = "Application wallpapers are not supported on Linux: \
     Wayland does not let one program embed another program's window.";

/// Formats a desktop host error, naming the available connectors when `--monitor` is unknown.
pub(crate) fn host_error(err: &DesktopHostError, target: Option<&str>) -> String {
    if matches!(err, DesktopHostError::NoMonitorsFound)
        && let Some(name) = target
        && let Ok(monitors) = enumerate_monitors()
        && monitors.iter().all(|m| m.device_name != name)
    {
        let names: Vec<&str> = monitors.iter().map(|m| m.device_name.as_str()).collect();
        return unknown_monitor_message(name, &names);
    }
    err.to_string()
}

fn unknown_monitor_message(name: &str, available: &[&str]) -> String {
    let list = if available.is_empty() {
        "none".to_string()
    } else {
        available.join(", ")
    };
    format!("unknown monitor `{name}` (connected monitors: {list})")
}

/// `frame-tools probe-desktop`: lists Wayland outputs and the shell backend a worker would use.
///
/// Creating the host checks the GNOME Shell extension; its windows are never painted, so nothing
/// appears on screen.
pub(crate) fn cmd_probe_desktop() -> Result<(), String> {
    for var in ["XDG_CURRENT_DESKTOP", "XDG_SESSION_TYPE", "WAYLAND_DISPLAY"] {
        let value = std::env::var(var).unwrap_or_else(|_| "<unset>".to_string());
        println!("{var}: {value}");
    }
    let monitors = enumerate_monitors().map_err(|e| e.to_string())?;
    println!("Active monitors ({}):", monitors.len());
    for m in &monitors {
        println!(
            "  {} [primary={}] bounds=({}, {})..({}, {}) [{}x{}] scale={:.0}%",
            m.device_name,
            m.is_primary,
            m.bounds.left,
            m.bounds.top,
            m.bounds.right,
            m.bounds.bottom,
            m.bounds.width(),
            m.bounds.height(),
            m.scale_factor() * 100.0
        );
    }
    let host = DesktopHost::new(DesktopHostConfig {
        pause_policy: PausePolicy::disabled(),
        enable_raw_mouse_input: false,
        ..DesktopHostConfig::default()
    })
    .map_err(|e| format!("no usable wallpaper backend: {e}"))?;
    println!("Backend: {:?}", host.embed_target().mode);
    println!("{}", host.embed_target().snapshot);
    println!(
        "Wallpaper windows that would be created: {}",
        host.windows().len()
    );
    Ok(())
}

/// `frame-tools bench-video <path> [--seconds N] [--monitor NAME]`: plays the file on a real
/// wallpaper window with hardware and with software decoding and prints libmpv statistics.
pub(crate) fn cmd_bench_video(args: &[String]) -> Result<(), String> {
    let input = args
        .first()
        .filter(|a| !a.starts_with("--"))
        .ok_or_else(|| "missing <video-or-project-dir> argument for `bench-video`".to_string())?;
    let flag_args = &args[1..];
    let (media_path, _) = resolve_video_input(input)?;
    if !media_path.exists() {
        return Err(format!(
            "video media file not found: `{}`",
            media_path.display()
        ));
    }
    let seconds = parse_u64_flag(flag_args, "--seconds", 3);
    let target = parse_str_flag(flag_args, "--monitor");
    let lib = MpvLibrary::load(parse_str_flag(flag_args, "--mpv-dll").map(Path::new))
        .map_err(|e| e.to_string())?;
    println!(
        "libmpv {}.{} from `{}`, media: `{}`, {seconds}s per case",
        lib.api_version().0,
        lib.api_version().1,
        lib.loaded_path().display(),
        media_path.display()
    );
    for (label, backend) in [
        (
            "A: libmpv/EGL, hwdec=auto-safe",
            MpvRenderBackend::default(),
        ),
        (
            "B: libmpv/EGL, hwdec=no",
            MpvRenderBackend::SoftwareFallback,
        ),
    ] {
        println!("[{label}]");
        let mut host = DesktopHost::new(DesktopHostConfig {
            pause_policy: PausePolicy::disabled(),
            enable_raw_mouse_input: false,
            target_monitor: target.map(str::to_string),
            ..DesktopHostConfig::default()
        })
        .map_err(|e| host_error(&e, target))?;
        let win = host
            .windows()
            .first()
            .ok_or_else(|| "no monitor window".to_string())?;
        let player = VideoPlayer::attach_to_window(
            &lib,
            win,
            win.monitor().bounds.width(),
            win.monitor().bounds.height(),
            VideoPlayerConfig {
                backend,
                muted: true,
                ..VideoPlayerConfig::default()
            },
        )
        .map_err(|e| e.to_string())?;
        player.load_file(&media_path).map_err(|e| e.to_string())?;
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(seconds) {
            let _ = player.drain_events();
            let events = host.poll_events(false).map_err(|e| e.to_string())?;
            if events.quit_requested {
                break;
            }
            host.wait_for_events(100);
        }
        let st = player.query_stats();
        println!(
            "  vo={:?} hwdec={:?} size={:?}x{:?} fps={:?} dropped={:?}",
            st.active_vo,
            st.active_hwdec,
            st.video_width,
            st.video_height,
            st.estimated_fps,
            st.dropped_frames
        );
        drop(player);
        drop(host);
    }
    Ok(())
}

/// The ready event is sent after this long even without a frame, so a slow source cannot keep the
/// previous wallpaper worker alive until the UI's own deadline.
const FIRST_FRAME_TIMEOUT: Duration = Duration::from_secs(8);

/// Holds back `--ready-event` of `run-video` until the first frame is on screen.
pub(crate) struct FirstFrameGate {
    event: Option<String>,
    started: Instant,
    presented: bool,
}

impl FirstFrameGate {
    /// Creates a gate that signals `event` (if any) once every player presented a frame.
    pub(crate) fn new(event: Option<String>) -> Self {
        Self {
            event,
            started: Instant::now(),
            presented: false,
        }
    }

    /// Returns `true` while the caller should keep polling at a short interval.
    #[must_use]
    pub(crate) fn pending(&self) -> bool {
        !self.presented && self.started.elapsed() < FIRST_FRAME_TIMEOUT
    }

    /// Checks the players and signals the event when the first frame is up, or after
    /// [`FIRST_FRAME_TIMEOUT`] without one.
    ///
    /// # Errors
    ///
    /// Fails when libmpv reports before the first frame that it could not play the media.
    pub(crate) fn poll(&mut self, players: &HashMap<String, VideoPlayer>) -> Result<(), String> {
        if self.presented {
            return Ok(());
        }
        for player in players.values() {
            for event in player.drain_events_detailed() {
                if let MpvEventKind::EndFile { reason, error } = event
                    && reason == MPV_END_FILE_REASON_ERROR
                {
                    return Err(format!("libmpv could not play the media (code {error})"));
                }
            }
        }
        self.presented = all_presented(players);
        if (self.presented || self.started.elapsed() >= FIRST_FRAME_TIMEOUT)
            && let Some(event) = self.event.take()
        {
            if !self.presented {
                tracing::warn!("no video frame after 8 s; signaling ready anyway");
            }
            frame_desktop_host::signal_named_event(&event);
        }
        Ok(())
    }
}

/// Returns `true` once every player (at least one) has put a video frame on screen.
pub(crate) fn all_presented(players: &HashMap<String, VideoPlayer>) -> bool {
    !players.is_empty() && players.values().all(VideoPlayer::first_frame_presented)
}

/// Set just before the final error line is printed, so no later log line can follow it.
static LOG_MUTED: AtomicBool = AtomicBool::new(false);

/// Where log lines go: stderr, or nowhere once [`mute_log`] was called.
fn log_writer() -> Box<dyn io::Write> {
    if LOG_MUTED.load(Ordering::Acquire) {
        Box::new(io::sink())
    } else {
        Box::new(io::stderr())
    }
}

/// Parses a `tracing` filter such as `debug` or `frame_video=trace`. Targets the filter does not
/// name stay at `warn` unless it sets a default level itself; an unusable filter means `warn`.
fn log_filter(spec: Option<&str>) -> Targets {
    let filter: Option<Targets> = spec.and_then(|s| s.parse().ok());
    match filter {
        Some(filter) if filter.default_level().is_some() => filter,
        Some(filter) if filter.iter().next().is_some() => filter.with_default(LevelFilter::WARN),
        // `zbus` warns about its own match rules whenever a worker disconnects at exit.
        _ => Targets::new()
            .with_default(LevelFilter::WARN)
            .with_target("zbus", LevelFilter::ERROR),
    }
}

/// Prints worker warnings to stderr (stdout carries telemetry). `FRAME_LOG`, then `RUST_LOG`,
/// override the default `warn` level.
pub(crate) fn init_logging() {
    let spec = std::env::var("FRAME_LOG")
        .or_else(|_| std::env::var("RUST_LOG"))
        .ok();
    let layer = tracing_subscriber::fmt::layer()
        .with_writer(log_writer)
        .with_ansi(false)
        .without_time()
        .with_filter(log_filter(spec.as_deref()));
    // Fails only if a subscriber already exists, which this process never installs elsewhere.
    let _ = tracing_subscriber::registry().with(layer).try_init();
}

/// Stops logging, so that the error printed next stays the last line of stderr.
pub(crate) fn mute_log() {
    LOG_MUTED.store(true, Ordering::Release);
}

/// Puts `cmd` in its own process group and has the kernel kill it if this worker dies.
pub(crate) fn isolate_process_group(cmd: &mut Command) {
    cmd.process_group(0);
    // SAFETY: the closure runs between `fork` and `exec` and only makes the async-signal-safe
    // `prctl(PR_SET_PDEATHSIG)` system call.
    unsafe {
        cmd.pre_exec(|| set_parent_process_death_signal(Some(Signal::KILL)).map_err(Into::into));
    }
}

/// Kills process group `$1` once stdin reaches end of file, which happens when the worker closes
/// the pipe or dies for any reason, `SIGKILL` included.
const WATCHER_SCRIPT: &str = r#"read -r _; kill -s KILL -- "-$1" 2>/dev/null"#;

/// Starts the watcher for `group`, in its own process group so a group kill of the worker misses it.
fn spawn_watcher(group: Pid) -> io::Result<Child> {
    Command::new("/bin/sh")
        .args(["-c", WATCHER_SCRIPT, "frame-group-watcher"])
        .arg(group.as_raw_nonzero().to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
}

/// Linux counterpart of the Windows Job Object: dropping it kills the child's process group, and a
/// small `sh` watcher does the same if the worker is killed before it can.
///
/// The child must have been spawned after [`isolate_process_group`]. A descendant that moves itself
/// to another process group or session escapes both.
#[derive(Debug, Default)]
pub(crate) struct KillOnCloseJob {
    group: Cell<Option<Pid>>,
    watcher: RefCell<Option<Child>>,
}

impl KillOnCloseJob {
    /// Creates an empty job.
    pub(crate) fn create() -> io::Result<Self> {
        Ok(Self::default())
    }

    /// Adopts the process group led by `child`.
    pub(crate) fn assign_child(&self, child: &Child) -> io::Result<()> {
        let group = Pid::from_child(child);
        self.group.set(Some(group));
        let watcher = spawn_watcher(group).inspect_err(|err| {
            tracing::warn!(error = %err, "no watcher; helpers may outlive a killed worker");
        })?;
        *self.watcher.borrow_mut() = Some(watcher);
        Ok(())
    }
}

impl Drop for KillOnCloseJob {
    fn drop(&mut self) {
        if let Some(group) = self.group.take() {
            // `ESRCH` only means every member already exited.
            let _ = kill_process_group(group, Signal::KILL);
        }
        // Killed before its pipe closes, so it never signals a group id that may be reused.
        if let Some(mut watcher) = self.watcher.get_mut().take() {
            let _ = watcher.kill();
            let _ = watcher.wait();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader};

    use super::*;

    #[test]
    fn unknown_monitor_names_the_connected_ones() {
        assert_eq!(
            unknown_monitor_message("DP-9", &["eDP-1", "HDMI-A-1"]),
            "unknown monitor `DP-9` (connected monitors: eDP-1, HDMI-A-1)"
        );
        assert!(unknown_monitor_message("DP-9", &[]).ends_with("none)"));
    }

    #[test]
    fn closing_the_watcher_pipe_kills_the_group() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "sleep 30 & echo started; wait"])
            .stdout(Stdio::piped());
        isolate_process_group(&mut cmd);
        let mut child = cmd.spawn().unwrap();
        let mut watcher = spawn_watcher(Pid::from_child(&child)).unwrap();
        let mut out = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        out.read_line(&mut line).unwrap();
        // What the kernel does with the pipe when the worker is killed.
        drop(watcher.stdin.take());
        let started = Instant::now();
        line.clear();
        assert_eq!(out.read_line(&mut line).unwrap(), 0);
        assert!(started.elapsed() < Duration::from_secs(10));
        assert!(!child.wait().unwrap().success());
        assert!(watcher.wait().unwrap().success());
    }

    #[test]
    fn log_filter_defaults_to_warnings() {
        for spec in [None, Some("not a filter="), Some("frame_video=trace")] {
            let filter = log_filter(spec);
            assert_eq!(filter.default_level(), Some(LevelFilter::WARN), "{spec:?}");
        }
        assert_eq!(
            log_filter(Some("debug")).default_level(),
            Some(LevelFilter::DEBUG)
        );
    }

    #[test]
    fn dropping_the_job_kills_grandchildren() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "sleep 30 & echo started; wait"])
            .stdout(Stdio::piped());
        isolate_process_group(&mut cmd);
        let mut child = cmd.spawn().unwrap();
        let job = KillOnCloseJob::create().unwrap();
        job.assign_child(&child).unwrap();
        let mut out = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        out.read_line(&mut line).unwrap();
        drop(job);
        // The pipe only reaches end of file once the grandchild `sleep` is gone too.
        let started = Instant::now();
        line.clear();
        assert_eq!(out.read_line(&mut line).unwrap(), 0);
        assert!(started.elapsed() < Duration::from_secs(10));
        assert!(!child.wait().unwrap().success());
    }
}
