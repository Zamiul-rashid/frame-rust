//! One-time desktop notification (`org.freedesktop.Notifications.Notify`) for closing the window
//! where no panel shows the tray icon.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

use zbus::zvariant::Value;

/// Marker that the hint was delivered, next to the log directory.
fn marker() -> Option<PathBuf> {
    Some(crate::logs_dir().parent()?.join("close-hint-shown"))
}

fn notify(summary: &str, body: &str) -> zbus::Result<()> {
    let connection = zbus::blocking::connection::Builder::session()?
        .method_timeout(Duration::from_secs(3))
        .build()?;
    let hints = HashMap::from([("desktop-entry", Value::from("io.github.frame_rust.Manager"))]);
    connection.call_method(
        Some("org.freedesktop.Notifications"),
        "/org/freedesktop/Notifications",
        Some("org.freedesktop.Notifications"),
        "Notify",
        &(
            "frame-rust",
            0u32,
            "io.github.frame_rust.Manager",
            summary,
            body,
            Vec::<&str>::new(),
            hints,
            -1i32,
        ),
    )?;
    Ok(())
}

/// Shows the notification unless an earlier run already did. Returns at once.
pub(crate) fn show_close_hint_once(summary: String, body: String) {
    let Some(marker) = marker().filter(|m| !m.exists()) else {
        return;
    };
    let spawned = std::thread::Builder::new()
        .name("frame-notify".into())
        .spawn(move || match notify(&summary, &body) {
            Ok(()) => {
                if let Err(err) = std::fs::write(&marker, "") {
                    tracing::debug!("could not remember the close hint: {err}");
                }
            }
            Err(err) => tracing::debug!("no notification service: {err}"),
        });
    if let Err(err) = spawned {
        tracing::debug!("could not show the close hint: {err}");
    }
}
