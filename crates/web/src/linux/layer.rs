//! `wlr-layer-shell` placement through `libgtk-layer-shell.so.0`, loaded at run time.
//!
//! Only the few `gtk_layer_*` functions needed for a background surface are bound, so GNOME
//! systems without the library still run.

use std::ffi::{c_char, c_int};

use gtk::glib::object::ObjectType;
use libloading::Library;

use crate::error::{Result, WebError};

/// `GTK_LAYER_SHELL_LAYER_BACKGROUND`.
const LAYER_BACKGROUND: c_int = 0;
/// `GTK_LAYER_SHELL_KEYBOARD_MODE_NONE`.
const KEYBOARD_MODE_NONE: c_int = 0;
/// `GTK_LAYER_SHELL_EDGE_{LEFT,RIGHT,TOP,BOTTOM}`.
const EDGES: [c_int; 4] = [0, 1, 2, 3];

type GtkWindowPtr = *mut gtk::ffi::GtkWindow;

fn load_error(e: impl std::fmt::Display) -> WebError {
    WebError::WebView(format!("cannot load libgtk-layer-shell.so.0: {e}"))
}

/// Turns the not-yet-realised `window` into a background layer surface on `monitor`.
pub(crate) fn make_background(
    window: &gtk::Window,
    monitor: Option<&gtk::gdk::Monitor>,
) -> Result<()> {
    // SAFETY: loading gtk-layer-shell runs no initialisers with preconditions. The library is
    // leaked because GTK keeps callbacks into it for the life of the process.
    let lib: &'static Library = Box::leak(Box::new(
        unsafe { Library::new("libgtk-layer-shell.so.0") }.map_err(load_error)?,
    ));
    let win: GtkWindowPtr = window.as_ptr();

    macro_rules! symbol {
        ($name:literal, $ty:ty) => {
            // SAFETY: the type matches the prototype in `gtk-layer-shell.h`.
            unsafe { lib.get::<$ty>($name) }.map_err(load_error)?
        };
    }
    let is_supported = symbol!(b"gtk_layer_is_supported\0", unsafe extern "C" fn() -> c_int);
    let init = symbol!(
        b"gtk_layer_init_for_window\0",
        unsafe extern "C" fn(GtkWindowPtr)
    );
    let set_namespace = symbol!(
        b"gtk_layer_set_namespace\0",
        unsafe extern "C" fn(GtkWindowPtr, *const c_char)
    );
    let set_layer = symbol!(
        b"gtk_layer_set_layer\0",
        unsafe extern "C" fn(GtkWindowPtr, c_int)
    );
    let set_anchor = symbol!(
        b"gtk_layer_set_anchor\0",
        unsafe extern "C" fn(GtkWindowPtr, c_int, c_int)
    );
    let set_zone = symbol!(
        b"gtk_layer_set_exclusive_zone\0",
        unsafe extern "C" fn(GtkWindowPtr, c_int)
    );
    let set_keyboard = symbol!(
        b"gtk_layer_set_keyboard_mode\0",
        unsafe extern "C" fn(GtkWindowPtr, c_int)
    );
    let set_monitor = symbol!(
        b"gtk_layer_set_monitor\0",
        unsafe extern "C" fn(GtkWindowPtr, *mut gtk::gdk::ffi::GdkMonitor)
    );

    // SAFETY: GTK is initialised on this thread (a `gtk::Window` exists).
    if unsafe { is_supported() } == 0 {
        return Err(WebError::WebView(
            "the compositor does not support wlr-layer-shell".to_string(),
        ));
    }
    // SAFETY: `win` is a live, unrealised `GtkWindow` and the namespace is NUL-terminated.
    unsafe {
        init(win);
        set_namespace(win, c"frame-rust-wallpaper".as_ptr());
        set_layer(win, LAYER_BACKGROUND);
        for edge in EDGES {
            set_anchor(win, edge, 1);
        }
        set_zone(win, -1);
        set_keyboard(win, KEYBOARD_MODE_NONE);
    }
    if let Some(monitor) = monitor {
        // SAFETY: both pointers refer to live GObjects for the duration of the call.
        unsafe { set_monitor(win, monitor.as_ptr()) };
    }
    Ok(())
}
