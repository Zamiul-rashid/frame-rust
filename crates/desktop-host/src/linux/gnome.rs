//! GNOME Shell backend: the D-Bus client of the `frame-rust` Shell extension.
//!
//! The extension owns `io.github.frame_rust.Wallpaper` on the session bus. It places the
//! wallpaper windows and reports the global cursor, which a Wayland client cannot read itself.
//! [`connect_gnome_backend`] verifies that the extension is present with a matching protocol
//! version before any window is mapped (an unadopted window would show up as a normal
//! application window), then keeps the latest `CursorMoved` report on a background thread.
#![cfg_attr(
    not(test),
    expect(dead_code, reason = "wired into the desktop host in a later task")
)]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;

use zbus::blocking::fdo::DBusProxy;
use zbus::blocking::{Connection, Proxy};
use zbus::names::BusName;

use super::backend::{BackendKind, ShellBackend};
use crate::{CursorSnapshot, DesktopHostError, MonitorInfo, Result};

/// Well-known bus name owned by the extension.
const BUS_NAME: &str = "io.github.frame_rust.Wallpaper";
/// Object path of the extension's service object.
const OBJECT_PATH: &str = "/io/github/frame_rust/Wallpaper";
/// Interface carrying `Version`, `GetMonitors`, `CursorMoved` and `MonitorsChanged`.
const INTERFACE: &str = "io.github.frame_rust.Wallpaper1";
/// Protocol version this client speaks.
const PROTOCOL_VERSION: u32 = 1;

/// Rectangle in logical (compositor) coordinates, as the extension reports monitor geometry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LogicalRect {
    /// Left edge.
    pub x: i32,
    /// Top edge.
    pub y: i32,
    /// Width.
    pub width: i32,
    /// Height.
    pub height: i32,
}

/// A monitor's physical description paired with its logical stage rectangle.
///
/// The slice handed to [`cursor_snapshot_from_signal`] must be in the extension's monitor
/// order, because `CursorMoved` identifies the monitor by index.
#[derive(Debug, Clone)]
pub(crate) struct StageMonitor {
    /// Physical-pixel monitor description, as used by the renderer.
    pub info: MonitorInfo,
    /// The same monitor in logical stage coordinates.
    pub logical: LogicalRect,
}

/// Converts a `CursorMoved(x, y, monitor_index)` report into a [`CursorSnapshot`].
///
/// Origins scaled per output overlap under mixed scales, so this never searches by containment:
/// the signal's monitor index selects the monitor. `normalized_xy` is the logical position inside
/// that monitor's logical rectangle, clamped to `[0, 1]`; `local_px` scales it to the monitor's
/// physical size; `screen_xy` is the raw stage position. `over_desktop` is always `true`: the
/// extension reports motion only, so occlusion is unknown. Returns `None` for an index outside
/// `monitors`.
#[must_use]
pub(crate) fn cursor_snapshot_from_signal(
    x: i32,
    y: i32,
    monitor_index: i32,
    monitors: &[StageMonitor],
) -> Option<CursorSnapshot> {
    let monitor = monitors.get(usize::try_from(monitor_index).ok()?)?;
    let logical = monitor.logical;
    let axis = |position: i32, origin: i32, extent: i32| {
        (((position - origin) as f32) / extent.max(1) as f32).clamp(0.0, 1.0)
    };
    let normalized = (
        axis(x, logical.x, logical.width),
        axis(y, logical.y, logical.height),
    );
    let local = |norm: f32, physical: u32| {
        let last = physical.saturating_sub(1) as f32;
        (norm * physical as f32).round().min(last) as i32
    };
    Some(CursorSnapshot {
        monitor_device: monitor.info.device_name.clone(),
        screen_xy: (x, y),
        local_px: (
            local(normalized.0, monitor.info.bounds.width()),
            local(normalized.1, monitor.info.bounds.height()),
        ),
        normalized_xy: normalized,
        over_desktop: true,
    })
}

/// Latest `(x, y, monitor_index)` written by the signal thread.
type CursorSlot = Arc<Mutex<Option<(i32, i32, i32)>>>;

