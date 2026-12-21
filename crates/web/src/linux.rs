//! Linux web and media wallpaper views.
//!
//! The Windows views embed a `wry` WebView2 child window. Linux has no equivalent for web
//! wallpapers in this slice (WebKitGTK hosting is a later slice), so [`WebWallpaperView`] is
//! uninhabited: `build_for_window` always returns [`WebError::Unsupported`]. [`MediaWallpaperView`]
//! is real: images, GIFs and videos play through `frame-video` (libmpv's render API on EGL).
//! The public methods mirror the Windows types so `frame-tools` compiles unchanged.

use std::collections::BTreeMap;
use std::path::PathBuf;

use frame_video::{MpvLibrary, VideoPlayer, VideoPlayerConfig, VideoScaleMode};
use raw_window_handle::{HasDisplayHandle, HasWindowHandle};
use serde_json::Value;

use crate::error::{Result, WebError};
use crate::host::{WebIpcMessage, WebWallpaperConfig};
use crate::media_host::{MediaWallpaperConfig, is_image_media_path};
use crate::shim::{
    MediaPlaybackState, MediaPropertiesEvent, MediaThumbnailEvent, MediaTimelineEvent,
};

/// Uninhabited Linux stand-in for the WebView2 web wallpaper view; it can never be constructed.
pub struct WebWallpaperView {
    never: std::convert::Infallible,
}

impl Drop for WebWallpaperView {
    /// Never runs (no instance can exist); the impl mirrors the Windows type, which owns a
    /// WebView2 controller, so callers' explicit `drop(view)` stays meaningful.
    fn drop(&mut self) {
        match self.never {}
    }
}

impl WebWallpaperView {
    /// Always fails with [`WebError::Unsupported`]: web wallpapers are not supported on Linux yet.
    pub fn build_for_window<W: HasWindowHandle>(
        _parent_window: &W,
        _config: WebWallpaperConfig,
    ) -> Result<Self> {
        Err(WebError::Unsupported("web wallpaper"))
    }

    /// Resizes the view (unreachable: no instance can exist).
    pub fn resize(&self, _width: u32, _height: u32) -> Result<()> {
        match self.never {}
    }

    /// Pauses or resumes the view (unreachable: no instance can exist).
    pub fn set_paused(&mut self, _paused: bool) -> Result<()> {
        match self.never {}
    }

    /// Returns whether the view is paused (unreachable: no instance can exist).
    #[must_use]
    pub const fn is_paused(&self) -> bool {
        match self.never {}
    }

    /// Returns whether the page registered an audio listener (unreachable: no instance can exist).
    #[must_use]
    pub const fn wants_audio(&self) -> bool {
        match self.never {}
    }

    /// Returns whether the page registered a media listener (unreachable: no instance can exist).
    #[must_use]
    pub const fn wants_media(&self) -> bool {
        match self.never {}
    }

    /// Returns whether a media resync is needed (unreachable: no instance can exist).
    pub const fn take_media_resync_needed(&mut self) -> bool {
        match self.never {}
    }

    /// Mutes or unmutes the view (unreachable: no instance can exist).
    pub fn set_muted(&mut self, _muted: bool) {
        match self.never {}
    }

    /// Binds a folder to a `directory` user property (unreachable: no instance can exist).
    pub fn bind_directory_property(&mut self, _property_name: impl Into<String>, _dir: PathBuf) {
        match self.never {}
    }

    /// Drains queued IPC messages (unreachable: no instance can exist).
    pub fn pump_ipc(&mut self) -> Vec<WebIpcMessage> {
        match self.never {}
    }

    /// Sends updated user properties (unreachable: no instance can exist).
    pub fn apply_user_properties(&self, _props: &BTreeMap<String, Value>) -> Result<()> {
        match self.never {}
    }

    /// Sends general settings (unreachable: no instance can exist).
    pub fn apply_general_properties(&self, _fps: u32, _language: &str) -> Result<()> {
        match self.never {}
    }

    /// Pushes an audio spectrum (unreachable: no instance can exist).
    pub fn push_audio_spectrum(&self, _samples: &[f32; 128]) -> Result<()> {
        match self.never {}
    }

    /// Notifies the media status listener (unreachable: no instance can exist).
    pub fn push_media_status(&self, _enabled: bool) -> Result<()> {
        match self.never {}
    }

