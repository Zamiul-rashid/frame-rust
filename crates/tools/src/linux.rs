//! Linux pieces of the worker CLI: Wayland monitor diagnostics (`probe-desktop`), the libmpv/EGL
//! `bench-video` runner, the first-frame gate behind `--ready-event` for `run-video`, animated
//! WebP through the web view, and the process-group replacement of the Windows `KillOnCloseJob` used to stop `yt-dlp`.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fs::File;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{self, Read};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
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

/// The Vulkan loader variable that names driver manifests it must not load.
const VULKAN_DRIVERS_DISABLE: &str = "VK_LOADER_DRIVERS_DISABLE";

/// Keeps scene and Live2D wallpapers in low-power mode from opening the NVIDIA GPU of a hybrid
/// laptop: enumerating Vulkan adapters loads NVIDIA's driver, which holds `/dev/nvidia0` open
/// (and the GPU awake) although the integrated GPU renders.
///
/// Does nothing in high performance mode, when the variable is already set, or unless an Intel or
/// AMD GPU drives the boot display and has a Mesa Vulkan driver.
///
/// # Safety
///
/// Changes the environment: call it while the process has only one thread.
pub(crate) unsafe fn leave_nvidia_asleep(high_performance: bool) {
    if high_performance
        || std::env::var_os(VULKAN_DRIVERS_DISABLE).is_some()
        || std::env::var_os("VK_LOADER_DRIVERS_SELECT").is_some()
        || !integrated_gpu_is_primary(Path::new("/sys/class/drm"))
    {
        return;
    }
    let has_mesa_driver = ["intel_icd", "intel_hasvk_icd", "radeon_icd"]
        .iter()
        .any(|name| Path::new(&format!("/usr/share/vulkan/icd.d/{name}.json")).exists());
    if has_mesa_driver {
        // SAFETY: the caller guarantees that no other thread reads the environment.
        unsafe { std::env::set_var(VULKAN_DRIVERS_DISABLE, "*nvidia*") };
    }
}

/// Whether an Intel or AMD GPU is the boot display's GPU (`boot_vga`) under `drm`.
fn integrated_gpu_is_primary(drm: &Path) -> bool {
    let read = |path: PathBuf| std::fs::read_to_string(path).unwrap_or_default();
    std::fs::read_dir(drm)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().starts_with("renderD"))
        .any(|entry| {
            let device = entry.path().join("device");
            matches!(read(device.join("vendor")).trim(), "0x8086" | "0x1002")
                && read(device.join("boot_vga")).trim() == "1"
        })
}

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

/// Whether the monitor saved as the default in the settings can be targeted.
///
/// An undocked laptop, or settings written on Windows, name a monitor that is not connected.
/// `run-wallpaper` then covers the connected monitors instead of failing; an explicit
/// `--monitor` still fails through [`host_error`].
pub(crate) fn saved_monitor_usable(name: &str) -> bool {
    let Ok(monitors) = enumerate_monitors() else {
        return true;
    };
    let names: Vec<&str> = monitors.iter().map(|m| m.device_name.as_str()).collect();
    let usable = monitor_listed(name, &names);
    if !usable {
        tracing::warn!(
            saved = name,
            connected = names.join(", "),
            "the saved default monitor is not connected; showing the wallpaper on all monitors"
        );
    }
    usable
}

