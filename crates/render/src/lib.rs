//! `wgpu` rendering pipeline, multi-pass effects, render targets, and
//! Wallpaper Engine shader translation via `naga`.

pub mod animated_color;
pub mod assets;
pub mod compare;
pub mod context;
pub mod error;
pub mod live2d;
pub mod particles;
pub mod puppet;
pub mod scene_renderer;
pub mod text;
pub mod texture;
pub mod timeline;
#[cfg_attr(target_os = "linux", path = "linux/video_tex.rs")]
#[cfg_attr(
    not(any(windows, target_os = "linux")),
    path = "video_tex_unsupported.rs"
)]
pub mod video_tex;
pub mod we_shader;

pub use animated_color::{AnimatedColorPipeline, MonitorSurface, MonitorUniformBinding};
pub use assets::SceneAssetSource;
pub use compare::{ImageCompareReport, compare_png_files, compare_rgba_images};
pub use context::{
    AdapterSummary, Dx12PresentationMode, GpuContext, GpuContextConfig, GpuPowerProfile,
    GraphicsBackendPreference,
};
pub use error::{RenderError, Result, SurfaceAcquireFailure};
pub use live2d::{Live2DLoadReport, Live2DRenderer, parse_live2d_bg_color};
pub use particles::ParticleLayer;
pub use scene_renderer::{
    SceneAlignment, SceneLoadReport, SceneMonitorSurface, SceneQualityConfig, SceneRenderer,
};
pub use text::TextQuadRenderer;
pub use texture::GpuTexture;
pub use we_shader::{
    ReflectedSampler, ReflectedUniform, SamplerAnnotation, ShaderTranslateError, TranslatedShader,
    WeShaderStage, extract_sampler_annotations, translate_we_shader, translate_we_shader_pair,
};

/// Returns the crate identifier for smoke testing the workspace layout.
#[must_use]
pub const fn crate_name() -> &'static str {
    "frame-render"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placeholder_smoke_test() {
        assert_eq!(crate_name(), "frame-render");
    }
}
