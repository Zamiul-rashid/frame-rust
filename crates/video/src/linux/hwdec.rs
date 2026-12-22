//! Which hardware decoders libmpv may use: those of the GPU that renders the wallpaper.
//!
//! mpv's `auto-safe` moves on to NVDEC when VA-API has no driver, which on a hybrid laptop
//! wakes the discrete NVIDIA GPU and fills its memory. The GPU is therefore identified first
//! (its DRM render node and the PCI vendor in `/sys/class/drm/<node>/device/vendor`), and CUDA
//! is only offered when NVIDIA renders or high performance mode asks for it.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use super::ao_watch::{Watch, wait};
use crate::mpv_ffi::BorrowedHandle;

/// The user asked for the discrete GPU ([`crate::set_high_performance`]).
static HIGH_PERFORMANCE: AtomicBool = AtomicBool::new(false);

/// Records the high performance setting for players created afterwards.
pub(crate) fn set_high_performance(enabled: bool) {
    HIGH_PERFORMANCE.store(enabled, Ordering::Relaxed);
}

/// PCI vendor of a GPU.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Vendor {
    Intel,
    Amd,
    Nvidia,
    /// Virtual machine GPUs and anything else.
    Other,
}

impl Vendor {
    /// Parses a sysfs `vendor` file (`0x8086\n`).
    fn from_sysfs(text: &str) -> Self {
        match text.trim() {
            "0x8086" => Self::Intel,
            "0x1002" => Self::Amd,
            "0x10de" => Self::Nvidia,
            _ => Self::Other,
        }
    }
}

/// A GPU: its DRM render node and vendor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Gpu {
    pub(crate) node: PathBuf,
    pub(crate) vendor: Vendor,
}

impl Gpu {
    /// The GPU behind a render node such as `/dev/dri/renderD128`.
    pub(crate) fn from_node(node: PathBuf) -> Option<Self> {
        let name = node.file_name()?;
        let vendor =
            std::fs::read_to_string(Path::new("/sys/class/drm").join(name).join("device/vendor"))
                .ok()?;
        Some(Self {
            vendor: Vendor::from_sysfs(&vendor),
            node,
        })
    }
}

/// Every GPU with a render node, in node order.
fn gpus() -> Vec<Gpu> {
    let mut nodes: Vec<PathBuf> = std::fs::read_dir("/dev/dri")
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with("renderD"))
        })
        .collect();
    nodes.sort();
    nodes.into_iter().filter_map(Gpu::from_node).collect()
}

/// The GPU expected to render when there is no GL context to ask: NVIDIA in high performance
/// mode or when it is the only one, otherwise the first other GPU (the low-power one).
fn expected(gpus: &[Gpu], high_performance: bool) -> Option<&Gpu> {
    let nvidia = gpus.iter().find(|gpu| gpu.vendor == Vendor::Nvidia);
    let other = gpus.iter().find(|gpu| gpu.vendor != Vendor::Nvidia);
    if high_performance {
        nvidia.or(other)
    } else {
        other.or(nvidia)
    }
}

/// The decoders to offer libmpv.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Decoders {
    /// The `hwdec` list for a player that draws with GL.
    pub(crate) window: &'static str,
    /// The `gpu-hwdec-interop` of that player. With `auto` the render API loads every interop
    /// up front, and the CUDA one opens the NVIDIA GPU whatever `hwdec` says.
    pub(crate) interop: &'static str,
    /// The `hwdec` list for frames that are copied back to CPU memory.
    pub(crate) copy: &'static str,
    /// The `vaapi-device` of the `-copy` decoder.
    pub(crate) vaapi_device: Option<PathBuf>,
}

/// Chooses the decoders for a wallpaper rendered by `render`.
fn choose(render: Option<&Gpu>, high_performance: bool) -> Decoders {
    let any = |window, interop, copy, vaapi_device| Decoders {
        window,
        interop,
        copy,
        vaapi_device,
    };
    match render {
        // NVDEC first, also when another GPU composites the frames.
        _ if high_performance => any(
            "nvdec,nvdec-copy,auto-safe",
            "auto",
            "nvdec-copy,auto-copy-safe",
            None,
        ),
        Some(gpu) if matches!(gpu.vendor, Vendor::Intel | Vendor::Amd) => any(
            "vaapi,vaapi-copy",
            "vaapi",
            "vaapi-copy",
            Some(gpu.node.clone()),
        ),
        _ => any("auto-safe", "auto", "vaapi-copy,auto-copy-safe", None),
    }
}

/// The decoders for a window whose GL context lives on `render_node`, when EGL told.
pub(crate) fn for_window(render_node: Option<PathBuf>) -> (Option<Gpu>, Decoders) {
    let high = HIGH_PERFORMANCE.load(Ordering::Relaxed);
    let gpu = render_node
        .and_then(Gpu::from_node)
        .or_else(|| expected(&gpus(), high).cloned());
    let decoders = choose(gpu.as_ref(), high);
    (gpu, decoders)
}

