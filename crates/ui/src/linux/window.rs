//! GTK3 top-level window for the `frame-ui` manager: the Linux counterpart of the Win32
//! `UiWindow`, hosting a WebKitGTK `WebView` (`wry` `build_gtk`), sleeping on the GLib main
//! context, `GtkFileChooserNative` dialogs, the portal accent colour and the worker threads that
//! serve the `frameui` protocol off the GTK thread.

use std::cell::Cell;
use std::io::Cursor;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, Once, OnceLock, PoisonError};
use std::time::Duration;

use gtk::gdk_pixbuf::Pixbuf;
use gtk::glib;
use gtk::prelude::*;
use serde::Serialize;
use webkit2gtk::{CacheModel, SettingsExt, WebContextExt, WebViewExt};
use wry::http::Request;
use wry::{
    RequestAsyncResponder, Theme, WebView, WebViewBuilder, WebViewBuilderExtUnix, WebViewExtUnix,
};

use crate::i18n::tr_or;
use crate::instance::ActivateEvent;
use crate::protocol::{APP_LOGO_PNG, PreviewRegistry, serve_ui_request};

/// Wayland `app_id` of the manager window. It matches the packaged desktop file and deliberately
/// differs from the wallpaper surfaces' id, so the GNOME extension leaves this window alone.
pub const APP_ID: &str = "io.github.frame_rust.Manager";

const MIN_WINDOW_WIDTH: i32 = 960;
const MIN_WINDOW_HEIGHT: i32 = 640;
const PUMP_LIMIT: usize = 256;
/// Protocol requests served at once; an uncached video thumbnail can take seconds.
const PROTOCOL_THREADS: usize = 6;

/// Accent color palette for the dark UI (same JSON shape as on Windows).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowsAccentPalette {
    /// Primary dark-mode accent hex (e.g. `#60cdff`).
    pub base: String,
    /// Hover / pressed accent hex.
    pub hover: String,
    /// Subtle translucent background tint (`rgba(...)`).
    pub subtle: String,
    /// High-contrast foreground text color on filled accent buttons.
    pub text_on_accent: String,
}

/// Lifecycle sync event emitted by [`UiWindow`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowSyncEvent {
    /// Window was minimized (only reported by compositors that tell GTK 3 about it).
    Minimized,
    /// Window is visible and sized to `(width, height)` logical pixels.
    VisibleSized(u32, u32),
}

/// Stand-in for the Windows OLE apartment guard: hooks tray clicks up to the main loop.
pub struct ComApartmentGuard;

impl ComApartmentGuard {
    /// Makes D-Bus tray commands wake [`wait_for_ui_messages_or_event`].
    #[must_use]
    pub fn init_sta() -> Self {
        frame_desktop_host::set_tray_wake_handler(wake_main_loop);
        Self
    }
}

/// Interrupts a main-loop wait from any thread.
pub(crate) fn wake_main_loop() {
    glib::MainContext::default().wakeup();
}

#[derive(Default)]
struct UiWindowState {
    close_requested: Cell<bool>,
    minimized: Cell<bool>,
}

/// Top-level GTK window hosting the `frame-ui` WebKitGTK interface.
pub struct UiWindow {
    window: gtk::Window,
    container: gtk::Box,
    state: Rc<UiWindowState>,
}

