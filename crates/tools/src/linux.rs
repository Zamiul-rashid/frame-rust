//! Linux pieces of the worker CLI: Wayland monitor diagnostics (`probe-desktop`), the libmpv/EGL
//! `bench-video` runner, the first-frame gate behind `--ready-event` for `run-video`, and the
//! process-group replacement of the Windows `KillOnCloseJob` used to stop `yt-dlp`.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use frame_desktop_host::{
    DesktopHost, DesktopHostConfig, DesktopHostError, PausePolicy, enumerate_monitors,
};
use frame_video::{
    MPV_END_FILE_REASON_ERROR, MpvEventKind, MpvLibrary, MpvRenderBackend, VideoPlayer,
    VideoPlayerConfig,
};
use tracing_subscriber::filter::{LevelFilter, Targets};
use tracing_subscriber::layer::{Layer, SubscriberExt};
use tracing_subscriber::util::SubscriberInitExt;

use crate::{parse_str_flag, parse_u64_flag, resolve_video_input};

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
}