/// The decoders for frames decoded without a window.
pub(crate) fn for_software_frames() -> (Option<Gpu>, Decoders) {
    for_window(None)
}

/// The warning for a video that ends up decoded on the CPU, naming the packages that would help.
pub(crate) fn software_warning(vendor: Option<Vendor>) -> &'static str {
    match vendor {
        Some(Vendor::Intel) => {
            "decoding video on the CPU: the Intel GPU has no VA-API decoder for it; install \
             intel-media-va-driver-non-free (AV1) or intel-media-va-driver, i965-va-driver for \
             GPUs older than Broadwell"
        }
        Some(Vendor::Amd) => {
            "decoding video on the CPU: the AMD GPU has no VA-API decoder for it; the drivers \
             are in the mesa-libgallium package"
        }
        Some(Vendor::Nvidia) => {
            "decoding video on the CPU: NVDEC is not usable for it; check that the \
             libnvidia-decode package of the installed driver is present"
        }
        Some(Vendor::Other) | None => "decoding video on the CPU: no hardware decoder for it",
    }
}

/// Codecs some GPU can decode. Pictures and GIFs are decoded on the CPU by design.
const HARDWARE_CODECS: [&str; 7] = ["h264", "hevc", "vp8", "vp9", "av1", "mpeg2video", "vc1"];

/// How long after the first decoded frame mpv has settled on a decoder.
const SETTLE: Duration = Duration::from_secs(2);

/// Logs the CPU decoding warning once per process.
pub(crate) fn warn_software(vendor: Option<Vendor>, codec: &str) {
    static WARNED: AtomicBool = AtomicBool::new(false);
    if !WARNED.swap(true, Ordering::Relaxed) {
        tracing::warn!(codec, "{}", software_warning(vendor));
    }
}

/// Waits for the player's first video, then warns if it is decoded on the CPU.
pub(super) fn watch_decoder(mpv: BorrowedHandle, vendor: Option<Vendor>) -> Option<Watch> {
    Watch::spawn("frame-video-decoder", move |stop| {
        while wait(stop, Duration::from_millis(500)) {
            if mpv
                .get_property_string("video-params/pixelformat")
                .is_none()
            {
                continue;
            }
            if !wait(stop, SETTLE) {
                return;
            }
            let codec = mpv.get_property_string("video-format").unwrap_or_default();
            let decoder = mpv.get_property_string("hwdec-current");
            match decoder.as_deref() {
                None | Some("" | "no") => {
                    if HARDWARE_CODECS.contains(&codec.as_str()) {
                        warn_software(vendor, &codec);
                    }
                }
                Some(decoder) => tracing::info!(decoder, codec, "hardware video decoding"),
            }
            return;
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gpu(node: &str, vendor: Vendor) -> Gpu {
        Gpu {
            node: node.into(),
            vendor,
        }
    }

    #[test]
    fn a_hybrid_laptop_never_offers_cuda_in_low_power_mode() {
        let gpus = [
            gpu("/dev/dri/renderD128", Vendor::Nvidia),
            gpu("/dev/dri/renderD129", Vendor::Intel),
        ];
        let render = expected(&gpus, false).unwrap();
        assert_eq!(render.vendor, Vendor::Intel);
        let decoders = choose(Some(render), false);
        assert_eq!(decoders.window, "vaapi,vaapi-copy");
        assert_eq!(decoders.interop, "vaapi");
        assert_eq!(decoders.copy, "vaapi-copy");
        assert_eq!(
            decoders.vaapi_device.as_deref(),
            Some(render.node.as_path())
        );
    }

    #[test]
    fn nvidia_alone_and_high_performance_use_nvdec() {
        let alone = [gpu("/dev/dri/renderD128", Vendor::Nvidia)];
        assert_eq!(choose(expected(&alone, false), false).window, "auto-safe");

        let hybrid = [
            gpu("/dev/dri/renderD128", Vendor::Intel),
            gpu("/dev/dri/renderD129", Vendor::Nvidia),
        ];
        assert_eq!(expected(&hybrid, true).unwrap().vendor, Vendor::Nvidia);
        assert!(choose(Some(&hybrid[0]), true).window.starts_with("nvdec,"));
    }

    #[test]
    fn vendors_and_warnings() {
        assert_eq!(Vendor::from_sysfs("0x8086\n"), Vendor::Intel);
        assert_eq!(Vendor::from_sysfs("0x1002"), Vendor::Amd);
        assert_eq!(Vendor::from_sysfs("0x1af4"), Vendor::Other);
        assert!(software_warning(Some(Vendor::Intel)).contains("intel-media-va-driver"));
    }
}