impl UiWindow {
    /// Creates and shows a dark-themed desktop window.
    pub fn new(title: &str, width: i32, height: i32) -> Result<Self, String> {
        glib::set_prgname(Some(APP_ID));
        gtk::init().map_err(|e| format!("GTK could not open a display: {e}"))?;
        gtk::gdk::set_program_class(APP_ID);
        if let Some(settings) = gtk::Settings::default() {
            settings.set_gtk_application_prefer_dark_theme(true);
        }

        let window = gtk::Window::new(gtk::WindowType::Toplevel);
        window.set_title(title);
        window.set_default_size(width.max(MIN_WINDOW_WIDTH), height.max(MIN_WINDOW_HEIGHT));
        window.set_size_request(MIN_WINDOW_WIDTH, MIN_WINDOW_HEIGHT);
        match Pixbuf::from_read(Cursor::new(APP_LOGO_PNG)) {
            Ok(icon) => window.set_icon(Some(&icon)),
            Err(err) => tracing::debug!("window icon not loaded: {err}"),
        }

        let container = gtk::Box::new(gtk::Orientation::Vertical, 0);
        window.add(&container);

        let state = Rc::new(UiWindowState::default());
        let close = Rc::clone(&state);
        window.connect_delete_event(move |_, _| {
            close.close_requested.set(true);
            glib::Propagation::Stop
        });
        let minimized = Rc::clone(&state);
        window.connect_window_state_event(move |_, event| {
            minimized.minimized.set(
                event
                    .new_window_state()
                    .contains(gtk::gdk::WindowState::ICONIFIED),
            );
            glib::Propagation::Proceed
        });

        let win = Self {
            window,
            container,
            state,
        };
        win.window.show_all();
        win.focus();
        Ok(win)
    }

    /// Builds the web view inside this window's GTK container, which also sizes it.
    pub fn build_webview(&self, builder: WebViewBuilder<'_>) -> wry::Result<WebView> {
        let webview = builder.build_gtk(&self.container)?;
        let inner = webview.webview();
        if let Some(context) = inner.context() {
            context.set_cache_model(CacheModel::DocumentViewer);
        }
        let devtools = WebViewExt::settings(&inner).is_some_and(|s| s.enables_developer_extras());
        if !devtools {
            inner.connect_context_menu(|_, _, _, _| true);
        }
        Ok(webview)
    }

    /// No-op: the GTK container resizes the web view by itself.
    pub fn set_live_resize_handler(&self, cb: Box<dyn Fn(u32, u32)>) {
        drop(cb);
    }

    /// No-op counterpart of [`UiWindow::set_live_resize_handler`].
    pub fn clear_live_resize_handler(&self) {}

    /// Returns the GTK window for use as a dialog parent.
    #[must_use]
    pub fn raw_hwnd(&self) -> gtk::Window {
        self.window.clone()
    }

    /// Returns the window size `(width, height)` in logical pixels.
    #[must_use]
    pub fn client_size(&self) -> (u32, u32) {
        let (w, h) = self.window.size();
        (w.max(1).unsigned_abs(), h.max(1).unsigned_abs())
    }

    /// Returns `true` if the compositor reported the window as minimized.
    #[must_use]
    pub fn is_minimized(&self) -> bool {
        self.state.minimized.get()
    }

    /// Presents the window, using the activation token of the launch or tray click that asked
    /// for it (Wayland only raises a window on request when such a token is given).
    pub fn focus(&self) {
        let token = crate::instance::take_activation_token()
            .or_else(frame_desktop_host::take_tray_activation_token);
        if let Some(token) = token {
            self.window.set_startup_id(&token);
        }
        self.window.deiconify();
        self.window.present();
        self.state.minimized.set(false);
    }

    /// Dispatches all pending GLib events (non-blocking).
    pub fn pump_messages(&self) {
        pump_thread_messages();
    }

    /// Returns `true` once after the user asked to close the window.
    #[must_use]
    pub fn take_close_requested(&self) -> bool {
        self.state.close_requested.replace(false)
    }

    /// Returns the current [`WindowSyncEvent`].
    #[must_use]
    pub fn current_sync_state(&self) -> WindowSyncEvent {
        if self.is_minimized() {
            WindowSyncEvent::Minimized
        } else {
            let (w, h) = self.client_size();
            WindowSyncEvent::VisibleSized(w, h)
        }
    }
}

impl Drop for UiWindow {
    fn drop(&mut self) {
        // SAFETY: the window is a top level owned by `self`; the web view inside it was
        // dropped first (field order in the UI session), and nothing uses the widget afterwards.
        unsafe { self.window.destroy() };
        pump_thread_messages();
    }
}

/// Dispatches pending GLib events, also while no window is open.
pub fn pump_thread_messages() {
    let context = glib::MainContext::default();
    for _ in 0..PUMP_LIMIT {
        if !context.iteration(false) {
            break;
        }
    }
}

