//! Wayland output enumeration and scale math for the Linux desktop host.
//!
//! Scales are expressed in 1/120 units, the unit of `wp_fractional_scale_v1`
//! (120 = 100%, 180 = 150%, 240 = 200%). `wl_output` carries no fractional scale, so
//! [`scale_120_for_output`] derives it from the current mode and the logical size that
//! `xdg_output` reports. [`MonitorInfo`] stays in physical pixels, as on Windows.

use smithay_client_toolkit::output::OutputInfo;

use super::wayland::{self, WaylandState};
use crate::{MonitorInfo, PixelRect, Result};

/// Scale denominator used by `wp_fractional_scale_v1`.
const SCALE_UNIT: u64 = 120;
/// Baseline DPI at scale 120, matching [`crate::DEFAULT_DPI`].
const BASE_DPI: u64 = crate::DEFAULT_DPI as u64;

/// Rounds `value * scale_120 / 120` to the nearest integer.
fn scale_round(value: i64, scale_120: u32) -> i64 {
    let scaled = i128::from(value) * i128::from(scale_120);
    let unit = SCALE_UNIT as i128;
    // Round half away from zero so negative multi-monitor origins mirror positive ones.
    let half = if scaled < 0 { -(unit / 2) } else { unit / 2 };
    ((scaled + half) / unit) as i64
}

/// Builds a [`MonitorInfo`] from one output's logical geometry and its scale.
///
/// `device_name` is the connector name, `handle` the `wl_output` global id, and `bounds` the
/// logical rectangle multiplied by `scale_120 / 120` and rounded. `work_area` equals `bounds`
/// (Wayland exposes no taskbar-excluded area) and both DPI values are `96 * scale_120 / 120`.
#[must_use]
#[allow(clippy::too_many_arguments)]
pub(crate) fn monitor_info_from_output(
    connector: &str,
    global_id: u32,
    logical_x: i32,
    logical_y: i32,
    logical_w: i32,
    logical_h: i32,
    scale_120: u32,
    is_primary: bool,
) -> MonitorInfo {
    let left = scale_round(i64::from(logical_x), scale_120);
    let top = scale_round(i64::from(logical_y), scale_120);
    let width = scale_round(i64::from(logical_w), scale_120);
    let height = scale_round(i64::from(logical_h), scale_120);
    let bounds = PixelRect::new(
        left as i32,
        top as i32,
        (left + width) as i32,
        (top + height) as i32,
    );
    let dpi = ((BASE_DPI * u64::from(scale_120) + SCALE_UNIT / 2) / SCALE_UNIT) as u32;
    MonitorInfo {
        device_name: connector.to_owned(),
        handle: global_id as isize,
        bounds,
        work_area: bounds,
        dpi_x: dpi,
        dpi_y: dpi,
        is_primary,
    }
}

/// Returns the swapchain size for a logical surface size: `round(v * scale_120 / 120)`, at least 1.
#[must_use]
pub(crate) fn buffer_size(logical_w: u32, logical_h: u32, scale_120: u32) -> (u32, u32) {
    let scale = |v: u32| scale_round(i64::from(v), scale_120).max(1) as u32;
    (scale(logical_w), scale(logical_h))
}

/// Derives an output's scale in 1/120 units.
///
/// The ratio of the current mode's long side to the logical size's long side gives the
/// fractional scale (the long side is unaffected by 90-degree transforms). Without a current
/// mode or logical size it falls back to the integer `wl_output` scale.
#[must_use]
fn scale_120_for_output(
    mode_size: Option<(i32, i32)>,
    logical_size: Option<(i32, i32)>,
    integer_scale: i32,
) -> u32 {
    let integer_fallback = (integer_scale.max(1) as u32) * SCALE_UNIT as u32;
    let (Some((mode_w, mode_h)), Some((logical_w, logical_h))) = (mode_size, logical_size) else {
        return integer_fallback;
    };
    let mode_long = i64::from(mode_w.max(mode_h));
    let logical_long = i64::from(logical_w.max(logical_h));
    if mode_long <= 0 || logical_long <= 0 {
        return integer_fallback;
    }
    let scale = (mode_long * SCALE_UNIT as i64 + logical_long / 2) / logical_long;
    u32::try_from(scale)
        .ok()
        .filter(|s| *s > 0)
        .unwrap_or(integer_fallback)
}

