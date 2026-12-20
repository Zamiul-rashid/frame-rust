//! Linux placeholders for the WebView2 web and media wallpaper views.
//!
//! The Windows views embed a `wry` WebView2 child window. Linux has no equivalent in this slice
//! (WebKitGTK hosting is a later slice), so both views are uninhabited: `build_for_window`
//! always returns [`WebError::Unsupported`] and no instance can ever exist. The public methods
//! mirror the Windows types exactly so `frame-tools` compiles unchanged.

use std::collections::BTreeMap;
use std::path::PathBuf;

use raw_window_handle::HasWindowHandle;
use serde_json::Value;

use crate::error::{Result, WebError};
use crate::host::{WebIpcMessage, WebWallpaperConfig};
use crate::media_host::MediaWallpaperConfig;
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
        Err(WebError::Unsupported("web wallpapers"))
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
}

/// Uninhabited Linux stand-in for the WebView2 media wallpaper view; it can never be constructed.
pub struct MediaWallpaperView {
    never: std::convert::Infallible,
}

impl Drop for MediaWallpaperView {
    /// Never runs (no instance can exist); the impl mirrors the Windows type, which owns a
    /// WebView2 controller, so callers' explicit `drop(view)` stays meaningful.
    fn drop(&mut self) {
        match self.never {}
    }
}

impl MediaWallpaperView {
    /// Always fails with [`WebError::Unsupported`]: media wallpapers are not supported on Linux yet.
    pub fn build_for_window<W: HasWindowHandle>(
        _parent_window: &W,
        _config: MediaWallpaperConfig,
    ) -> Result<Self> {
        Err(WebError::Unsupported("media wallpapers"))
    }

    /// Pauses or resumes playback (unreachable: no instance can exist).
    pub fn set_paused(&mut self, _paused: bool) {
        match self.never {}
    }

    /// Mutes or unmutes playback (unreachable: no instance can exist).
    pub fn set_muted(&mut self, _muted: bool) {
        match self.never {}
    }

    /// Resizes the view (unreachable: no instance can exist).
    pub fn resize(&self, _width: u32, _height: u32) {
        match self.never {}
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
        };
        let Err(err) = WebWallpaperView::build_for_window(&NoWindow, cfg);
        assert!(matches!(err, WebError::Unsupported(_)));
    }

    #[test]
    fn media_view_build_reports_unsupported() {
        let cfg = MediaWallpaperConfig {
            media_path: PathBuf::from("loop.mp4"),
            width: 1920,
            height: 1080,
            object_fit: "cover".to_string(),
            muted: true,
            volume: 0.0,
            speed: 1.0,
        };
        let Err(err) = MediaWallpaperView::build_for_window(&NoWindow, cfg);
        assert!(matches!(err, WebError::Unsupported(_)));
    }

    #[test]
    fn unsupported_error_names_the_feature() {
        assert_eq!(
            WebError::Unsupported("web wallpapers").to_string(),
            "web wallpapers is not supported on Linux yet"
        );
    }
}
