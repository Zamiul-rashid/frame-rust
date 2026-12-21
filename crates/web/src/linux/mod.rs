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
