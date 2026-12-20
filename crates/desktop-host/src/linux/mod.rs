//! Linux placeholders for the Windows desktop host public API.
//!
//! Slice 1 ships no Linux wallpaper backend (the GNOME Shell extension and `wlr-layer-shell`
//! paths arrive with the Wayland slices), so every Windows-semantic type here is **uninhabited**
//! (a private `std::convert::Infallible` field) and its constructor returns
//! [`DesktopHostError::Unsupported`]. Method bodies are `match self.never {}`: no fake values
//! exist, and the real Linux `DesktopHost` and `WallpaperWindow` replace these types later.
//! Free functions return a neutral value or `Unsupported`.

mod unsupported;

use std::collections::HashMap;
use std::convert::Infallible;
use std::ffi::c_void;

use raw_window_handle::{
    DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle, WindowHandle,
};

use crate::{
    CursorSnapshot, DesktopHostConfig, DesktopHostError, EmbeddedWindowInspection, HostFrameEvents,
    MonitorInfo, PauseReason, PixelRect, Result, SurfaceCompositionHint,
};

pub use unsupported::{
    DesktopHierarchySnapshot, EmbeddedAppWallpaper, Synthetic24h2Host, SystemTrayIcon,
};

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

/// Resolved target where wallpaper windows would be placed on Linux.
///
/// Only the uninhabited placeholder types can produce a value, so none exists at runtime in slice 1.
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

/// Multi-monitor desktop host. Uninhabited on Linux: [`DesktopHost::new`] always fails.
#[derive(Debug)]
pub struct DesktopHost {
    never: Infallible,
}

impl Drop for DesktopHost {
    /// Never runs: the type is uninhabited. The impl keeps `drop(..)` meaningful to callers,
    /// as on Windows where these types own OS resources.
    fn drop(&mut self) {
        match self.never {}
    }
}

impl DesktopHost {
    /// Always returns `Err(Unsupported("desktop host"))` until a Linux backend exists.
    pub fn new(config: DesktopHostConfig) -> Result<Self> {
        let _ = config;
        Err(DesktopHostError::Unsupported("desktop host"))
    }

    /// Returns the slice of active per-monitor embedded windows.
    #[must_use]
    pub fn windows(&self) -> &[WallpaperWindow] {
        match self.never {}
    }

    /// Reveals all embedded wallpaper windows created with `start_hidden: true`.
    pub fn reveal_windows(&self) {
        match self.never {}
    }

    /// Returns the active desktop embedding target metadata.
    #[must_use]
    pub const fn embed_target(&self) -> &DesktopEmbedTarget {
        match self.never {}
    }

    /// Returns the last sampled per-monitor pause states.
    #[must_use]
    pub fn pause_states(&self) -> &HashMap<String, PauseReason> {
        match self.never {}
    }

    /// Returns the last sampled cursor position, if any.
    #[must_use]
    pub const fn last_cursor(&self) -> Option<&CursorSnapshot> {
        match self.never {}
    }

    /// Samples the live cursor position directly.
    pub fn sample_cursor_now(&mut self) -> Option<&CursorSnapshot> {
        match self.never {}
    }

    /// Enables background raw mouse input tracking.
    pub fn enable_raw_mouse_input_now(&self) -> Result<()> {
        match self.never {}
    }

    /// Drains latched primary mouse button `(downs, ups)` counters.
    #[must_use]
    pub fn take_raw_left_button_events(&self) -> (u32, u32) {
        match self.never {}
    }

    /// Sleeps until an event arrives or `timeout_ms` elapses.
    pub fn wait_for_events(&self, timeout_ms: u32) {
        let _ = timeout_ms;
        match self.never {}
    }

    /// Drains pending events and reconciles monitor, cursor and pause state.
    pub fn poll_events(&mut self, check_pause_now: bool) -> Result<HostFrameEvents> {
        let _ = check_pause_now;
        match self.never {}
    }
}

/// Per-monitor wallpaper window. Uninhabited on Linux: no constructor succeeds.
#[derive(Debug)]
pub struct WallpaperWindow {
    never: Infallible,
}

impl Drop for WallpaperWindow {
    /// Never runs: the type is uninhabited. The impl keeps `drop(..)` meaningful to callers,
    /// as on Windows where these types own OS resources.
    fn drop(&mut self) {
        match self.never {}
    }
}

impl WallpaperWindow {
    /// Always returns `Err(Unsupported("wallpaper window"))` until a Linux backend exists.
    pub fn create_embedded(
        monitor: MonitorInfo,
        target: &DesktopEmbedTarget,
        composition_hint: SurfaceCompositionHint,
    ) -> Result<Self> {
        Self::create_embedded_with_visibility(monitor, target, composition_hint, true)
    }

    /// Always returns `Err(Unsupported("wallpaper window"))` until a Linux backend exists.
    pub fn create_embedded_with_visibility(
        monitor: MonitorInfo,
        target: &DesktopEmbedTarget,
        composition_hint: SurfaceCompositionHint,
        visible: bool,
    ) -> Result<Self> {
        let _ = (monitor, target, composition_hint, visible);
        Err(DesktopHostError::Unsupported("wallpaper window"))
    }

    /// Returns the native window handle as `isize`.
    #[must_use]
    pub fn hwnd_isize(&self) -> isize {
        match self.never {}
    }

    /// Returns the monitor metadata associated with this window.
    #[must_use]
    pub const fn monitor(&self) -> &MonitorInfo {
        match self.never {}
    }

    /// Returns the window's bounds in parent coordinates.
    #[must_use]
    pub const fn local_rect(&self) -> PixelRect {
        match self.never {}
    }

    /// Fills the window with a solid colour.
    pub fn fill_solid_gdi(&self, r: u8, g: u8, b: u8) -> Result<()> {
        let _ = (r, g, b);
        match self.never {}
    }

    /// Reports live verification state of the embedded window.
    #[must_use]
    pub fn inspect_live_state(&self) -> EmbeddedWindowInspection {
        match self.never {}
    }
}

impl HasWindowHandle for WallpaperWindow {
    fn window_handle(&self) -> std::result::Result<WindowHandle<'_>, HandleError> {
        match self.never {}
    }
}

impl HasDisplayHandle for WallpaperWindow {
    fn display_handle(&self) -> std::result::Result<DisplayHandle<'_>, HandleError> {
        match self.never {}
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

/// Always returns `Err(Unsupported("monitor enumeration"))` until Linux enumeration exists.
pub fn enumerate_monitors() -> Result<Vec<MonitorInfo>> {
    Err(DesktopHostError::Unsupported("monitor enumeration"))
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
    use crate::{DesktopHostConfig, DesktopHostError, PixelRect};

    #[test]
    fn desktop_host_reports_unsupported() {
        let err = DesktopHost::new(DesktopHostConfig::default()).expect_err("must fail");
        assert!(matches!(err, DesktopHostError::Unsupported("desktop host")));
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
        assert!(matches!(
            enumerate_monitors(),
            Err(DesktopHostError::Unsupported(_))
        ));
    }
}