/// `true` when `name` is connected, or when there is no monitor to fall back to.
fn monitor_listed(name: &str, available: &[&str]) -> bool {
    available.is_empty() || available.contains(&name)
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
            "A: libmpv/EGL, hardware decoding",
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
/// How long after libmpv reached the end of a file a first frame may still show up.
const END_OF_FILE_GRACE: Duration = Duration::from_secs(2);

/// Holds back `--ready-event` of `run-video` until the first frame is on screen.
pub(crate) struct FirstFrameGate {
    event: Option<String>,
    media: String,
    started: Instant,
    ended: Option<Instant>,
    presented: bool,
}

impl FirstFrameGate {
    /// Creates a gate that signals `event` (if any) once every player presented a frame of
    /// the local file `media`.
    pub(crate) fn new(event: Option<String>, media: &Path) -> Self {
        Self {
            event,
            media: media.display().to_string(),
            started: Instant::now(),
            ended: None,
            presented: false,
        }
    }

    /// Returns `true` while the caller should keep polling at a short interval.
    #[must_use]
    pub(crate) fn pending(&self) -> bool {
        !self.presented && self.started.elapsed() < FIRST_FRAME_TIMEOUT
    }

    /// Checks the players and signals the event when the first frame is up, or after
    /// [`FIRST_FRAME_TIMEOUT`] when only some monitors have one.
    ///
    /// # Errors
    ///
    /// Fails, without signalling, when libmpv reports that it could not play the media, or when
    /// no player has shown a frame by the timeout or shortly after the end of the file. The
    /// media is a local file, so no frame can be expected after that.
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
        if !players.is_empty() && !players.values().any(VideoPlayer::first_frame_presented) {
            if self.ended.is_none() && players.values().any(VideoPlayer::eof_reached) {
                self.ended = Some(Instant::now());
            }
            if self.started.elapsed() >= FIRST_FRAME_TIMEOUT
                || self
                    .ended
                    .is_some_and(|at| at.elapsed() >= END_OF_FILE_GRACE)
            {
                return Err(format!(
                    "no picture can be shown from `{}`: it is damaged, has no video, or uses a \
                     format libmpv cannot decode",
                    self.media
                ));
            }
            return Ok(());
        }
        if (self.presented || self.started.elapsed() >= FIRST_FRAME_TIMEOUT)
            && let Some(event) = self.event.take()
        {
            if !self.presented {
                tracing::warn!("some monitors have no video frame yet; signaling ready anyway");
            }
            frame_desktop_host::signal_named_event(&event);
        }
        Ok(())
    }
}

/// Returns `true` when `path` holds an animated WebP image, which FFmpeg (and so libmpv) cannot
/// decode. The `VP8X` chunk that starts such a file carries an animation flag.
pub(crate) fn is_animated_webp(path: &Path) -> bool {
    let mut header = [0u8; 21];
    File::open(path)
        .and_then(|mut file| file.read_exact(&mut header))
        .is_ok()
        && &header[..4] == b"RIFF"
        && &header[8..16] == b"WEBPVP8X"
        && header[20] & 0x02 != 0
}

/// CSS `object-fit` for a `--scale` value.
fn object_fit(scale: &str) -> &'static str {
    match scale.to_ascii_lowercase().as_str() {
        "fit" => "contain",
        "stretch" => "fill",
        "center" => "none",
        _ => "cover",
    }
}

