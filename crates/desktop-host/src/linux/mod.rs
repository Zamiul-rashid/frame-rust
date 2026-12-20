//! Linux desktop host: the Wayland counterpart of the Windows `DesktopHost` public API.
//!
//! [`DesktopHost`], [`WallpaperWindow`], [`DesktopEmbedTarget`] and [`enumerate_monitors`] are
//! real (see `host.rs`, `window.rs`, `monitor.rs`). Windows-only pieces that have no Linux
//! meaning (the system tray, application wallpapers, the synthetic 24H2 host) remain
//! **uninhabited** placeholders in `unsupported.rs`: a private `std::convert::Infallible` field,
//! a constructor returning [`DesktopHostError::Unsupported`], and `match self.never {}` bodies.
//! Free functions return a neutral value or `Unsupported`.

mod backend;
mod gnome;
mod host;
mod monitor;
mod unsupported;
mod wayland;
mod window;

use std::ffi::c_void;
use std::fmt;

use crate::{DesktopHostError, Result};

pub use host::DesktopHost;
pub use monitor::enumerate_monitors;
pub use unsupported::{EmbeddedAppWallpaper, Synthetic24h2Host, SystemTrayIcon};
pub use window::WallpaperWindow;

/// Embedding strategy a Linux desktop host can use to place wallpaper windows behind the shell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmbeddingMode {
    /// A GNOME Shell extension hosts the wallpaper surface inside the compositor.
    GnomeShellExtension,
    /// A `wlr-layer-shell` background-layer surface on wlroots-style compositors.
    WlrLayerShell,
}

/// Opaque native window handle standing in for the Win32 `HWND` field type on Linux.
///
/// It mirrors `HWND`'s shape (a tuple struct over a raw pointer) so call sites that print the
/// handle as an integer keep compiling. No Linux code ever constructs a non-null value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NativeWindowHandle(pub *mut c_void);

/// Resolved target where wallpaper windows are placed on Linux, created by [`DesktopHost`].
#[derive(Debug, Clone)]
pub struct DesktopEmbedTarget {
    /// Selected strategy.
    pub mode: EmbeddingMode,
    /// Parent surface handle; always null on Linux, kept for source compatibility.
    pub parent_hwnd: NativeWindowHandle,
    /// Optional sibling surface to place the wallpaper behind; unused on Linux.
    pub insert_after_hwnd: Option<NativeWindowHandle>,
    /// Diagnostic snapshot captured during probe.
    pub snapshot: DesktopHierarchySnapshot,
}

/// Diagnostic description of how the Linux host places wallpaper windows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesktopHierarchySnapshot {
    /// Human-readable name of the selected backend.
    backend: String,
}

impl DesktopHierarchySnapshot {
    /// Creates a snapshot naming the selected backend.
    pub(crate) fn new(backend: impl Into<String>) -> Self {
        Self {
            backend: backend.into(),
        }
    }
}

impl fmt::Display for DesktopHierarchySnapshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Wayland desktop host, backend: {}", self.backend)
    }
}

/// Lists top-level shell windows; Linux has none, so this returns `(0, Vec::new())`.
#[must_use]
pub fn list_top_level_shell_windows() -> (usize, Vec<(isize, String)>) {
    (0, Vec::new())
}

/// Always returns `Err(Unsupported("desktop hierarchy inspection"))`.
pub fn inspect_desktop_hierarchy() -> Result<DesktopHierarchySnapshot> {
    Err(DesktopHostError::Unsupported(
        "desktop hierarchy inspection",
    ))
}

/// Always returns `Err(Unsupported("desktop embedding"))` until a Linux backend exists.
pub fn probe_and_prepare_desktop() -> Result<DesktopEmbedTarget> {
    Err(DesktopHostError::Unsupported("desktop embedding"))
}

/// No-op: there is no desktop surface to refresh on Linux.
pub fn refresh_desktop_surface(parent_hwnd: NativeWindowHandle) {
    let _ = parent_hwnd;
}

/// Returns `(false, false)`: global left-button polling is not available on Linux yet.
#[must_use]
pub fn poll_left_mouse_button() -> (bool, bool) {
    (false, false)
}

/// Returns `false`: DPI awareness is a Windows process setting with no Linux counterpart.
pub fn enable_per_monitor_dpi_awareness() -> bool {
    false
}

/// No-op: the ready-signal mechanism for Linux workers is decided in a later slice.
pub fn signal_named_event(name: &str) {
    let _ = name;
}

/// No-op: working-set trimming is a Windows memory-manager hint.
pub fn trim_process_working_set() {}

/// No-op: working-set trimming is a Windows memory-manager hint.
pub fn trim_process_tree_working_sets() {}

/// No-op: priority lowering is decided in a later slice.
pub fn lower_process_priority_below_normal() {}

/// No-op: priority lowering is decided in a later slice.
pub fn lower_process_tree_priority_below_normal() {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DesktopHostError, PixelRect};

    #[test]
    fn snapshot_names_the_backend() {
        assert_eq!(
            DesktopHierarchySnapshot::new("GNOME Shell extension").to_string(),
            "Wayland desktop host, backend: GNOME Shell extension"
        );
    }

    #[test]
    fn windows_only_diagnostics_report_unsupported() {
        assert!(matches!(
            probe_and_prepare_desktop(),
            Err(DesktopHostError::Unsupported(_))
        ));
        assert!(matches!(
            inspect_desktop_hierarchy(),
            Err(DesktopHostError::Unsupported(_))
        ));
        assert!(Synthetic24h2Host::create(PixelRect::new(0, 0, 0, 0)).is_err());
        assert!(SystemTrayIcon::new("frame-rust").is_err());
        assert_eq!(list_top_level_shell_windows(), (0, Vec::new()));
        assert_eq!(poll_left_mouse_button(), (false, false));
    }
}