/// Maps sctk's [`OutputInfo`] to a [`MonitorInfo`], or `None` when the size is unknown.
fn monitor_from_info(info: &OutputInfo, is_primary: bool) -> Option<MonitorInfo> {
    let mode_size = info
        .modes
        .iter()
        .find(|mode| mode.current)
        .map(|mode| mode.dimensions);
    let integer_scale = info.scale_factor.max(1);
    let (logical_x, logical_y) = info.logical_position.unwrap_or(info.location);
    let (logical_w, logical_h) = info
        .logical_size
        .or_else(|| mode_size.map(|(w, h)| (w / integer_scale, h / integer_scale)))?;
    if logical_w <= 0 || logical_h <= 0 {
        return None;
    }
    let scale_120 = scale_120_for_output(mode_size, info.logical_size, integer_scale);
    let connector = info
        .name
        .clone()
        .unwrap_or_else(|| format!("output-{}", info.id));
    Some(monitor_info_from_output(
        &connector, info.id, logical_x, logical_y, logical_w, logical_h, scale_120, is_primary,
    ))
}

/// Lists the compositor's outputs as monitors, in registry order.
///
/// The first output is reported as primary: Wayland has no primary-output concept, and the
/// GNOME extension refines this later.
///
/// # Errors
///
/// Returns [`crate::DesktopHostError::Wayland`] when no Wayland display can be reached.
pub fn enumerate_monitors() -> Result<Vec<MonitorInfo>> {
    let (_conn, _queue, state) = wayland::connect()?;
    Ok(monitors_from_state(&state))
}

/// Maps every output the state knows about to a [`MonitorInfo`], in registry order.
pub(crate) fn monitors_from_state(state: &WaylandState) -> Vec<MonitorInfo> {
    let output_state = state.output_state();
    let mut monitors = Vec::new();
    for output in output_state.outputs() {
        let Some(info) = output_state.info(&output) else {
            tracing::warn!("skipping a Wayland output without published info");
            continue;
        };
        match monitor_from_info(&info, monitors.is_empty()) {
            Some(monitor) => monitors.push(monitor),
            None => tracing::warn!(
                output = info.id,
                "skipping a Wayland output with no usable size"
            ),
        }
    }
    monitors
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::PixelRect;

    #[test]
    fn buffer_size_follows_the_preferred_scale() {
        assert_eq!(buffer_size(1920, 1080, 120), (1920, 1080));
        assert_eq!(buffer_size(1280, 720, 180), (1920, 1080));
        assert_eq!(buffer_size(960, 540, 240), (1920, 1080));
        assert_eq!(buffer_size(1366, 768, 180), (2049, 1152));
    }

    #[test]
    fn monitor_info_scales_logical_bounds_to_physical_pixels() {
        let info = monitor_info_from_output("DP-1", 7, 1280, 0, 1280, 720, 180, false);
        assert_eq!(info.device_name, "DP-1");
        assert_eq!(info.handle, 7);
        assert_eq!(info.bounds, PixelRect::new(1920, 0, 3840, 1080));
        assert_eq!(info.work_area, info.bounds);
        assert_eq!(info.dpi_x, 144);
        assert_eq!(info.dpi_y, 144);
        assert!(!info.is_primary);
    }

    #[test]
    fn scale_is_derived_from_mode_and_logical_size() {
        assert_eq!(
            scale_120_for_output(Some((1920, 1080)), Some((1920, 1080)), 1),
            120
        );
        assert_eq!(
            scale_120_for_output(Some((1920, 1080)), Some((1280, 720)), 2),
            180
        );
        assert_eq!(
            scale_120_for_output(Some((1920, 1080)), Some((960, 540)), 2),
            240
        );
        // Mutter rounds the logical size of 1366x768 at 150% down to 911x512.
        assert_eq!(
            scale_120_for_output(Some((1366, 768)), Some((911, 512)), 2),
            180
        );
        // A rotated output swaps the logical axes but keeps the ratio.
        assert_eq!(
            scale_120_for_output(Some((1920, 1080)), Some((720, 1280)), 2),
            180
        );
    }

    #[test]
    fn scale_falls_back_to_the_integer_output_scale() {
        assert_eq!(scale_120_for_output(None, Some((1280, 720)), 2), 240);
        assert_eq!(scale_120_for_output(Some((1920, 1080)), None, 1), 120);
        assert_eq!(
            scale_120_for_output(Some((1920, 1080)), Some((0, 0)), 1),
            120
        );
    }

    #[test]
    fn negative_origins_round_symmetrically() {
        let info = monitor_info_from_output("HDMI-1", 3, -1280, -10, 1280, 720, 180, true);
        assert_eq!(info.bounds, PixelRect::new(-1920, -15, 0, 1065));
        assert!(info.is_primary);
    }

    /// Manual check against a live compositor: `WAYLAND_DISPLAY=<socket> cargo test -p
    /// frame-desktop-host enumerate_against_live_compositor -- --ignored --nocapture`.
    #[test]
    #[ignore = "needs a running Wayland compositor (WAYLAND_DISPLAY)"]
    fn enumerate_against_live_compositor() {
        let monitors = enumerate_monitors().expect("enumerate monitors");
        assert!(!monitors.is_empty(), "compositor reported no outputs");
        for monitor in &monitors {
            println!("{monitor:?}");
        }
    }
}
