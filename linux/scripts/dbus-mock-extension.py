#!/usr/bin/python3
# Mock of the frame-rust GNOME extension's D-Bus service, for the `#[ignore]`d tests of
# `crates/desktop-host/src/linux/gnome.rs` (names in the `tests` module that need a bus).
#
# It owns `io.github.frame_rust.Wallpaper`, serves `Version`, `Register()` and `GetMonitors()`
# on `/io/github/frame_rust/Wallpaper`, and, once a client registered, emits `CursorMoved(1920,
# 540, 1)` every 100 ms **unicast to the registered sender only** (like the real extension).
#
#   dbus-mock-extension.py [VERSION] [failregister|state [STATE_VERSION]|flaky|mute]
#     VERSION       value of the `Version` property (default 1; 2 makes the client refuse it)
#     failregister  answer `Register()` with an AccessDenied error
#     state         also serve `StateVersion`, `GetState()` (locked) and, after it, a
#                   `StateChanged` signal (unlocked, one maximized window)
#     mute          never answer a property read
#     flaky         like `state` (locked, without the later signal), and misbehave on request:
#                   `local.FrameRustMockControl.Do(s)` on `/control` takes `mute`, `unmute`,
#                   `flap` (release the name and take it back, five times at once), `gone`,
#                   `back` and `vanish` (flap, and release the name without answering the next
#                   property read, then take it back)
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
MODE = sys.argv[2] if len(sys.argv) > 2 else ""
STATE = MODE in ("state", "flaky")
STATE_VERSION = int(sys.argv[3]) if len(sys.argv) > 3 else 2
STATE_SIGNATURE = "(ba(sbb)(sbbbu))"
NO_FOCUS = ("", False, False, False, 0)
registered = []
XML = """
<node><interface name="io.github.frame_rust.Wallpaper1">
  <property name="Version" type="u" access="read"/>
  <method name="Register"/>
  <method name="GetMonitors"><arg type="a(siiiidb)" direction="out" name="monitors"/></method>
  <signal name="CursorMoved"><arg type="i" name="x"/><arg type="i" name="y"/><arg type="i" name="monitor"/></signal>
  <signal name="MonitorsChanged"/>
  <property name="StateVersion" type="u" access="read"/>
  <method name="GetState"><arg type="b" direction="out"/><arg type="a(sbb)" direction="out"/><arg type="(sbbbu)" direction="out"/></method>
</interface></node>"""
if not STATE:
    # An extension from before the window state: neither the property nor the method exists.
    XML = "\n".join(line for line in XML.splitlines() if "State" not in line)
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
    if method == "GetState":
        inv.return_value(GLib.Variant(STATE_SIGNATURE, (True, [], NO_FOCUS)))

        if MODE == "flaky":
            return

        def unlock():
            conn.emit_signal(sender, path, iface, "StateChanged",
                             GLib.Variant(STATE_SIGNATURE, (False, [("Meta-0", False, True)], NO_FOCUS)))
            return False
        GLib.timeout_add(200, unlock)
        return
    if method == "GetMonitors":
        inv.return_value(GLib.Variant("(a(siiiidb))", ([("Meta-0", 0, 0, 1920, 1080, 1.0, True)],)))

def on_get(conn, sender, path, iface, prop):
    return GLib.Variant("u", STATE_VERSION if prop == "StateVersion" else VERSION)

BUS_NAME = "io.github.frame_rust.Wallpaper"
CONTROL_XML = """<node><interface name="local.FrameRustMockControl">
  <method name="Do"><arg type="s" direction="in"/></method></interface></node>"""
faults = {"mute": MODE == "mute", "vanish": False}


def release(conn):
    conn.call_sync("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus",
                   "ReleaseName", GLib.Variant("(s)", (BUS_NAME,)), None, 0, -1, None)


def take(conn):
    conn.call_sync("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus",
                   "RequestName", GLib.Variant("(su)", (BUS_NAME, 0)), None, 0, -1, None)
    return False


def vanish(conn):
    release(conn)
    GLib.timeout_add(300, take, conn)
    return False


def on_control(conn, sender, path, iface, method, params, inv):
    action = params.unpack()[0]
    inv.return_value(None)
    if action in ("mute", "unmute"):
        faults["mute"] = action == "mute"
    elif action == "flap":
        for _ in range(5):
            release(conn)
            take(conn)
    elif action == "gone":
        release(conn)
    elif action == "back":
        take(conn)
    elif action == "vanish":
        faults["vanish"] = True
        release(conn)
        take(conn)


def lose_replies(conn, message, incoming):
    # Runs on GDBus' worker thread; returning None drops the call, so no reply is ever sent.
    if (incoming and message.get_message_type() == Gio.DBusMessageType.METHOD_CALL
            and message.get_interface() == "org.freedesktop.DBus.Properties"):
        if faults["vanish"]:
            faults["vanish"] = False
            GLib.idle_add(vanish, conn)
            return None
        if faults["mute"]:
            return None
    return message


def on_bus(conn, name):
    conn.add_filter(lose_replies)
    control = Gio.DBusNodeInfo.new_for_xml(CONTROL_XML).interfaces[0]
    conn.register_object("/control", control, on_control, None, None)
    Gio.bus_own_name_on_connection(conn, "local.FrameRustMockControl",
                                   Gio.BusNameOwnerFlags.NONE, None, None)
    conn.register_object("/io/github/frame_rust/Wallpaper", info, on_method, on_get, None)
    def emit():
        # unicast only: no broadcast, one signal per registered worker
        for dest in registered:
            conn.emit_signal(dest, "/io/github/frame_rust/Wallpaper", "io.github.frame_rust.Wallpaper1",
                             "CursorMoved", GLib.Variant("(iii)", (1920, 540, 1)))
        return True
    GLib.timeout_add(100, emit)

Gio.bus_own_name(Gio.BusType.SESSION, BUS_NAME, Gio.BusNameOwnerFlags.NONE, on_bus,
                 lambda *a: print("mock owns name", flush=True),
                 None if MODE == "flaky" else lambda *a: loop.quit())
loop.run()
