//! Error types for `frame-web`.

use std::fmt;
use std::path::PathBuf;

/// Errors returned by WebView2 hosting and Wallpaper Engine Web API operations.
#[derive(Debug)]
pub enum WebError {
    /// Entry HTML file or wallpaper root directory does not exist.
    EntryNotFound(PathBuf),
    /// WebView2 / `wry` initialization or runtime error.
    WebView(String),
    /// Failed to serialize a JS API payload.
    Serialization(String),
    /// Feature has no implementation on this platform yet (the payload names the feature).
    Unsupported(&'static str),
    /// The Linux media player (libmpv) could not be loaded or started (the payload is the cause).
    Media(String),
}

impl fmt::Display for WebError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EntryNotFound(p) => write!(f, "Web wallpaper entry not found: `{}`", p.display()),
            Self::WebView(msg) => write!(f, "WebView2 error: {msg}"),
            Self::Serialization(msg) => write!(f, "JS payload serialization error: {msg}"),
            Self::Unsupported(feature) => write!(f, "{feature} is not supported on Linux yet"),
            Self::Media(msg) => write!(f, "Media playback error: {msg}"),
        }
    }
}

impl std::error::Error for WebError {}

/// Convenience result alias for `frame-web`.
pub type Result<T> = std::result::Result<T, WebError>;