/// The page showing an animated WebP; `FIT` is the CSS `object-fit`. A paused web view does not
/// stop image animations, so `setPaused` swaps the image for a still copy on a canvas.
const ANIMATED_PAGE: &str = r#"<!DOCTYPE html>
<meta charset="utf-8">
<style>
html, body { margin: 0; height: 100%; background: #000; overflow: hidden }
img, canvas { width: 100%; height: 100%; object-fit: FIT }
canvas { display: none }
</style>
<img id="image" src="image.webp" alt="">
<canvas id="still"></canvas>
<script>
const image = document.getElementById("image");
const still = document.getElementById("still");
function freeze() {
  still.width = image.naturalWidth;
  still.height = image.naturalHeight;
  still.getContext("2d").drawImage(image, 0, 0);
  still.style.display = "block";
  image.style.display = "none";
}
window.wallpaperPropertyListener = {
  setPaused(paused) {
    image.onload = null;
    if (!paused) {
      still.style.display = "none";
      image.style.display = "";
    } else if (image.complete && image.naturalWidth) {
      freeze();
    } else {
      image.onload = freeze;
    }
  }
};
</script>
"#;

/// Writes a one-image web page for the animated WebP `media` below the user cache directory and
/// returns that directory. The image is decoded once first, so that a damaged file is an error
/// instead of an empty page.
pub(crate) fn animated_webp_page(media: &Path, scale: &str) -> Result<PathBuf, String> {
    let fail = |what: &str, err: &dyn std::fmt::Display| {
        format!(
            "cannot show the animated WebP `{}`: {what}: {err}",
            media.display()
        )
    };
    let bytes = std::fs::read(media).map_err(|e| fail("read failed", &e))?;
    image::load_from_memory_with_format(&bytes, image::ImageFormat::WebP)
        .map_err(|e| fail("it is damaged", &e))?;
    let cache = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".cache")))
        .unwrap_or_else(std::env::temp_dir);
    let mut hasher = DefaultHasher::new();
    media.hash(&mut hasher);
    scale.hash(&mut hasher);
    let dir = cache
        .join("frame-rust/animated-webp")
        .join(format!("{:016x}", hasher.finish()));
    std::fs::create_dir_all(&dir).map_err(|e| fail("cannot create the page", &e))?;
    let page = ANIMATED_PAGE.replace("FIT", object_fit(scale));
    // Without a project file the web runner would capture audio and read media information.
    let project = br#"{"type":"web","file":"index.html","general":{"supportsaudioprocessing":false,"supportsmultimedia":false}}"#;
    // Renamed into place: an older worker showing the same file may be reading it.
    for (name, content) in [
        ("image.webp", bytes.as_slice()),
        ("index.html", page.as_bytes()),
        ("project.json", project.as_slice()),
    ] {
        let partial = dir.join(format!("{name}.{}", std::process::id()));
        std::fs::write(&partial, content)
            .and_then(|()| std::fs::rename(&partial, dir.join(name)))
            .map_err(|e| fail("cannot create the page", &e))?;
    }
    Ok(dir)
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
    fn the_nvidia_gpu_is_only_left_out_when_another_gpu_drives_the_boot_display() {
        let root = std::env::temp_dir().join(format!("frame-drm-{}", std::process::id()));
        let gpu = |node: &str, vendor: &str, boot: &str| {
            let device = root.join(node).join("device");
            std::fs::create_dir_all(&device).unwrap();
            std::fs::write(device.join("vendor"), vendor).unwrap();
            std::fs::write(device.join("boot_vga"), boot).unwrap();
        };
        gpu("renderD128", "0x8086\n", "0\n");
        gpu("renderD129", "0x10de\n", "1\n");
        assert!(!super::integrated_gpu_is_primary(&root));
        gpu("renderD128", "0x8086\n", "1\n");
        assert!(super::integrated_gpu_is_primary(&root));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_saved_monitor_that_is_gone_is_not_targeted() {
        assert!(monitor_listed("eDP-1", &["eDP-1", "HDMI-A-1"]));
        assert!(!monitor_listed("HDMI-A-1", &["eDP-1"]));
        assert!(!monitor_listed(r"\\.\DISPLAY1", &["eDP-1"]));
        assert!(monitor_listed("eDP-1", &[]));
    }

    #[test]
    fn only_animated_webp_is_recognized() {
        let dir = std::env::temp_dir().join(format!("frame-webp-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let webp = |flags: u8| {
            let mut bytes = b"RIFF\x20\0\0\0WEBPVP8X\x0a\0\0\0".to_vec();
            bytes.push(flags);
            bytes.resize(40, 0);
            let path = dir.join(format!("{flags}.webp"));
            std::fs::write(&path, bytes).unwrap();
            path
        };
        assert!(is_animated_webp(&webp(0x02)));
        assert!(!is_animated_webp(&webp(0x10)));
        assert!(!is_animated_webp(&dir.join("missing.webp")));
        // A header alone is not a decodable image.
        let error = animated_webp_page(&webp(0x02), "fill").unwrap_err();
        assert!(error.contains("it is damaged"), "{error}");
        let _ = std::fs::remove_dir_all(dir);
    }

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