/// Sleeps on the GLib main context until an event arrives or `timeout_ms` elapses.
pub fn wait_for_ui_messages(timeout_ms: u32) {
    let _ = wait_for_ui_messages_or_event(timeout_ms, None);
}

/// Like [`wait_for_ui_messages`], returning `true` when `wake_event` (a duplicate launch) was
/// signaled. The flag is cleared by the call that reports it.
pub fn wait_for_ui_messages_or_event(timeout_ms: u32, wake_event: Option<ActivateEvent>) -> bool {
    let signaled = || {
        wake_event
            .as_ref()
            .is_some_and(|flag| flag.swap(false, Ordering::AcqRel))
    };
    if signaled() {
        return true;
    }
    let fired = Rc::new(Cell::new(false));
    let fired_in_timeout = Rc::clone(&fired);
    let timeout =
        glib::timeout_add_local_once(Duration::from_millis(u64::from(timeout_ms)), move || {
            fired_in_timeout.set(true)
        });
    // Returns after any event or an explicit `wakeup()` from another thread.
    glib::MainContext::default().iteration(true);
    if !fired.get() {
        timeout.remove();
    }
    signaled()
}

type Job = Box<dyn FnOnce() + Send>;

fn protocol_pool() -> &'static Sender<Job> {
    static POOL: OnceLock<Sender<Job>> = OnceLock::new();
    POOL.get_or_init(|| {
        let (sender, receiver) = mpsc::channel::<Job>();
        let receiver = Arc::new(Mutex::new(receiver));
        for _ in 0..PROTOCOL_THREADS {
            let receiver = Arc::clone(&receiver);
            let spawned = std::thread::Builder::new()
                .name("frame-protocol".into())
                .spawn(move || {
                    loop {
                        let job = receiver
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .recv();
                        let Ok(job) = job else {
                            break;
                        };
                        job();
                    }
                });
            if let Err(err) = spawned {
                tracing::warn!("could not start a protocol thread: {err}");
            }
        }
        sender
    })
}

/// Answers a `frameui://` request from a worker thread, keeping the GTK thread responsive.
pub fn serve_ui_request_async(
    previews: PreviewRegistry,
    language: String,
    request: Request<Vec<u8>>,
    responder: RequestAsyncResponder,
) {
    let job: Job = Box::new(move || {
        responder.respond(serve_ui_request(&previews, &language, &request));
    });
    if protocol_pool().send(job).is_err() {
        tracing::warn!("no protocol thread left to serve a UI request");
    }
}

fn filter(name: &str, patterns: &str) -> gtk::FileFilter {
    let filter = gtk::FileFilter::new();
    filter.set_name(Some(name));
    for pattern in patterns.split(';') {
        filter.add_pattern(pattern);
        // GTK 3 patterns are case sensitive.
        let upper = pattern.to_ascii_uppercase();
        if upper != pattern {
            filter.add_pattern(&upper);
        }
    }
    filter
}

fn run_dialog(dialog: &gtk::FileChooserNative) -> Option<PathBuf> {
    let response = dialog.run();
    let path = (response == gtk::ResponseType::Accept)
        .then(|| dialog.filename())
        .flatten();
    dialog.destroy();
    path
}

/// Opens the desktop's file chooser filtered to wallpaper files.
#[must_use]
pub fn pick_wallpaper_file_dialog(owner: Option<gtk::Window>, language: &str) -> Option<PathBuf> {
    let dialog = gtk::FileChooserNative::new(
        Some(tr_or(
            language,
            "dialog.importFileTitle",
            "Import Wallpaper File",
        )),
        owner.as_ref(),
        gtk::FileChooserAction::Open,
        None,
        None,
    );
    for (key, fallback, patterns) in [
        (
            "dialog.filter.all",
            "All Supported Wallpapers",
            "*.mp4;*.mkv;*.webm;*.mov;*.avi;*.m4v;*.wmv;*.gif;*.png;*.jpg;*.jpeg;*.webp;*.bmp;*.html;*.htm;*.pkg;*.json;*.zip;*.7z",
        ),
        (
            "dialog.filter.video",
            "Video & GIF (*.mp4, *.mkv, *.webm, *.gif)",
            "*.mp4;*.mkv;*.webm;*.mov;*.avi;*.m4v;*.wmv;*.gif",
        ),
        (
            "dialog.filter.images",
            "Images (*.png, *.jpg, *.webp)",
            "*.png;*.jpg;*.jpeg;*.webp;*.bmp",
        ),
        (
            "dialog.filter.scene",
            "Wallpaper Engine Scene (project.json, *.pkg)",
            "project.json;*.pkg;scene.json",
        ),
        (
            "dialog.filter.live2d",
            "Live2D Cubism Model (*.model3.json)",
            "*.model3.json",
        ),
        (
            "dialog.filter.archives",
            "Wallpaper & Live2D Archives (*.zip, *.7z)",
            "*.zip;*.7z",
        ),
    ] {
        dialog.add_filter(filter(tr_or(language, key, fallback), patterns));
    }
    run_dialog(&dialog)
}