    /// Notifies the media properties listener (unreachable: no instance can exist).
    pub fn push_media_properties(&self, _ev: &MediaPropertiesEvent) -> Result<()> {
        match self.never {}
    }

    /// Notifies the media playback listener (unreachable: no instance can exist).
    pub fn push_media_playback(&self, _state: MediaPlaybackState) -> Result<()> {
        match self.never {}
    }

    /// Notifies the media timeline listener (unreachable: no instance can exist).
    pub fn push_media_timeline(&self, _ev: MediaTimelineEvent) -> Result<()> {
        match self.never {}
    }

    /// Notifies the media thumbnail listener (unreachable: no instance can exist).
    pub fn push_media_thumbnail(&self, _ev: &MediaThumbnailEvent) -> Result<()> {
        match self.never {}
    }

    /// Notifies directory file changes (unreachable: no instance can exist).
    pub fn notify_directory_files(
        &self,
        _property_name: &str,
        _files: &[String],
        _removed: bool,
    ) -> Result<()> {
        match self.never {}
    }

    /// Forwards a mouse move into the DOM (unreachable: no instance can exist).
    pub fn forward_mouse_move(&self, _local_x: i32, _local_y: i32) -> Result<()> {
        match self.never {}
    }

    /// Forwards a mouse move with button state into the DOM (unreachable: no instance can exist).
    pub fn forward_mouse_move_with_buttons(
        &self,
        _local_x: i32,
        _local_y: i32,
        _buttons: u8,
    ) -> Result<()> {
        match self.never {}
    }

    /// Forwards a primary mouse button press or release into the DOM (unreachable: no instance
    /// can exist).
    pub fn forward_mouse_button(&self, _local_x: i32, _local_y: i32, _is_down: bool) -> Result<()> {
        match self.never {}
    }

    /// Updates the monitor DPI scale factor (unreachable: no instance can exist).
    pub fn set_dpi_scale(&mut self, _dpi_scale: f32) {
        match self.never {}
    }
}

/// Maps a CSS `object-fit` value to the libmpv scaling mode; unknown values behave like `cover`.
fn scale_mode_for_object_fit(object_fit: &str) -> VideoScaleMode {
    match object_fit {
        "contain" => VideoScaleMode::Fit,
        "fill" => VideoScaleMode::Stretch,
        "none" => VideoScaleMode::Center,
        _ => VideoScaleMode::Fill,
    }
}

/// Maps the `0.0..=1.0` wallpaper volume to mpv's `0..=100` scale.
fn mpv_volume(volume: f64) -> f64 {
    (volume.clamp(0.0, 1.0)) * 100.0
}

/// Linux media wallpaper view: a libmpv player drawing into the wallpaper window.
///
/// Images, animated GIFs and videos all go through mpv (stills stay on screen forever, files
/// loop).
///
/// **Window lifetime:** the view's render thread keeps raw pointers to the window's `wl_surface`
/// and `wl_display`, so the view must be dropped before the window (or desktop host) it was built
/// for. This is a documented contract, not enforced by the type system.
pub struct MediaWallpaperView {
    player: VideoPlayer,
}

impl MediaWallpaperView {
    /// Loads libmpv, attaches a player to `parent_window` and starts playing the media file.
    ///
    /// Unlike the Windows signature this also needs [`HasDisplayHandle`], which every Linux
    /// wallpaper window provides. A missing libmpv is reported as [`WebError::Media`] carrying the
    /// loader's message (including the searched locations).
    pub fn build_for_window<W: HasWindowHandle + HasDisplayHandle>(
        parent_window: &W,
        config: MediaWallpaperConfig,
    ) -> Result<Self> {
        if !config.media_path.is_file() {
            return Err(WebError::EntryNotFound(config.media_path));
        }
        let lib = MpvLibrary::load(None).map_err(|e| WebError::Media(e.to_string()))?;
        let player_config = VideoPlayerConfig {
            scale_mode: scale_mode_for_object_fit(&config.object_fit),
            muted: config.muted || config.volume <= 0.001,
            volume: mpv_volume(config.volume),
            speed: config.speed,
            // Videos and GIFs loop; stills are held by `image-display-duration=inf`.
            loop_file: true,
            ..VideoPlayerConfig::default()
        };
        tracing::info!(
            path = %config.media_path.display(),
            image = is_image_media_path(&config.media_path),
            "starting the Linux media wallpaper"
        );
        let player = VideoPlayer::attach_to_window(
            &lib,
            parent_window,
            config.width,
            config.height,
            player_config,
        )
        .map_err(|e| WebError::Media(e.to_string()))?;
        player
            .load_file(&config.media_path)
            .map_err(|e| WebError::Media(e.to_string()))?;
        Ok(Self { player })
    }

