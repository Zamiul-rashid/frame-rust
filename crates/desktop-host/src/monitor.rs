//! Multi-monitor enumeration, Per-Monitor V2 DPI helpers, and virtual-to-parent
//! coordinate space mapping.

use std::collections::HashMap;
#[cfg(windows)]
use std::mem::size_of;

#[cfg(windows)]
use windows::Win32::Foundation::{LPARAM, POINT, RECT};
#[cfg(windows)]
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFOEXW, MapWindowPoints,
};
#[cfg(windows)]
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor, MDT_EFFECTIVE_DPI,
    SetProcessDpiAwarenessContext,
};
#[cfg(windows)]
use windows::Win32::UI::WindowsAndMessaging::MONITORINFOF_PRIMARY;
#[cfg(windows)]
use windows::core::BOOL;

#[cfg(windows)]
use crate::error::{DesktopHostError, Result};

/// Standard 100% Windows DPI baseline.
pub const DEFAULT_DPI: u32 = 96;

/// Axis-aligned rectangle in physical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PixelRect {
    /// Left X coordinate (may be negative on multi-monitor layouts).
    pub left: i32,
    /// Top Y coordinate (may be negative on multi-monitor layouts).
    pub top: i32,
    /// Right X coordinate (exclusive).
    pub right: i32,
    /// Bottom Y coordinate (exclusive).
    pub bottom: i32,
}

impl PixelRect {
    /// Creates a new pixel rectangle.
    #[must_use]
    pub const fn new(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self {
            left,
            top,
            right,
            bottom,
        }
    }

    /// Width in physical pixels (clamped to `>= 0`).
    #[must_use]
    pub const fn width(&self) -> u32 {
        let w = self.right - self.left;
        if w > 0 { w as u32 } else { 0 }
    }

    /// Height in physical pixels (clamped to `>= 0`).
    #[must_use]
    pub const fn height(&self) -> u32 {
        let h = self.bottom - self.top;
        if h > 0 { h as u32 } else { 0 }
    }

    /// Returns `true` if `(x, y)` lies within `[left, right) x [top, bottom)`.
    #[must_use]
    pub const fn contains_point(&self, x: i32, y: i32) -> bool {
        x >= self.left && x < self.right && y >= self.top && y < self.bottom
    }

    /// Translates this rectangle from virtual desktop screen coordinates into a
    /// parent window's client coordinate space given the parent's top-left origin
    /// in virtual screen coordinates.
    #[must_use]
    pub const fn relative_to_origin(&self, origin_x: i32, origin_y: i32) -> Self {
        Self {
            left: self.left - origin_x,
            top: self.top - origin_y,
            right: self.right - origin_x,
            bottom: self.bottom - origin_y,
        }
    }

    /// Computes whether `other` covers at least `coverage_ratio` (e.g. `0.99`)
    /// of this rectangle (useful for fullscreen borderless window detection).
    #[must_use]
    pub fn is_covered_by(&self, other: Self, tolerance_px: i32) -> bool {
        other.left <= self.left + tolerance_px
            && other.top <= self.top + tolerance_px
            && other.right >= self.right - tolerance_px
            && other.bottom >= self.bottom - tolerance_px
    }
}

#[cfg(windows)]
impl From<RECT> for PixelRect {
    fn from(r: RECT) -> Self {
        Self {
            left: r.left,
            top: r.top,
            right: r.right,
            bottom: r.bottom,
        }
    }
}

/// Snapshot of one active physical display monitor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MonitorInfo {
    /// Stable Windows display device name (e.g. `\\.\DISPLAY1`).
    pub device_name: String,
    /// Raw `HMONITOR` value stored as `isize` for fast lookup.
    pub handle: isize,
    /// Full monitor bounds in virtual screen physical pixels.
    pub bounds: PixelRect,
    /// Work area (excluding taskbar) in virtual screen physical pixels.
    pub work_area: PixelRect,
    /// Effective horizontal DPI (96 = 100%, 120 = 125%, 144 = 150%, ...).
    pub dpi_x: u32,
    /// Effective vertical DPI.
    pub dpi_y: u32,
    /// Whether this is the primary Windows monitor.
    pub is_primary: bool,
}

impl MonitorInfo {
    /// DPI scale factor relative to 96 DPI (e.g. `1.5` for 150%).
    #[must_use]
    pub fn scale_factor(&self) -> f32 {
        self.dpi_x as f32 / DEFAULT_DPI as f32
    }
}