/// Opens the desktop's folder chooser.
#[must_use]
pub fn pick_folder_dialog(owner: Option<gtk::Window>, title: &str) -> Option<PathBuf> {
    let dialog = gtk::FileChooserNative::new(
        Some(title),
        owner.as_ref(),
        gtk::FileChooserAction::SelectFolder,
        None,
        None,
    );
    run_dialog(&dialog)
}

/// Reads `org.freedesktop.appearance accent-color` from the settings portal, as 0-255 RGB.
fn portal_accent_color() -> Option<(f32, f32, f32)> {
    let connection = zbus::blocking::connection::Builder::session()
        .ok()?
        .method_timeout(Duration::from_secs(2))
        .build()
        .ok()?;
    let reply = connection
        .call_method(
            Some("org.freedesktop.portal.Desktop"),
            "/org/freedesktop/portal/desktop",
            Some("org.freedesktop.portal.Settings"),
            "ReadOne",
            &("org.freedesktop.appearance", "accent-color"),
        )
        .ok()?;
    let value: zbus::zvariant::OwnedValue = reply.body().deserialize().ok()?;
    let (r, g, b): (f64, f64, f64) = value.try_into().ok()?;
    accent_from_unit_rgb(r, g, b)
}

/// The portal uses values outside `0..=1` for "no accent colour".
fn accent_from_unit_rgb(r: f64, g: f64, b: f64) -> Option<(f32, f32, f32)> {
    let unit = 0.0..=1.0;
    (unit.contains(&r) && unit.contains(&g) && unit.contains(&b)).then_some((
        (r * 255.0) as f32,
        (g * 255.0) as f32,
        (b * 255.0) as f32,
    ))
}

static PORTAL_ACCENT: Mutex<Option<WindowsAccentPalette>> = Mutex::new(None);
static ACCENT_CHANGED: AtomicBool = AtomicBool::new(false);
static ACCENT_QUERY: Once = Once::new();

/// The dark-mode palette of the desktop accent colour, `#60cdff` until the portal has answered.
/// The portal is asked on its own thread, so this never blocks.
#[must_use]
pub fn read_windows_accent_palette() -> WindowsAccentPalette {
    ACCENT_QUERY.call_once(|| {
        let spawned = std::thread::Builder::new()
            .name("frame-accent".into())
            .spawn(|| {
                let Some(palette) = portal_accent_color().and_then(palette_for) else {
                    return;
                };
                *PORTAL_ACCENT.lock().unwrap_or_else(PoisonError::into_inner) = Some(palette);
                ACCENT_CHANGED.store(true, Ordering::Release);
                wake_main_loop();
            });
        if let Err(err) = spawned {
            tracing::debug!("accent colour unavailable: {err}");
        }
    });
    PORTAL_ACCENT
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
        .unwrap_or_else(|| WindowsAccentPalette {
            base: "#60cdff".to_string(),
            hover: "#7ad6ff".to_string(),
            subtle: "rgba(96, 205, 255, 0.14)".to_string(),
            text_on_accent: "#081018".to_string(),
        })
}

/// Returns `true` once after the portal's answer arrived.
pub(crate) fn take_accent_update() -> bool {
    ACCENT_CHANGED.swap(false, Ordering::AcqRel)
}

