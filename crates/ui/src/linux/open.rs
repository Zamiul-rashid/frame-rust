//! Desktop shell integration: URIs through `xdg-open`, "show in folder" through
//! `org.freedesktop.FileManager1` with an `xdg-open` fallback. No shell is ever involved and
//! every spawned helper is reaped.

use std::ffi::OsStr;
use std::fmt::Write as _;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

/// Rejects anything but a single-token `steam://` or `https://` URI.
fn validate_uri(uri: &str) -> Result<&str, String> {
    let trimmed = uri.trim();
    if !(trimmed.starts_with("steam://") || trimmed.starts_with("https://")) {
        return Err(format!("refusing unsupported URI scheme `{trimmed}`"));
    }
    if trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("refusing URI containing whitespace or control characters".to_string());
    }
    Ok(trimmed)
}

/// Starts `program target`, reports a failure seen within half a second and reaps the child
/// in the background otherwise (`xdg-open` may live as long as the application it starts).
fn spawn_reaped(program: &str, target: &OsStr) -> Result<(), String> {
    let mut child = Command::new(program)
        .arg(target)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("failed to start {program}: {e}"))?;
    for _ in 0..20 {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(status)) => return Err(format!("{program} failed ({status})")),
            Ok(None) => std::thread::sleep(Duration::from_millis(25)),
            Err(e) => return Err(format!("failed waiting for {program}: {e}")),
        }
    }
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/// Opens a validated `steam://` or `https://` URI with the user's default handler.
pub(crate) fn open_uri(uri: &str) -> Result<(), String> {
    spawn_reaped("xdg-open", OsStr::new(validate_uri(uri)?))
}

/// Opens GNOME Settings on its Displays panel.
pub(crate) fn open_display_settings() -> Result<(), String> {
    spawn_reaped("gnome-control-center", OsStr::new("display"))
}

/// Percent-encodes an absolute path, byte for byte, into a `file://` URI.
fn file_uri(path: &Path) -> String {
    let mut uri = String::from("file://");
    for &b in path.as_os_str().as_bytes() {
        if b.is_ascii_alphanumeric() || b"/-_.~".contains(&b) {
            uri.push(char::from(b));
        } else {
            let _ = write!(uri, "%{b:02X}");
        }
    }
    uri
}

/// Asks the file manager to reveal `path`, selecting it.
fn show_items(path: &Path) -> zbus::Result<()> {
    let connection = zbus::blocking::Connection::session()?;
    connection.call_method(
        Some("org.freedesktop.FileManager1"),
        "/org/freedesktop/FileManager1",
        Some("org.freedesktop.FileManager1"),
        "ShowItems",
        &(vec![file_uri(path)], ""),
    )?;
    Ok(())
}

/// Opens a directory in the file manager, or reveals a file inside its folder.
#[allow(dead_code)] // Called by the Linux shell's "open folder" actions.
pub(crate) fn show_in_folder(path: &Path) -> Result<(), String> {
    if !path.is_absolute() || !path.exists() {
        return Err(format!("folder not found: {}", path.display()));
    }
    if path.is_dir() {
        return spawn_reaped("xdg-open", path.as_os_str());
    }
    let file = path.to_path_buf();
    // D-Bus activation of the file manager can take seconds; never block the caller.
    std::thread::spawn(move || {
        if let Err(err) = show_items(&file) {
            tracing::debug!("FileManager1.ShowItems failed: {err}");
            if let Some(parent) = file.parent()
                && let Err(err) = spawn_reaped("xdg-open", parent.as_os_str())
            {
                tracing::warn!("{err}");
            }
        }
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_clean_steam_and_https_uris_pass() {
        assert_eq!(
            validate_uri(" steam://url/CommunityFilePage/1 "),
            Ok("steam://url/CommunityFilePage/1")
        );
        assert!(validate_uri("https://example.org/a?b=1&c=$(id)").is_ok());
        for bad in [
            "http://example.org",
            "file:///etc/passwd",
            "-h",
            "https://a b",
            "https://a\nb",
            "https://a\0b",
        ] {
            assert!(validate_uri(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn file_uris_encode_spaces_and_non_utf8_bytes() {
        let path = Path::new(OsStr::from_bytes(b"/tmp/a b#%\xff.png"));
        assert_eq!(file_uri(path), "file:///tmp/a%20b%23%25%FF.png");
    }
}
