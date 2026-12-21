//! The `WebKitWebContext` of one wallpaper folder: its own storage, sandboxed web processes.
//!
//! Web wallpapers are untrusted content, so each folder gets a separate data and cache directory
//! and WebKit's bubblewrap sandbox is enabled before the first web process exists. Where the
//! sandbox cannot start, no wallpaper is loaded unless the user opts out explicitly.

use std::cell::RefCell;
use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Once, OnceLock};
use std::time::{Duration, Instant};

use gtk::glib;
use gtk::glib::object::ObjectExt;
use webkit2gtk::{
    CacheModel, DownloadExt, WebContext, WebContextExt, WebView, WebViewExt, WebsiteDataManager,
};

use crate::error::{Result, WebError};

/// Returns `base/frame-rust/webview-wallpaper/<id>`, falling back to the temporary directory.
fn storage_dir(base: Option<PathBuf>, id: &str) -> PathBuf {
    base.unwrap_or_else(std::env::temp_dir)
        .join("frame-rust")
        .join("webview-wallpaper")
        .join(id)
}

/// Returns the data directory of wallpaper `id`, creating it.
pub(super) fn data_dir(id: &str) -> PathBuf {
    let dir = storage_dir(frame_scene::linux_paths::data_home(), id);
    private_dir(&dir);
    dir
}

/// Setting this to `1` lets web wallpapers run without the sandbox where it cannot start.
const OPT_OUT_VARIABLE: &str = "FRAME_ALLOW_UNSANDBOXED_WEB";

/// Longest the probe may take; it normally needs a few milliseconds.
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// Whether `bwrap` can create the namespaces WebKit's sandbox needs: the same binary and kinds of
/// namespace, so Ubuntu's AppArmor profile for `/usr/bin/bwrap` applies to both.
fn probe(bwrap: &Path, timeout: Duration) -> bool {
    let child = Command::new(bwrap)
        .args(["--unshare-user", "--unshare-pid", "--unshare-net"])
        .args(["--ro-bind", "/", "/", "true"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    let Ok(mut child) = child else {
        return false;
    };
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if start.elapsed() < timeout => {
                std::thread::sleep(Duration::from_millis(2));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

/// Decides whether to enable the sandbox, or to refuse to run at all.
fn sandbox_policy(works: bool, opted_out: bool) -> Result<bool> {
    match (works, opted_out) {
        (true, _) => Ok(true),
        (false, true) => Ok(false),
        (false, false) => Err(WebError::WebView(format!(
            "web wallpapers need the WebKit sandbox: install bubblewrap and xdg-dbus-proxy and \
             allow unprivileged user namespaces (or set {OPT_OUT_VARIABLE}=1 to run them \
             unsandboxed)"
        ))),
    }
}

/// Returns whether to sandbox web processes, probing once per process.
fn sandbox_enabled() -> Result<bool> {
    static WORKS: OnceLock<bool> = OnceLock::new();
    let works = *WORKS.get_or_init(|| {
        // WebKit's own kill switch would silently override `set_sandbox_enabled`.
        std::env::var_os("WEBKIT_DISABLE_SANDBOX_THIS_IS_DANGEROUS").is_none()
            && Path::new("/usr/bin/xdg-dbus-proxy").is_file()
            && probe(Path::new("/usr/bin/bwrap"), PROBE_TIMEOUT)
    });
    let opted_out = std::env::var_os(OPT_OUT_VARIABLE).is_some_and(|v| v == "1");
    let enabled = sandbox_policy(works, opted_out)?;
    static WARNED: Once = Once::new();
    if !enabled {
        WARNED.call_once(|| {
            let message = format!("{OPT_OUT_VARIABLE}=1: web wallpapers run WITHOUT the sandbox");
            tracing::warn!("{message}");
            // `frame-tools` installs no log subscriber.
            eprintln!("Warning: {message}");
        });
    }
    Ok(enabled)
}

/// Creates `dir` (and parents) readable by this user only.
pub(super) fn private_dir(dir: &Path) {
    if let Err(err) = fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
    {
        tracing::warn!(error = %err, dir = %dir.display(), "cannot create a web storage directory");
    }
}

fn new_context(id: &str) -> Result<WebContext> {
    let sandbox = sandbox_enabled()?;
    let data = data_dir(id);
    let cache = storage_dir(frame_scene::linux_paths::cache_home(), id);
    private_dir(&cache);
    let manager = WebsiteDataManager::builder()
        .base_data_directory(data.to_string_lossy().as_ref())
        .base_cache_directory(cache.to_string_lossy().as_ref())
        .build();
    let context = WebContext::builder().website_data_manager(&manager).build();
    // Must precede the first web process.
    if sandbox {
        context.set_sandbox_enabled(true);
    }
    // Assets are local; a browser cache would only duplicate them.
    context.set_cache_model(CacheModel::DocumentViewer);
    context.connect_download_started(|_, download| download.cancel());
    Ok(context)
}

/// Returns a never-loaded web view carrying the context of wallpaper `id`.
///
/// `wry` can only be handed a custom context through a related view. Views of the same folder
/// share one context, and so one storage.
///
/// # Errors
///
/// Fails when the sandbox cannot start and `FRAME_ALLOW_UNSANDBOXED_WEB` is not `1`.
pub(crate) fn seed_view(id: &str) -> Result<WebView> {
    thread_local! {
        static SEEDS: RefCell<HashMap<String, glib::WeakRef<WebView>>> = RefCell::default();
    }
    SEEDS.with_borrow_mut(|seeds| {
        if let Some(seed) = seeds.get(id).and_then(glib::WeakRef::upgrade) {
            return Ok(seed);
        }
        let seed = WebView::builder().web_context(&new_context(id)?).build();
        debug_assert!(seed.context().is_some());
        seeds.insert(id.to_string(), seed.downgrade());
        Ok(seed)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_sandbox_is_fatal_unless_the_user_opts_out() {
        assert!(sandbox_policy(true, false).is_ok_and(|on| on));
        assert!(sandbox_policy(true, true).is_ok_and(|on| on));
        assert!(sandbox_policy(false, true).is_ok_and(|on| !on));
        let message = sandbox_policy(false, false)
            .expect_err("closed")
            .to_string();
        assert!(message.contains("need the WebKit sandbox"));
        assert!(!message.contains('\n'), "must stay one line: {message}");
    }

    #[test]
    fn the_probe_reports_failure_and_never_hangs() {
        let timeout = Duration::from_millis(200);
        assert!(probe(Path::new("/bin/true"), PROBE_TIMEOUT));
        assert!(!probe(Path::new("/bin/false"), timeout));
        assert!(!probe(Path::new("/nonexistent/bwrap"), timeout));
        let dir = std::env::temp_dir().join(format!("frame_web_probe_{}", std::process::id()));
        fs::create_dir_all(&dir).expect("dir");
        let hang = dir.join("hang");
        fs::write(&hang, "#!/bin/sh\nexec sleep 30\n").expect("script");
        fs::set_permissions(&hang, std::os::unix::fs::PermissionsExt::from_mode(0o700))
            .expect("chmod");
        let start = Instant::now();
        assert!(!probe(&hang, timeout));
        assert!(start.elapsed() < Duration::from_secs(2));
        let _ = fs::remove_dir_all(&dir);
    }
}
