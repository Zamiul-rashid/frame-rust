//! Linux support code for `frame-ui`: the `ureq` HTTPS transport, `xdg-open` /
//! `org.freedesktop.FileManager1` shell integration, process-group guards and
//! worker discovery used in place of the Win32 APIs.

pub(crate) mod http;
pub(crate) mod monitors;
pub(crate) mod notify;
pub(crate) mod open;
pub(crate) mod process;
pub(crate) mod setup;
pub(crate) mod worker;
