//! Error types for `frame-video`.

use std::fmt;
use std::path::PathBuf;

/// Errors returned by dynamic `libmpv` loading and video playback operations.
#[derive(Debug)]
pub enum VideoError {
    /// Native video playback is unavailable on this platform.
    #[cfg(not(windows))]
    UnsupportedPlatform,
    /// No system CA certificate bundle was found, so a stream's TLS certificates cannot be
    /// verified.
    #[cfg(not(windows))]
    NoCaBundle,
    /// No `libmpv-2.dll` / `mpv-2.dll` binary could be loaded from any candidate path.
    LibraryNotFound {
        /// Ordered list of locations checked.
        searched: Vec<PathBuf>,
        /// Last dynamic loader error message.
        last_error: String,
    },
    /// A required C symbol was missing from the loaded `libmpv` DLL.
    MissingSymbol {
        /// Exported symbol name.
        symbol: &'static str,
        /// Underlying loader error.
        detail: String,
    },
    /// The loaded `libmpv` client API major version is unsupported (requires ABI v2.x).
    UnsupportedApiVersion {
        /// Major version reported by `mpv_client_api_version() >> 16`.
        major: u64,
        /// Minor version reported by `mpv_client_api_version() & 0xFFFF`.
        minor: u64,
    },
    /// `mpv_create()` returned null.
    CreateFailed,
    /// A `libmpv` C API call returned a negative error code.
    MpvApi {
        /// Operation name (e.g., `mpv_set_option_string(vo)`).
        operation: String,
        /// Raw negative mpv error code.
        code: i32,
        /// Human-readable message from `mpv_error_string(code)`.
        message: String,
    },
    /// A string passed to C contained an interior NUL byte.
    InteriorNul(String),
    /// The target video file does not exist on disk.
    MediaFileNotFound(PathBuf),
    /// The named feature has no implementation on this operating system yet.
    Unsupported(&'static str),
    /// Setting up or running the render backend (EGL surface, mpv render context) failed.
    Render(String),
}

impl fmt::Display for VideoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            #[cfg(not(windows))]
            Self::UnsupportedPlatform => {
                f.write_str("native video playback is unsupported on this platform")
            }
            #[cfg(not(windows))]
            Self::NoCaBundle => f.write_str(
                "no CA certificate bundle was found, so stream certificates cannot be verified; \
                 install your distribution's `ca-certificates` package",
            ),
            #[cfg(windows)]
            Self::LibraryNotFound {
                searched,
                last_error,
            } => {
                writeln!(
                    f,
                    "Could not load LGPL libmpv DLL (`libmpv-2.dll` / `mpv-2.dll`)."
                )?;
                writeln!(
                    f,
                    "Place an LGPL-2.1 build (`-Dgpl=false`) in `third_party/mpv/libmpv-2.dll`, next to the executable, on PATH, or pass `--mpv-dll <path>` / `FRAME_MPV_DLL`."
                )?;
                writeln!(f, "Searched locations:")?;
                for p in searched {
                    writeln!(f, "  - {}", p.display())?;
                }
                write!(f, "Last loader error: {last_error}")
            }
            #[cfg(not(windows))]
            Self::LibraryNotFound {
                searched,
                last_error,
            } => {
                writeln!(f, "Could not load libmpv (`libmpv.so.2` / `libmpv.so`).")?;
                writeln!(
                    f,
                    "Install it (Ubuntu: `sudo apt install libmpv2`), or point `FRAME_MPV_DLL` / `--mpv-dll <path>` at a libmpv shared library."
                )?;
                writeln!(f, "Searched locations:")?;
                for p in searched
                    .iter()
                    .filter(|p| p.extension().is_none_or(|ext| ext != "dll"))
                {
                    writeln!(f, "  - {}", p.display())?;
                }
                write!(f, "Last loader error: {last_error}")
            }
            Self::MissingSymbol { symbol, detail } => {
                write!(
                    f,
                    "Loaded libmpv DLL is missing symbol `{symbol}`: {detail}"
                )
            }
            Self::UnsupportedApiVersion { major, minor } => {
                write!(
                    f,
                    "Unsupported libmpv API version {major}.{minor} (expected 2.x)"
                )
            }
            Self::CreateFailed => write!(f, "mpv_create() returned null"),
            Self::MpvApi {
                operation,
                code,
                message,
            } => write!(f, "libmpv `{operation}` failed (code {code}): {message}"),
            Self::InteriorNul(ctx) => write!(f, "String contained interior NUL byte: {ctx}"),
            Self::MediaFileNotFound(path) => {
                write!(f, "Video media file not found: `{}`", path.display())
            }
            Self::Unsupported(feature) => write!(f, "{feature} is not supported on Linux yet"),
            Self::Render(reason) => write!(f, "Video render backend error: {reason}"),
        }
    }
}

impl std::error::Error for VideoError {}

/// Convenience result alias for `frame-video`.
pub type Result<T> = std::result::Result<T, VideoError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsupported_displays_linux_message() {
        assert_eq!(
            VideoError::Unsupported("x").to_string(),
            "x is not supported on Linux yet"
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn missing_library_message_uses_linux_wording() {
        let text = VideoError::LibraryNotFound {
            searched: vec![
                PathBuf::from("/custom/libmpv.so.2"),
                PathBuf::from("libmpv-2.dll"),
                PathBuf::from("libmpv.so.2"),
            ],
            last_error: "dlopen failed".to_owned(),
        }
        .to_string();
        assert!(text.contains("sudo apt install libmpv2"));
        assert!(text.contains("  - /custom/libmpv.so.2"));
        assert!(text.contains("  - libmpv.so.2"));
        assert!(text.contains("Last loader error: dlopen failed"));
        assert!(!text.contains(".dll"));
        assert!(!text.contains("-Dgpl=false"));
    }

    #[test]
    fn render_error_displays_the_reason() {
        assert_eq!(
            VideoError::Render("no EGL".to_owned()).to_string(),
            "Video render backend error: no EGL"
        );
    }
}