/// Client of the GNOME Shell extension; see the module docs.
///
/// Dropping it closes the bus connection, which ends the signal thread, and joins that thread.
pub(crate) struct GnomeShellBackend {
    cursor: CursorSlot,
    connection: Connection,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl ShellBackend for GnomeShellBackend {
    fn kind(&self) -> BackendKind {
        BackendKind::GnomeShell
    }

    fn latest_cursor(&self) -> Option<(i32, i32, i32)> {
        *self.cursor.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Drop for GnomeShellBackend {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Err(err) = self.connection.clone().close() {
            tracing::warn!(error = %err, "closing the GNOME extension D-Bus connection failed");
        }
        if let Some(worker) = self.worker.take()
            && worker.join().is_err()
        {
            tracing::warn!("the GNOME cursor signal thread panicked");
        }
    }
}

/// Logs why the extension could not be reached and returns the user-facing error.
fn missing(reason: &dyn std::fmt::Display) -> DesktopHostError {
    tracing::warn!(reason = %reason, "GNOME Shell extension is unavailable");
    DesktopHostError::GnomeExtensionMissing
}

/// Connects to the extension on the session bus.
///
/// Checks that [`BUS_NAME`] has an owner and that its `Version` property equals 1, then
/// subscribes to `CursorMoved` (before returning, so no early report is lost) and starts the
/// thread that stores the latest report.
///
/// # Errors
///
/// [`DesktopHostError::GnomeExtensionMissing`] when the session bus is unreachable, the name has
/// no owner, or `Version` differs from 1.
pub(crate) fn connect_gnome_backend() -> Result<GnomeShellBackend> {
    let connection = Connection::session().map_err(|err| missing(&err))?;
    let bus_name = BusName::try_from(BUS_NAME).map_err(|err| missing(&err))?;
    let dbus = DBusProxy::new(&connection).map_err(|err| missing(&err))?;
    if !dbus.name_has_owner(bus_name).map_err(|err| missing(&err))? {
        return Err(missing(&format!(
            "{BUS_NAME} has no owner on the session bus"
        )));
    }
    let proxy =
        Proxy::new(&connection, BUS_NAME, OBJECT_PATH, INTERFACE).map_err(|err| missing(&err))?;
    let version: u32 = proxy.get_property("Version").map_err(|err| missing(&err))?;
    if version != PROTOCOL_VERSION {
        return Err(missing(&format!(
            "extension protocol version {version}, expected {PROTOCOL_VERSION}"
        )));
    }
    let signals = proxy
        .receive_signal("CursorMoved")
        .map_err(|err| missing(&err))?;

    let cursor: CursorSlot = Arc::new(Mutex::new(None));
    let stop = Arc::new(AtomicBool::new(false));
    let worker = {
        let cursor = Arc::clone(&cursor);
        let stop = Arc::clone(&stop);
        std::thread::Builder::new()
            .name("frame-gnome-cursor".to_owned())
            .spawn(move || {
                for message in signals {
                    if stop.load(Ordering::Acquire) {
                        break;
                    }
                    match message.body().deserialize::<(i32, i32, i32)>() {
                        Ok(report) => {
                            *cursor.lock().unwrap_or_else(PoisonError::into_inner) = Some(report);
                        }
                        Err(err) => {
                            tracing::warn!(error = %err, "ignoring a malformed CursorMoved signal");
                        }
                    }
                }
            })
            .map_err(|err| missing(&err))?
    };
    Ok(GnomeShellBackend {
        cursor,
        connection,
        stop,
        worker: Some(worker),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::PixelRect;

    fn stage_monitor(
        name: &str,
        logical: (i32, i32, i32, i32),
        physical: (i32, i32, i32, i32),
    ) -> StageMonitor {
        let bounds = PixelRect::new(physical.0, physical.1, physical.2, physical.3);
        StageMonitor {
            info: MonitorInfo {
                device_name: name.to_owned(),
                handle: 0,
                bounds,
                work_area: bounds,
                dpi_x: 96,
                dpi_y: 96,
                is_primary: false,
            },
            logical: LogicalRect {
                x: logical.0,
                y: logical.1,
                width: logical.2,
                height: logical.3,
            },
        }
    }

    #[test]
    fn centre_of_a_single_monitor_is_half_half() {
        let monitors = [stage_monitor(
            "Meta-0",
            (0, 0, 1920, 1080),
            (0, 0, 1920, 1080),
        )];
        let snapshot = cursor_snapshot_from_signal(960, 540, 0, &monitors).expect("snapshot");
        assert_eq!(snapshot.normalized_xy, (0.5, 0.5));
        assert_eq!(snapshot.local_px, (960, 540));
        assert_eq!(snapshot.screen_xy, (960, 540));
        assert_eq!(snapshot.monitor_device, "Meta-0");
        assert!(snapshot.over_desktop);
    }

    #[test]
    fn mixed_scale_layout_uses_the_signal_monitor_index() {
        // Monitor 0: 2x, logical 960x540 at the origin (physical 1920x1080).
        // Monitor 1: 1x, logical 1920x1080 at x=960 (physical origin 1920 = 960 * 2).
        let monitors = [
            stage_monitor("Meta-0", (0, 0, 960, 540), (0, 0, 1920, 1080)),
            stage_monitor("Meta-1", (960, 0, 1920, 1080), (1920, 0, 3840, 1080)),
        ];
        // Physical-origin containment would claim (1920, 540) for monitor 0's neighbour only by
        // accident; the index decides: logical (1920, 540) is the centre of monitor 1.
        let snapshot = cursor_snapshot_from_signal(1920, 540, 1, &monitors).expect("snapshot");
        assert_eq!(snapshot.monitor_device, "Meta-1");
        assert_eq!(snapshot.normalized_xy, (0.5, 0.5));
        assert_eq!(snapshot.local_px, (960, 540));
        assert_eq!(snapshot.screen_xy, (1920, 540));
        // The 2x monitor: logical (480, 270) is its centre, local pixels use the physical size.
        let snapshot = cursor_snapshot_from_signal(480, 270, 0, &monitors).expect("snapshot");
        assert_eq!(snapshot.normalized_xy, (0.5, 0.5));
        assert_eq!(snapshot.local_px, (960, 540));
    }

    #[test]
    fn positions_outside_the_monitor_are_clamped() {
        let monitors = [stage_monitor(
            "Meta-0",
            (100, 50, 200, 100),
            (100, 50, 300, 150),
        )];
        let snapshot = cursor_snapshot_from_signal(10_000, -10, 0, &monitors).expect("snapshot");
        assert_eq!(snapshot.normalized_xy, (1.0, 0.0));
        assert_eq!(snapshot.local_px, (199, 0));
    }

    #[test]
    fn out_of_range_monitor_index_gives_none() {
        let monitors = [stage_monitor(
            "Meta-0",
            (0, 0, 1920, 1080),
            (0, 0, 1920, 1080),
        )];
        assert!(cursor_snapshot_from_signal(0, 0, 1, &monitors).is_none());
        assert!(cursor_snapshot_from_signal(0, 0, -1, &monitors).is_none());
        assert!(cursor_snapshot_from_signal(0, 0, 0, &[]).is_none());
    }

    /// Manual check, run by `/tmp/frame-linux/s17/run-dbus-tests.sh` inside a private
    /// `dbus-run-session` bus with no service: the name has no owner.
    #[test]
    #[ignore = "needs a private D-Bus session without the extension (see the s17 script)"]
    fn missing_extension_is_reported_on_a_private_bus() {
        assert!(matches!(
            connect_gnome_backend(),
            Err(DesktopHostError::GnomeExtensionMissing)
        ));
    }

    /// Manual check against a mock service on a private bus that owns the name, reports
    /// `Version = 1` and emits `CursorMoved(1920, 540, 1)` repeatedly.
    #[test]
    #[ignore = "needs a private D-Bus session with the mock service (see the s17 script)"]
    fn receives_cursor_reports_from_the_service() {
        let backend = crate::linux::backend::create_backend(BackendKind::GnomeShell)
            .expect("connect to the mock service");
        assert_eq!(backend.kind(), BackendKind::GnomeShell);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while backend.latest_cursor().is_none() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(backend.latest_cursor(), Some((1920, 540, 1)));
        let started = std::time::Instant::now();
        drop(backend);
        let elapsed = started.elapsed();
        println!("drop took {elapsed:?}");
        assert!(elapsed < std::time::Duration::from_secs(2), "drop hung");
    }

    /// Manual check: the mock reports `Version = 2`, so the client must refuse it.
    #[test]
    #[ignore = "needs a private D-Bus session with a version-2 mock service (see the s17 script)"]
    fn wrong_protocol_version_is_rejected() {
        assert!(matches!(
            connect_gnome_backend(),
            Err(DesktopHostError::GnomeExtensionMissing)
        ));
    }
}
