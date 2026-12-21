#!/usr/bin/python3
# Mock of the system services the wallpaper worker reads: logind (session `LockedHint`), UPower
# (`OnBattery`) and power-profiles-daemon (`ActiveProfile`).
#
# Run it ONLY on a private bus that `DBUS_SYSTEM_BUS_ADDRESS` points at (`run-dbus-tests.sh`, or
# `headless-gnome.sh run NAME -- dbus-mock-system.py`). It refuses to start otherwise.
# `FRAME_MOCK_STUCK=1` makes UPower never answer a property read.
#
# Change values through `local.FrameRustMockSystem.Set(s name, b on)` on `/mock`, with name
# `locked`, `battery` or `saver`, for example:
#
#   gdbus call --system --dest local.FrameRustMockSystem --object-path /mock \
#       --method local.FrameRustMockSystem.Set battery true
#
# Test-only.
import os
import sys
import gi
gi.require_version("Gio", "2.0")
from gi.repository import Gio, GLib

address = os.environ.get("DBUS_SYSTEM_BUS_ADDRESS", "")
private = "unix:path=" + os.path.join(os.environ.get("XDG_RUNTIME_DIR", "/nonexistent"), "system-bus")
if not address or address not in (os.environ.get("DBUS_SESSION_BUS_ADDRESS"), private):
    sys.exit("refusing: DBUS_SYSTEM_BUS_ADDRESS must be a private test bus")

values = {"locked": False, "battery": False, "saver": False}
SESSION = "/org/freedesktop/login1/session/_1"
# What `GetSession("tty")` returns: an SSH or console session, which the desktop never locks.
TTY_SESSION = "/org/freedesktop/login1/session/_2"
XML = """
<node>
  <interface name="org.freedesktop.login1.Manager">
    <method name="GetSession"><arg type="s" direction="in"/><arg type="o" direction="out"/></method>
  </interface>
  <interface name="org.freedesktop.login1.User"><property name="Display" type="(so)" access="read"/></interface>
  <interface name="org.freedesktop.login1.Session">
    <property name="LockedHint" type="b" access="read"/><property name="Type" type="s" access="read"/>
  </interface>
  <interface name="org.freedesktop.UPower"><property name="OnBattery" type="b" access="read"/></interface>
  <interface name="org.freedesktop.UPower.PowerProfiles"><property name="ActiveProfile" type="s" access="read"/></interface>
  <interface name="local.FrameRustMockSystem">
    <method name="Set"><arg type="s" direction="in"/><arg type="b" direction="in"/></method>
  </interface>
</node>"""
interfaces = {i.name: i for i in Gio.DBusNodeInfo.new_for_xml(XML).interfaces}
OBJECTS = {
    "/org/freedesktop/login1": "org.freedesktop.login1.Manager",
    "/org/freedesktop/login1/user/self": "org.freedesktop.login1.User",
    SESSION: "org.freedesktop.login1.Session",
    TTY_SESSION: "org.freedesktop.login1.Session",
    "/org/freedesktop/UPower": "org.freedesktop.UPower",
    "/org/freedesktop/UPower/PowerProfiles": "org.freedesktop.UPower.PowerProfiles",
    "/mock": "local.FrameRustMockSystem",
}
NAMES = ["org.freedesktop.login1", "org.freedesktop.UPower",
         "org.freedesktop.UPower.PowerProfiles", "local.FrameRustMockSystem"]
# name -> (object path, interface, property)
PROPERTIES = {
    "locked": (SESSION, "org.freedesktop.login1.Session", "LockedHint"),
    "battery": ("/org/freedesktop/UPower", "org.freedesktop.UPower", "OnBattery"),
    "saver": ("/org/freedesktop/UPower/PowerProfiles", "org.freedesktop.UPower.PowerProfiles",
              "ActiveProfile"),
}


def variant(prop, path=None):
    if prop == "LockedHint":
        return GLib.Variant("b", values["locked"] and path != TTY_SESSION)
    if prop == "Type":
        return GLib.Variant("s", "tty" if path == TTY_SESSION else "wayland")
    if prop == "OnBattery":
        return GLib.Variant("b", values["battery"])
    if prop == "ActiveProfile":
        return GLib.Variant("s", "power-saver" if values["saver"] else "balanced")
    return GLib.Variant("(so)", ("1", SESSION))


def on_method(conn, sender, path, iface, method, params, inv):
    if method == "GetSession":
        tty = params.unpack()[0] == "tty"
        inv.return_value(GLib.Variant("(o)", (TTY_SESSION if tty else SESSION,)))
        return
    name, on = params.unpack()
    values[name] = on
    object_path, interface, prop = PROPERTIES[name]
    conn.emit_signal(None, object_path, "org.freedesktop.DBus.Properties", "PropertiesChanged",
                     GLib.Variant("(sa{sv}as)", (interface, {prop: variant(prop, object_path)}, [])))
    inv.return_value(None)


STUCK = os.environ.get("FRAME_MOCK_STUCK") == "1"
pending = []  # invocations that are never answered


def on_property_call(conn, sender, path, iface, method, params, inv):
    interface, prop = params.unpack()[:2]
    if interface == "org.freedesktop.UPower":
        pending.append(inv)
        return
    inv.return_value(GLib.Variant("(v)", (variant(prop, path),)))


def on_get(conn, sender, path, iface, prop):
    return variant(prop, path)


loop = GLib.MainLoop()
bus = Gio.bus_get_sync(Gio.BusType.SYSTEM, None)
for path, interface in OBJECTS.items():
    # Without a property getter GDBus hands `Properties.Get` to the method handler, which can
    # then leave it unanswered.
    if STUCK and interfaces[interface].properties:
        def handler(*args):
            if args[3] == "org.freedesktop.DBus.Properties":
                on_property_call(*args)
            else:
                on_method(*args)
        bus.register_object(path, interfaces[interface], handler, None, None)
    else:
        bus.register_object(path, interfaces[interface], on_method, on_get, None)
for name in NAMES:
    Gio.bus_own_name_on_connection(bus, name, Gio.BusNameOwnerFlags.NONE, None, lambda *a: loop.quit())
loop.run()
