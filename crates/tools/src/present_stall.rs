//! Recovery for a wallpaper window whose swapchain acquire (`vkAcquireNextImageKHR`) keeps timing
//! out on Linux: the compositor stopped taking the `wl_surface`'s commits, so the window is
//! replaced by `DesktopHost::recreate_window`. Does nothing on Windows.

use frame_desktop_host::DesktopHost;

/// Consecutive acquire timeouts before a window is first replaced (each one blocks about 1 s).
#[cfg(target_os = "linux")]
const FIRST_LIMIT: u32 = 3;
/// Upper bound of the limit, which doubles after every replacement that did not help.
#[cfg(target_os = "linux")]
const MAX_LIMIT: u32 = 96;

/// Per-monitor count of consecutive acquire timeouts.
#[cfg(target_os = "linux")]
#[derive(Default)]
pub(crate) struct PresentStalls {
    /// Timeouts since the last frame or replacement, and the count that triggers the next one.
    monitors: std::collections::HashMap<String, (u32, u32)>,
    /// Monitors whose window is due for replacement.
    due: Vec<String>,
}

#[cfg(target_os = "linux")]
impl PresentStalls {
    /// Records the outcome of one present on the monitor `name`.
    pub(crate) fn observe(&mut self, name: &str, outcome: &frame_render::Result<()>) {
        use frame_render::{RenderError, SurfaceAcquireFailure};

        match outcome {
            Ok(()) => {
                self.monitors.remove(name);
            }
            Err(RenderError::SurfaceAcquire(SurfaceAcquireFailure::Timeout)) => {
                let (count, limit) = self
                    .monitors
                    .entry(name.to_owned())
                    .or_insert((0, FIRST_LIMIT));
                *count += 1;
                if *count >= *limit {
                    *count = 0;
                    *limit = (*limit * 2).min(MAX_LIMIT);
                    self.due.push(name.to_owned());
                }
            }
            Err(_) => {}
        }
    }

    /// Replaces the windows that are due, after `drop_surface` has dropped each one's renderer
    /// surface. Returns `true` when the caller must make surfaces for new windows.
    ///
    /// # Errors
    ///
    /// The host could not create a replacement window.
    pub(crate) fn recover(
        &mut self,
        host: &mut DesktopHost,
        mut drop_surface: impl FnMut(&str),
    ) -> Result<bool, String> {
        let due = std::mem::take(&mut self.due);
        for name in &due {
            tracing::warn!(monitor = %name, "presenting keeps timing out; replacing the window");
            drop_surface(name);
            host.recreate_window(name).map_err(|e| e.to_string())?;
        }
        Ok(!due.is_empty())
    }
}

/// Windows stand-in: DXGI swapchains do not stall this way.
#[cfg(not(target_os = "linux"))]
#[derive(Default)]
pub(crate) struct PresentStalls {}

#[cfg(not(target_os = "linux"))]
impl PresentStalls {
    /// Ignores the outcome.
    #[expect(clippy::unused_self, reason = "same signature as the Linux type")]
    pub(crate) fn observe(&mut self, _name: &str, _outcome: &frame_render::Result<()>) {}

    /// Returns `Ok(false)`.
    #[expect(clippy::unused_self, reason = "same signature as the Linux type")]
    pub(crate) fn recover(
        &mut self,
        _host: &mut DesktopHost,
        _drop_surface: impl FnMut(&str),
    ) -> Result<bool, String> {
        Ok(false)
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use frame_render::{RenderError, SurfaceAcquireFailure};

    /// Feeds `n` timeouts and returns after how many of them the monitor became due.
    fn due_after(stalls: &mut PresentStalls, n: u32) -> Vec<u32> {
        let timeout = Err(RenderError::SurfaceAcquire(SurfaceAcquireFailure::Timeout));
        (1..=n)
            .filter(|_| {
                stalls.observe("DP-1", &timeout);
                !std::mem::take(&mut stalls.due).is_empty()
            })
            .collect()
    }

    #[test]
    fn repeated_timeouts_replace_the_window_with_backoff() {
        let mut stalls = PresentStalls::default();
        assert_eq!(due_after(&mut stalls, 21), [3, 9, 21]);
    }

    #[test]
    fn a_presented_frame_resets_the_count() {
        let mut stalls = PresentStalls::default();
        assert_eq!(due_after(&mut stalls, 2), [0u32; 0]);
        stalls.observe("DP-1", &Ok(()));
        assert_eq!(due_after(&mut stalls, 3), [3]);
    }

    #[test]
    fn other_errors_and_monitors_are_not_counted() {
        let mut stalls = PresentStalls::default();
        assert_eq!(due_after(&mut stalls, 2), [0u32; 0]);
        stalls.observe("DP-1", &Err(RenderError::UnsupportedSurface));
        stalls.observe(
            "DP-2",
            &Err(RenderError::SurfaceAcquire(SurfaceAcquireFailure::Timeout)),
        );
        assert!(stalls.due.is_empty());
        assert_eq!(due_after(&mut stalls, 1), [1]);
    }
}
