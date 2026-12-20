#!/usr/bin/python3
# Mock of the frame-rust GNOME extension's D-Bus service, for the `#[ignore]`d tests of
# `crates/desktop-host/src/linux/gnome.rs` (names in the `tests` module that need a bus).
#
# It owns `io.github.frame_rust.Wallpaper`, serves `Version`, `Register()` and `GetMonitors()`
# on `/io/github/frame_rust/Wallpaper`, and, once a client registered, emits `CursorMoved(1920,
# 540, 1)` every 100 ms **unicast to the registered sender only** (like the real extension).
#
#   dbus-mock-extension.py [VERSION] [failregister]
#     VERSION       value of the `Version` property (default 1; 2 makes the client refuse it)
#     failregister  answer `Register()` with an AccessDenied error
#
# Run it ONLY on a private bus, never on the user's session bus: `run-dbus-tests.sh` starts a
# `dbus-run-session` bus and runs the ignored tests against this mock:
#
#   dbus-run-session -- linux/scripts/run-dbus-tests.sh
#
# Test-only; it is not part of the shipped extension.
import sys
import gi
gi.require_version("Gio", "2.0")
from gi.repository import Gio, GLib

VERSION = int(sys.argv[1]) if len(sys.argv) > 1 else 1
FAIL_REGISTER = len(sys.argv) > 2 and sys.argv[2] == "failregister"
registered = []
XML = """
<node><interface name="io.github.frame_rust.Wallpaper1">
  <property name="Version" type="u" access="read"/>
  <method name="Register"/>
  <method name="GetMonitors"><arg type="a(siiiidb)" direction="out" name="monitors"/></method>
  <signal name="CursorMoved"><arg type="i" name="x"/><arg type="i" name="y"/><arg type="i" name="monitor"/></signal>
  <signal name="MonitorsChanged"/>
</interface></node>"""
info = Gio.DBusNodeInfo.new_for_xml(XML).interfaces[0]
loop = GLib.MainLoop()

def on_method(conn, sender, path, iface, method, params, inv):
    if method == "Register":
        if FAIL_REGISTER:
            inv.return_dbus_error("org.freedesktop.DBus.Error.AccessDenied", "mock refuses")
            return
        if sender not in registered:
            registered.append(sender)
        print("registered", sender, flush=True)
        inv.return_value(None)
        return
    if method == "GetMonitors":
        inv.return_value(GLib.Variant("(a(siiiidb))", ([("Meta-0", 0, 0, 1920, 1080, 1.0, True)],)))

def on_get(conn, sender, path, iface, prop):
    return GLib.Variant("u", VERSION)

def on_bus(conn, name):
    conn.register_object("/io/github/frame_rust/Wallpaper", info, on_method, on_get, None)
    def emit():
        # unicast only: no broadcast, one signal per registered worker
        for dest in registered:
            conn.emit_signal(dest, "/io/github/frame_rust/Wallpaper", "io.github.frame_rust.Wallpaper1",
                             "CursorMoved", GLib.Variant("(iii)", (1920, 540, 1)))
        return True
    GLib.timeout_add(100, emit)

Gio.bus_own_name(Gio.BusType.SESSION, "io.github.frame_rust.Wallpaper", Gio.BusNameOwnerFlags.NONE,
                 on_bus, lambda *a: print("mock owns name", flush=True), lambda *a: loop.quit())
loop.run()