/// Skips muddy near-gray or near-black accents so the dark UI remains crisp.
fn palette_for((r, g, b): (f32, f32, f32)) -> Option<WindowsAccentPalette> {
    let max_c = r.max(g).max(b);
    let min_c = r.min(g).min(b);
    (max_c - min_c >= 24.0 && max_c >= 48.0).then(|| build_dark_mode_accent(r, g, b))
}

fn build_dark_mode_accent(r: f32, g: f32, b: f32) -> WindowsAccentPalette {
    let luma = (0.2126 * r + 0.7152 * g + 0.0722 * b) / 255.0;
    let lift = if luma < 0.58 {
        ((0.64 - luma) / (1.0 - luma).max(0.05)).clamp(0.0, 0.55)
    } else {
        0.0
    };
    let lr = (r + (255.0 - r) * lift).round().clamp(0.0, 255.0) as u8;
    let lg = (g + (255.0 - g) * lift).round().clamp(0.0, 255.0) as u8;
    let lb = (b + (255.0 - b) * lift).round().clamp(0.0, 255.0) as u8;

    let lighten = |c: u8| {
        (f32::from(c) + (255.0 - f32::from(c)) * 0.14)
            .round()
            .min(255.0) as u8
    };
    let (hr, hg, hb) = (lighten(lr), lighten(lg), lighten(lb));

    let final_luma =
        (0.2126 * f32::from(lr) + 0.7152 * f32::from(lg) + 0.0722 * f32::from(lb)) / 255.0;
    let text_on_accent = if final_luma > 0.52 {
        "#0b0d10"
    } else {
        "#ffffff"
    };

    WindowsAccentPalette {
        base: format!("#{lr:02x}{lg:02x}{lb:02x}"),
        hover: format!("#{hr:02x}{hg:02x}{hb:02x}"),
        subtle: format!("rgba({lr}, {lg}, {lb}, 0.15)"),
        text_on_accent: text_on_accent.to_string(),
    }
}

/// Accepts the WebView2-only builder options so shared code compiles unchanged; the dark theme
/// comes from GTK.
pub trait WebViewBuilderCompat: Sized {
    /// No-op.
    fn with_theme(self, theme: Theme) -> Self {
        let _ = theme;
        self
    }
    /// No-op.
    fn with_https_scheme(self, enabled: bool) -> Self {
        let _ = enabled;
        self
    }
    /// No-op: Chromium switches do not apply to WebKitGTK.
    fn with_additional_browser_args<S: Into<String>>(self, args: S) -> Self {
        drop(args.into());
        self
    }
    /// No-op: WebKitGTK has no browser accelerator keys to disable.
    fn with_browser_accelerator_keys(self, enabled: bool) -> Self {
        let _ = enabled;
        self
    }
    /// No-op: [`UiWindow::build_webview`] suppresses the context menu unless devtools are on.
    fn with_default_context_menus(self, enabled: bool) -> Self {
        let _ = enabled;
        self
    }
}

impl WebViewBuilderCompat for WebViewBuilder<'_> {}

/// Mirror of the WebView2 memory hint.
#[derive(Debug, Clone, Copy)]
pub enum MemoryUsageLevel {
    /// Window visible.
    Normal,
    /// Window hidden.
    Low,
}

/// Accepts the WebView2 memory hint on WebKitGTK.
pub trait WebViewCompat {
    /// No-op: closing the window destroys the web view, which frees its memory.
    fn set_memory_usage_level(&self, level: MemoryUsageLevel) -> wry::Result<()> {
        let _ = level;
        Ok(())
    }
}

impl WebViewCompat for WebView {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn derives_readable_dark_mode_accent_palette() {
        let p = build_dark_mode_accent(0.0, 120.0, 212.0);
        assert!(p.base.starts_with('#') && p.base.len() == 7);
        assert!(p.subtle.starts_with("rgba("));
        assert_eq!(accent_from_unit_rgb(1.0, 0.0, 0.0), Some((255.0, 0.0, 0.0)));
        assert_eq!(accent_from_unit_rgb(-1.0, -1.0, -1.0), None);
    }
}
