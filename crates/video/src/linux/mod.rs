//! Linux video backend: libmpv render API drawing through EGL into a Wayland wallpaper window.
//!
//! Wayland has no `wid` embedding, so mpv runs with `vo=libmpv` and a render context
//! ([`render`]) that draws into an EGL window surface ([`egl`]) created on the wallpaper's
//! `wl_surface`. This module applies the mpv option set and starts the render thread.

mod egl;
mod render;

use std::ffi::c_void;
use std::sync::Arc;

use raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};

pub(crate) use render::RenderThread;

use crate::error::{Result, VideoError};
use crate::mpv_ffi::{MpvHandle, MpvLibrary};
use crate::player::{MpvRenderBackend, VideoPlayerConfig};

/// Pre-init mpv options shared with the Windows player (minimal RAM, CPU and startup latency).
/// Each is non-fatal if an older libmpv rejects it.
const TUNING_OPTIONS: [(&str, &str); 23] = [
    ("config", "no"),
    ("load-scripts", "no"),
    ("ytdl", "no"),
    ("osc", "no"),
    ("osd-level", "0"),
    ("input-default-bindings", "no"),
    ("input-vo-keyboard", "no"),
    ("input-cursor", "no"),
    ("cursor-autohide", "no"),
    ("keep-open", "yes"),
    ("image-display-duration", "inf"),
    ("idle", "yes"),
    ("interpolation", "no"),
    ("cache", "no"),
    ("demuxer-max-bytes", "8MiB"),
    ("demuxer-max-back-bytes", "2MiB"),
    ("hr-seek", "no"),
    ("sub", "no"),
    ("audio-display", "no"),
    ("deband", "no"),
    ("scale", "bilinear"),
    ("cscale", "bilinear"),
    ("dscale", "bilinear"),
];

/// Backend options for the render API: `vo=libmpv` and `dither-depth=no`. The hardware decoder is
/// chosen by [`hwdec_for`].
const BACKEND_OPTIONS: [(&str, &str); 2] = [("vo", "libmpv"), ("dither-depth", "no")];

/// Returns the `hwdec` option: VA-API/NVDEC decoding with EGL interop where the driver allows
/// (`auto-safe`, with a software fallback), or `no` for the `software` backend. The other
/// Windows-only `MpvRenderBackend` variants (D3D11 modes) are ignored on Linux.
const fn hwdec_for(backend: MpvRenderBackend) -> &'static str {
    match backend {
        MpvRenderBackend::SoftwareFallback => "no",
        _ => "auto-safe",
    }
}

/// First libmpv client API major version whose `mpv_opengl_init_params` has exactly two fields.
///
/// mpv 0.34.x (client API 1.109) still declared a third, deprecated `extra_exts` field that libmpv
/// reads; mpv 0.35.0 (client API 2.0) removed it, which is the layout declared in `mpv_ffi`. The
/// loader already rejects other majors, so this guard documents and enforces the requirement of
/// the render path itself.
const MIN_RENDER_API_MAJOR: u64 = 2;

/// Returns `true` when a libmpv with this client API version can take our render parameters.
fn render_api_version_supported(major: u64, _minor: u64) -> bool {
    major >= MIN_RENDER_API_MAJOR
}

/// Extracts the `wl_display*` and `wl_surface*` from raw window handles.
fn wayland_pointers<W>(window: &W) -> Result<(*mut c_void, *mut c_void)>
where
    W: HasWindowHandle + HasDisplayHandle + ?Sized,
{
    let display = window
        .display_handle()
        .map_err(|e| VideoError::Render(format!("no display handle: {e}")))?
        .as_raw();
    let surface = window
        .window_handle()
        .map_err(|e| VideoError::Render(format!("no window handle: {e}")))?
        .as_raw();
    match (display, surface) {
        (RawDisplayHandle::Wayland(display), RawWindowHandle::Wayland(surface)) => {
            Ok((display.display.as_ptr(), surface.surface.as_ptr()))
        }
        _ => Err(VideoError::Unsupported("non-Wayland window handle")),
    }
}

