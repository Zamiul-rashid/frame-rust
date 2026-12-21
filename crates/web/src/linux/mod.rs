//! Linux web wallpapers: WebKitGTK 4.1 (through `wry`) in one GTK3 Wayland window per monitor.
//!
//! A Wayland surface cannot parent a widget of another connection, so each view owns a GTK
//! toplevel (adopted by the `frame-rust` GNOME Shell extension through its app id and title) or a
//! `gtk-layer-shell` background surface. The desktop host's own surface is never mapped.

mod context;
mod layer;
pub(crate) mod media;
pub(crate) mod paths;
mod server;
mod share;
mod store;
pub(crate) mod view;

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use gtk::glib;

use crate::error::{Result, WebError};

/// Wayland `app_id` of the wallpaper toplevels; must match the desktop host and the extension.
const APP_ID: &str = "io.github.frame_rust.Wallpaper";

/// Most pending events handled by one zero-duration [`pump_events_for`] call.
const MAX_DRAIN_ITERATIONS: u32 = 256;

/// Initialises GTK for Wayland on the calling thread. Every view must live on that thread.
pub(crate) fn init_gtk() -> Result<()> {
    if gtk::is_initialized_main_thread() {
        return Ok(());
    }
    if gtk::is_initialized() {
        return Err(WebError::WebView(
            "GTK was initialised on another thread".to_string(),
        ));
    }
    gtk::gdk::set_allowed_backends("wayland");
    // GTK3 takes the Wayland app id from the program name, before any window is realised.
    glib::set_prgname(Some(APP_ID));
    gtk::init().map_err(|e| WebError::WebView(format!("GTK initialisation failed: {e}")))
}

/// Runs the GLib main loop (GTK and WebKit events) on the calling thread for `duration`.
///
/// Sleeps in the loop while nothing is pending. A zero duration only drains queued events.
pub fn pump_events_for(duration: Duration) {
    let context = glib::MainContext::default();
    if duration.is_zero() {
        for _ in 0..MAX_DRAIN_ITERATIONS {
            if !context.iteration(false) {
                break;
            }
        }
        return;
    }
    let expired = Rc::new(Cell::new(false));
    let flag = Rc::clone(&expired);
    glib::timeout_add_local_once(duration, move || flag.set(true));
    while !expired.get() {
        context.iteration(true);
    }
}