    /// Pauses or resumes playback.
    pub fn set_paused(&mut self, paused: bool) {
        if let Err(err) = self.player.set_paused(paused) {
            tracing::warn!(error = %err, "failed to change the media wallpaper pause state");
        }
    }

    /// Mutes or unmutes playback.
    pub fn set_muted(&mut self, muted: bool) {
        if let Err(err) = self.player.set_muted(muted) {
            tracing::warn!(error = %err, "failed to change the media wallpaper mute state");
        }
    }

    /// Resizes the drawing surface to `width` x `height` physical pixels.
    pub fn resize(&self, width: u32, height: u32) {
        self.player.resize(width, height);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::WebError;
    use raw_window_handle::{HandleError, HasWindowHandle, WindowHandle};
    use std::path::PathBuf;

    struct NoWindow;

    impl HasWindowHandle for NoWindow {
        fn window_handle(&self) -> std::result::Result<WindowHandle<'_>, HandleError> {
            Err(HandleError::Unavailable)
        }
    }

    #[test]
    fn web_view_build_reports_unsupported() {
        let cfg = WebWallpaperConfig {
            root_dir: PathBuf::from("."),
            entry_file: "index.html".to_string(),
            width: 1920,
            height: 1080,
            target_fps: 30,
            language: "en".to_string(),
            project: None,
            devtools: false,
            muted: true,
            render_scale_percent: 100,
            high_perf_gpu: false,
            dpi_scale: 1.0,
        };
        let Err(err) = WebWallpaperView::build_for_window(&NoWindow, cfg);
        assert!(matches!(err, WebError::Unsupported(_)));
    }

    #[test]
    fn object_fit_maps_to_the_mpv_scale_modes() {
        assert_eq!(scale_mode_for_object_fit("cover"), VideoScaleMode::Fill);
        assert_eq!(scale_mode_for_object_fit("contain"), VideoScaleMode::Fit);
        assert_eq!(scale_mode_for_object_fit("fill"), VideoScaleMode::Stretch);
        assert_eq!(scale_mode_for_object_fit("none"), VideoScaleMode::Center);
        assert_eq!(scale_mode_for_object_fit("weird"), VideoScaleMode::Fill);
    }

    #[test]
    fn volume_maps_to_the_mpv_range() {
        assert_eq!(mpv_volume(0.0), 0.0);
        assert_eq!(mpv_volume(0.5), 50.0);
        assert_eq!(mpv_volume(7.0), 100.0);
    }

    #[test]
    fn image_routing_is_unchanged() {
        assert!(is_image_media_path(std::path::Path::new("a/b.PNG")));
        assert!(is_image_media_path(std::path::Path::new("loop.gif")));
        assert!(!is_image_media_path(std::path::Path::new("loop.mp4")));
    }

    #[test]
    fn missing_media_file_is_reported_before_libmpv_is_touched() {
        struct Never;
        impl HasWindowHandle for Never {
            fn window_handle(&self) -> std::result::Result<WindowHandle<'_>, HandleError> {
                Err(HandleError::Unavailable)
            }
        }
        impl HasDisplayHandle for Never {
            fn display_handle(
                &self,
            ) -> std::result::Result<raw_window_handle::DisplayHandle<'_>, HandleError>
            {
                Err(HandleError::Unavailable)
            }
        }
        let cfg = MediaWallpaperConfig {
            media_path: PathBuf::from("/nonexistent/loop.mp4"),
            width: 1920,
            height: 1080,
            object_fit: "cover".to_string(),
            muted: true,
            volume: 0.0,
            speed: 1.0,
        };
        let Err(err) = MediaWallpaperView::build_for_window(&Never, cfg) else {
            panic!("a missing file must fail");
        };
        assert!(matches!(err, WebError::EntryNotFound(_)));
    }

    #[test]
    fn media_error_carries_the_cause() {
        assert_eq!(
            WebError::Media("libmpv missing".to_owned()).to_string(),
            "Media playback error: libmpv missing"
        );
    }

    #[test]
    fn unsupported_error_names_the_feature() {
        assert_eq!(
            WebError::Unsupported("web wallpaper").to_string(),
            "web wallpaper is not supported on Linux yet"
        );
    }
}
