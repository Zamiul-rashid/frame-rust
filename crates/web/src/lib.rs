//! WebView2 wallpaper host (`wry`) and Wallpaper Engine Web API compatibility layer.

pub mod error;
#[cfg(windows)]
pub mod host;
#[cfg(windows)]
pub mod media_host;
#[cfg(windows)]
pub mod protocol;
pub mod shim;

pub use error::{Result, WebError};
#[cfg(windows)]
pub use host::{WebIpcMessage, WebWallpaperConfig, WebWallpaperView, resolve_web_wallpaper_input};
#[cfg(windows)]
pub use media_host::{
    MEDIA_PROTOCOL_SCHEME, MediaWallpaperConfig, MediaWallpaperView, is_image_media_path,
};
#[cfg(windows)]
pub use protocol::{WALLPAPER_PROTOCOL_SCHEME, build_entry_url};
pub use shim::{MediaPlaybackState, MediaPropertiesEvent, MediaThumbnailEvent, MediaTimelineEvent};

/// Returns the crate identifier for smoke testing the workspace layout.
#[must_use]
pub const fn crate_name() -> &'static str {
    "frame-web"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placeholder_smoke_test() {
        assert_eq!(crate_name(), "frame-web");
    }
}