/// Difference between two monitor snapshots (used for hotplug/DPI/resolution updates).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MonitorTopologyDiff {
    /// Newly connected monitors.
    pub added: Vec<MonitorInfo>,
    /// Monitors whose bounds or DPI changed.
    pub updated: Vec<MonitorInfo>,
    /// Device names of disconnected monitors.
    pub removed: Vec<String>,
}

impl MonitorTopologyDiff {
    /// Computes the minimal set of changes needed to transition from `previous` to `current`.
    #[must_use]
    pub fn compute(previous: &[MonitorInfo], current: &[MonitorInfo]) -> Self {
        let prev_map: HashMap<&str, &MonitorInfo> = previous
            .iter()
            .map(|m| (m.device_name.as_str(), m))
            .collect();
        let curr_map: HashMap<&str, &MonitorInfo> = current
            .iter()
            .map(|m| (m.device_name.as_str(), m))
            .collect();

        let mut added = Vec::new();
        let mut updated = Vec::new();
        let mut removed = Vec::new();

        for monitor in current {
            match prev_map.get(monitor.device_name.as_str()) {
                None => added.push(monitor.clone()),
                Some(old) => {
                    if old.bounds != monitor.bounds
                        || old.dpi_x != monitor.dpi_x
                        || old.dpi_y != monitor.dpi_y
                        || old.is_primary != monitor.is_primary
                    {
                        updated.push(monitor.clone());
                    }
                }
            }
        }

        for old in previous {
            if !curr_map.contains_key(old.device_name.as_str()) {
                removed.push(old.device_name.clone());
            }
        }

        Self {
            added,
            updated,
            removed,
        }
    }

    /// Returns `true` if there are no topology changes.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.updated.is_empty() && self.removed.is_empty()
    }
}

/// Enables `PerMonitorV2` DPI awareness for the current process.
///
/// Must be called before creating any Win32 window. Safe to call multiple times;
/// returns `Ok(true)` if newly enabled or `Ok(false)` if already set by manifest/caller.
#[cfg(windows)]
pub fn enable_per_monitor_dpi_awareness() -> bool {
    // SAFETY: `SetProcessDpiAwarenessContext` is a process-wide configuration call
    // taking the well-known pseudo-handle `DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2`.
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2).is_ok() }
}

/// Enumerates all active physical monitors sorted deterministically (primary first, then by name).
#[cfg(windows)]
pub fn enumerate_monitors() -> Result<Vec<MonitorInfo>> {
    let mut monitors: Vec<MonitorInfo> = Vec::new();
    let ptr = std::ptr::from_mut(&mut monitors).cast::<()>() as isize;

    // SAFETY: `enum_monitor_proc` receives the valid `&mut Vec<MonitorInfo>` pointer
    // for the synchronous duration of `EnumDisplayMonitors`.
    let ok = unsafe { EnumDisplayMonitors(None, None, Some(enum_monitor_proc), LPARAM(ptr)) };
    if !ok.as_bool() {
        return Err(crate::error::last_win32_err("EnumDisplayMonitors"));
    }

    if monitors.is_empty() {
        return Err(DesktopHostError::NoMonitorsFound);
    }

    monitors.sort_by(|a, b| {
        b.is_primary
            .cmp(&a.is_primary)
            .then_with(|| a.device_name.cmp(&b.device_name))
    });

    Ok(monitors)
}

/// Maps a virtual screen `PixelRect` into a Win32 parent window's client coordinate space.
#[cfg(windows)]
pub fn map_screen_rect_to_parent(
    parent: windows::Win32::Foundation::HWND,
    screen_rect: PixelRect,
) -> PixelRect {
    let mut pts = [
        POINT {
            x: screen_rect.left,
            y: screen_rect.top,
        },
        POINT {
            x: screen_rect.right,
            y: screen_rect.bottom,
        },
    ];
    // SAFETY: `pts` is a valid mutable slice of 2 `POINT`s; `None` maps from screen coordinates
    // (`HWND_DESKTOP`) into `parent` client coordinates.
    unsafe {
        let _ = MapWindowPoints(None, Some(parent), &mut pts);
    }
    PixelRect::new(pts[0].x, pts[0].y, pts[1].x, pts[1].y)
}

