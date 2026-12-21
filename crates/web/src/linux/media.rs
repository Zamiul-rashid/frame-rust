//! Linux placeholder for the built-in media player: images, GIFs and videos are played by
//! libmpv (`run-video`), so no WebKitGTK media view exists.

use raw_window_handle::HasWindowHandle;

use crate::error::{Result, WebError};
use crate::media_host::MediaWallpaperConfig;

/// Uninhabited stand-in for the Windows `MediaWallpaperView`.
pub struct MediaWallpaperView {
    never: std::convert::Infallible,
}

impl MediaWallpaperView {
    /// Always returns [`WebError::Unsupported`].
    pub fn build_for_window<W: HasWindowHandle>(
        parent_window: &W,
        config: MediaWallpaperConfig,
    ) -> Result<Self> {
        let _ = (parent_window, config);
        Err(WebError::Unsupported(
            "the built-in media view on Linux (use libmpv)",
        ))
    }

    /// Cannot be called: no value of this type exists.
    pub fn set_paused(&mut self, _paused: bool) {
        match self.never {}
    }

    /// Cannot be called: no value of this type exists.
    pub fn set_muted(&mut self, _muted: bool) {
        match self.never {}
    }

    /// Cannot be called: no value of this type exists.
    pub fn resize(&self, _width: u32, _height: u32) {
        match self.never {}
    }
}
