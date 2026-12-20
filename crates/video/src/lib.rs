//! Hardware-accelerated video wallpaper playback backed by dynamically loaded
//! LGPL-2.1 `libmpv` (`libmpv-2.dll` / `mpv-2.dll`) over native D3D11VA zero-copy.

pub mod error;
#[cfg(target_os = "linux")]
mod linux;
pub mod mpv_ffi;
pub mod player;
pub mod scaling;

pub use error::{Result, VideoError};
pub use mpv_ffi::{MpvHandle, MpvLibrary, candidate_mpv_dll_paths};
pub use player::{MpvRenderBackend, VideoPlaybackStats, VideoPlayer, VideoPlayerConfig};
pub use scaling::{MpvScalingOptions, VideoScaleMode};

/// Returns the crate identifier for smoke testing the workspace layout.
#[must_use]
pub const fn crate_name() -> &'static str {
    "frame-video"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placeholder_smoke_test() {
        assert_eq!(crate_name(), "frame-video");
    }
}