/// Creates and initializes an mpv core in render-API mode and starts its render thread.
///
/// # Safety
///
/// The window behind `window` (its `wl_surface` and `wl_display`) must outlive the returned
/// thread handle, which is also true of the mpv handle: both must be dropped before the window.
pub(crate) unsafe fn attach<W>(
    lib: &Arc<MpvLibrary>,
    window: &W,
    width: u32,
    height: u32,
    config: &VideoPlayerConfig,
) -> Result<(MpvHandle, RenderThread)>
where
    W: HasWindowHandle + HasDisplayHandle + ?Sized,
{
    let (api_major, api_minor) = lib.api_version();
    if !render_api_version_supported(api_major, api_minor) {
        return Err(VideoError::Unsupported("libmpv older than client API 2.0"));
    }
    if lib.render_api().is_none() {
        return Err(VideoError::Unsupported("libmpv render API"));
    }
    let (wl_display, wl_surface) = wayland_pointers(window)?;
    let handle = lib.create_handle()?;

    for (opt, val) in TUNING_OPTIONS {
        if let Err(err) = handle.set_option_string(opt, val) {
            tracing::debug!(option = opt, value = val, error = %err, "optional mpv tuning skipped");
        }
    }
    for (opt, val) in BACKEND_OPTIONS {
        handle.set_option_string(opt, val)?;
    }
    handle.set_option_string("hwdec", hwdec_for(config.backend))?;
    handle.set_option_string("loop-file", if config.loop_file { "inf" } else { "no" })?;
    handle.set_option_string("mute", if config.muted { "yes" } else { "no" })?;
    let scale = config.scale_mode.mpv_properties();
    handle.set_option_string("keepaspect", scale.keepaspect)?;
    handle.set_option_string("panscan", scale.panscan)?;
    handle.set_option_string("video-unscaled", scale.video_unscaled)?;
    handle.initialize()?;

    let _ = handle.set_property_f64("volume", config.volume.clamp(0.0, 100.0));
    let speed = config.speed.clamp(0.1, 4.0);
    if (speed - 1.0).abs() > f64::EPSILON {
        let _ = handle.set_property_f64("speed", speed);
    }

    // SAFETY: `handle` is initialized. The render thread is joined when the `RenderThread` value
    // is dropped, including on `start`'s error paths (`Drop`), and `handle` is dropped after it:
    // here on error (locals drop in reverse order of declaration) and in `VideoPlayer` through its
    // field order (`render` before `handle`). The Wayland pointers come from the caller's window,
    // which must outlive both (see this function's contract).
    let render = unsafe {
        RenderThread::start(lib, handle.as_raw(), wl_display, wl_surface, width, height)
    }?;
    Ok((handle, render))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_api_needs_client_api_two() {
        assert!(!render_api_version_supported(1, 109));
        assert!(render_api_version_supported(2, 0));
        assert!(render_api_version_supported(2, 7));
    }

    #[test]
    fn backend_options_select_the_render_api_vo_and_safe_hwdec() {
        assert!(BACKEND_OPTIONS.contains(&("vo", "libmpv")));
        assert_eq!(hwdec_for(MpvRenderBackend::default()), "auto-safe");
        assert_eq!(hwdec_for(MpvRenderBackend::GpuD3d11), "auto-safe");
    }

    #[test]
    fn software_backend_disables_hardware_decoding() {
        assert_eq!(hwdec_for(MpvRenderBackend::SoftwareFallback), "no");
    }

    /// Process CPU time (user + system) in clock ticks, from `/proc/self/stat`.
    fn cpu_ticks() -> u64 {
        let stat = std::fs::read_to_string("/proc/self/stat").expect("read /proc/self/stat");
        let after_comm = &stat[stat.rfind(')').expect("comm") + 2..];
        let fields: Vec<&str> = after_comm.split_whitespace().collect();
        fields[11].parse::<u64>().expect("utime") + fields[12].parse::<u64>().expect("stime")
    }

    /// Manual check in an isolated GNOME session, for example:
    ///
    /// ```text
    /// FRAME_TEST_MEDIA=$PWD/tests/fixtures/linux/media/loop-1080p.mp4 \
    ///   linux/scripts/headless-gnome.sh run NAME -- env -u WAYLAND_SOCKET XDG_CURRENT_DESKTOP=GNOME \
    ///   cargo test -p frame-video paused_player_uses_little_cpu -- --ignored --nocapture
    /// ```
    ///
    /// Plays for 10 s, pauses for 10 s and compares the process CPU time. (The "frame stays, not
    /// black" half of the check is a pair of screenshots from the harness helper.)
    #[test]
    #[ignore = "needs an isolated Wayland session with the frame-rust extension and FRAME_TEST_MEDIA"]
    fn paused_player_uses_little_cpu() {
        use std::time::{Duration, Instant};

        use frame_desktop_host::{DesktopHost, DesktopHostConfig};

        use crate::{MpvLibrary, VideoPlayer, VideoPlayerConfig};

        let media = std::env::var("FRAME_TEST_MEDIA").expect("set FRAME_TEST_MEDIA");
        let lib = MpvLibrary::load(None).expect("libmpv");
        let mut host = DesktopHost::new(DesktopHostConfig::default()).expect("desktop host");
        let (width, height) = {
            let monitor = host.windows()[0].monitor();
            (monitor.bounds.width(), monitor.bounds.height())
        };
        let mut player = VideoPlayer::attach_to_window(
            &lib,
            &host.windows()[0],
            width,
            height,
            VideoPlayerConfig::default(),
        )
        .expect("attach");
        player
            .load_file(std::path::Path::new(&media))
            .expect("load");
        let pump = |host: &mut DesktopHost, seconds: u64| {
            let started = Instant::now();
            while started.elapsed() < Duration::from_secs(seconds) {
                host.poll_events(false).expect("poll");
                host.wait_for_events(100);
            }
        };
        let measure = |host: &mut DesktopHost, seconds: u64| {
            let before = cpu_ticks();
            pump(host, seconds);
            (cpu_ticks() - before) as f64 / 100.0 / seconds as f64 * 100.0
        };
        pump(&mut host, 3);
        let playing = measure(&mut host, 10);
        player.set_paused(true).expect("pause");
        assert!(player.is_paused());
        pump(&mut host, 2);
        let paused = measure(&mut host, 10);
        println!("playing {playing:.1} % of one core, paused {paused:.1} %");
        assert!(paused < playing / 2.0, "pausing must cut the CPU use");
        drop(player);
        drop(host);
    }
}
