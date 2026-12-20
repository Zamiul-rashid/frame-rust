//! Linux placeholder for embedded MP4 `.tex` video textures (`TEXB0004` with `is_video_mp4`).
//!
//! The Windows decoder uses Media Foundation and D3D11. Linux has no equivalent in this slice,
//! so `VideoTexturePlayer` is uninhabited: [`VideoTexturePlayer::from_mp4_bytes`] always returns
//! `Err`, and the scene loader logs one warning and skips that texture.

use crate::GpuContext;
use crate::texture::GpuTexture;

/// Uninhabited Linux stand-in for the Windows MP4 video texture player; no instance can exist.
pub struct VideoTexturePlayer {
    never: std::convert::Infallible,
}

impl VideoTexturePlayer {
    /// Always fails: embedded MP4 video textures are not supported on Linux yet.
    pub fn from_mp4_bytes(
        _gpu: &GpuContext,
        _mp4_bytes: &[u8],
        _flags_raw: u32,
        _label: &str,
    ) -> Result<(Self, GpuTexture), String> {
        Err("embedded MP4 video textures are not supported on Linux yet".into())
    }

    /// Video frame width in pixels (unreachable: no instance can exist).
    #[must_use]
    pub const fn width(&self) -> u32 {
        match self.never {}
    }

    /// Video frame height in pixels (unreachable: no instance can exist).
    #[must_use]
    pub const fn height(&self) -> u32 {
        match self.never {}
    }

    /// Requests a playback time (unreachable: no instance can exist).
    pub fn request_time(&self, _time_sec: f32) {
        match self.never {}
    }

    /// Uploads the latest frame (unreachable: no instance can exist).
    pub fn upload_ready(
        &self,
        _gpu: &GpuContext,
        _encoder: &mut wgpu::CommandEncoder,
        _target: &GpuTexture,
    ) {
        match self.never {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::GpuContextConfig;

    #[test]
    fn from_mp4_bytes_reports_unsupported() {
        let cfg = GpuContextConfig::default();
        let instance = GpuContext::create_instance(cfg);
        let gpu = GpuContext::new(instance, None, cfg).expect("headless GPU context");

        // The irrefutable `let Err` only compiles while `VideoTexturePlayer` stays uninhabited.
        let Err(err) = VideoTexturePlayer::from_mp4_bytes(&gpu, &[0u8; 64], 0, "test");
        assert!(
            err.contains("not supported on Linux yet"),
            "unexpected error text: {err}"
        );
    }
}