#[cfg(windows)]
unsafe extern "system" fn enum_monitor_proc(
    hmonitor: HMONITOR,
    _hdc: HDC,
    _clip_rect: *mut RECT,
    lparam: LPARAM,
) -> BOOL {
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;

    // SAFETY: `info` is properly initialized with `cbSize` set to `size_of::<MONITORINFOEXW>()`.
    let got_info = unsafe { GetMonitorInfoW(hmonitor, (&raw mut info.monitorInfo)).as_bool() };
    if !got_info {
        return BOOL(1);
    }

    let mut dpi_x = DEFAULT_DPI;
    let mut dpi_y = DEFAULT_DPI;
    // SAFETY: `hmonitor` is a valid monitor handle provided by `EnumDisplayMonitors`.
    let _ = unsafe { GetDpiForMonitor(hmonitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) };

    let nul_pos = info
        .szDevice
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(info.szDevice.len());
    let device_name = String::from_utf16_lossy(&info.szDevice[..nul_pos]);
    let is_primary = (info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY) != 0;

    // SAFETY: `lparam` carries the `*mut Vec<MonitorInfo>` created in `enumerate_monitors`,
    // which stays alive and exclusively borrowed for the entire synchronous enumeration.
    let list = unsafe { &mut *(lparam.0 as *mut Vec<MonitorInfo>) };
    list.push(MonitorInfo {
        device_name,
        handle: hmonitor.0 as isize,
        bounds: PixelRect::from(info.monitorInfo.rcMonitor),
        work_area: PixelRect::from(info.monitorInfo.rcWork),
        dpi_x,
        dpi_y,
        is_primary,
    });

    BOOL(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_monitor(name: &str, rect: PixelRect, dpi: u32, primary: bool) -> MonitorInfo {
        MonitorInfo {
            device_name: name.to_string(),
            handle: 1,
            bounds: rect,
            work_area: rect,
            dpi_x: dpi,
            dpi_y: dpi,
            is_primary: primary,
        }
    }

    #[test]
    fn negative_virtual_monitor_maps_to_non_negative_parent_client_coords() {
        // Left monitor sits at x = -1920..0; virtual desktop origin is (-1920, 0).
        let left_mon = PixelRect::new(-1920, 0, 0, 1080);
        let primary_mon = PixelRect::new(0, 0, 2560, 1440);

        let left_in_parent = left_mon.relative_to_origin(-1920, 0);
        let primary_in_parent = primary_mon.relative_to_origin(-1920, 0);

        assert_eq!(left_in_parent, PixelRect::new(0, 0, 1920, 1080));
        assert_eq!(primary_in_parent, PixelRect::new(1920, 0, 4480, 1440));
        assert_eq!(left_in_parent.width(), 1920);
        assert_eq!(left_in_parent.height(), 1080);
        assert_eq!(primary_in_parent.width(), 2560);
        assert_eq!(primary_in_parent.height(), 1440);
    }

    #[test]
    fn topology_diff_detects_add_update_and_remove() {
        let prev = vec![
            sample_monitor("DISPLAY1", PixelRect::new(0, 0, 1920, 1080), 96, true),
            sample_monitor("DISPLAY2", PixelRect::new(1920, 0, 3840, 1080), 120, false),
        ];
        let curr = vec![
            sample_monitor("DISPLAY1", PixelRect::new(0, 0, 1920, 1080), 144, true),
            sample_monitor("DISPLAY3", PixelRect::new(-2560, 0, 0, 1440), 96, false),
        ];

        let diff = MonitorTopologyDiff::compute(&prev, &curr);
        assert_eq!(diff.added.len(), 1);
        assert_eq!(diff.added[0].device_name, "DISPLAY3");
        assert_eq!(diff.updated.len(), 1);
        assert_eq!(diff.updated[0].device_name, "DISPLAY1");
        assert_eq!(diff.updated[0].dpi_x, 144);
        assert_eq!(diff.removed, vec!["DISPLAY2"]);
    }

    #[test]
    fn fullscreen_coverage_check_handles_tolerance() {
        let monitor = PixelRect::new(0, 0, 1920, 1080);
        assert!(monitor.is_covered_by(PixelRect::new(0, 0, 1920, 1080), 2));
        assert!(monitor.is_covered_by(PixelRect::new(-1, -1, 1921, 1081), 2));
        assert!(!monitor.is_covered_by(PixelRect::new(0, 0, 1920, 1040), 2));
    }

    #[cfg(windows)]
    #[test]
    fn enumerate_monitors_finds_at_least_one_display() {
        let monitors = enumerate_monitors().expect("Windows host should report >= 1 monitor");
        assert!(!monitors.is_empty());
        assert!(monitors[0].bounds.width() > 0);
        assert!(monitors[0].bounds.height() > 0);
    }
}
