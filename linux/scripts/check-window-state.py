#!/usr/bin/python3
# Live check of the extension's window state (`Register`, `GetState`, `StateChanged`) with real
# client windows, over D-Bus only (no frame-rust binary needed).
#
# Run it ONLY inside the isolated shell of headless-gnome.sh, started with a single monitor or more:
#
#   headless-gnome.sh start NAME --monitor 1280x720
#   headless-gnome.sh run NAME -- python3 linux/scripts/check-window-state.py
#
# Needs python3-gi and GTK 4. Prints one line per check and exits non-zero if any fails.
# `check-window-state.py --window APP_ID TITLE` opens one client window (used by the check).
import os
import subprocess
import sys
import gi

if len(sys.argv) == 4 and sys.argv[1] == "--window":
    gi.require_version("Gtk", "4.0")
    from gi.repository import Gtk

    def activate(app):
        window = Gtk.ApplicationWindow(application=app, title=sys.argv[3])
        window.set_default_size(600, 400)
        window.present()

    app = Gtk.Application(application_id=sys.argv[2])
    app.connect("activate", activate)
    sys.exit(app.run([]))

gi.require_version("Gio", "2.0")
from gi.repository import Gio, GLib

if "frame-headless" not in os.environ.get("XDG_RUNTIME_DIR", ""):
    sys.exit("refusing: run through headless-gnome.sh run")

NAME = "io.github.frame_rust.Wallpaper"
PATH = "/io/github/frame_rust/Wallpaper"
bus = Gio.bus_get_sync(Gio.BusType.SESSION, None)
context = GLib.MainContext.default()
last_signal = [None]
failed = []


def pump(seconds):
    end = GLib.get_monotonic_time() + int(seconds * 1e6)
    while GLib.get_monotonic_time() < end:
        context.iteration(False)
        GLib.usleep(10000)


def call(method, args=None, name=NAME, path=PATH, interface=NAME + "1"):
    return bus.call_sync(name, path, interface, method, args, None, Gio.DBusCallFlags.NONE,
                         5000, None).unpack()


def helper(method, args=None):
    name = "local.FrameRustTestHelper"
    call(method, args, name, "/local/FrameRustTestHelper", name)


def window(title, action):
    helper("Window", GLib.Variant("(ssi)", (title, action, 0)))


def check(what, predicate):
    pump(1.0)
    state = call("GetState")
    signal = last_signal[0]
    ok = predicate(*state) and signal is not None and predicate(*signal)
    print(f"{'ok  ' if ok else 'FAIL'} {what}: state={state}" +
          ("" if ok else f" last signal={signal}"), flush=True)
    if not ok:
        failed.append(what)


def paused(locked, monitors, focus):
    return any(fullscreen or maximized for _, fullscreen, maximized in monitors)


bus.signal_subscribe(NAME, NAME + "1", "StateChanged", PATH, None, Gio.DBusSignalFlags.NONE,
                     lambda *a: last_signal.__setitem__(0, a[5].unpack()))
version = call("Get", GLib.Variant("(ss)", (NAME + "1", "StateVersion")),
               interface="org.freedesktop.DBus.Properties")
print(f"ok   StateVersion={version[0]}")
try:
    call("GetState")
    failed.append("GetState before Register")
    print("FAIL GetState answered before Register()")
except GLib.Error:
    print("ok   GetState refused before Register()")
# The lock screen only keeps extensions that the settings (in memory here) enable.
helper("PersistEnabled", GLib.Variant("(as)", ([
    "frame-rust@zamiul-rashid.github.io", "frame-rust-test-helper@local"],)))
call("Register")
# `StateChanged` goes only to workers that have asked for the state.
call("GetState")
clients = [subprocess.Popen([sys.executable, __file__, "--window", app_id, title])
           for app_id, title in (("local.FrameRust.Client", "client"),
                                 ("io.github.frame_rust.Manager", "manager"))]
try:
    pump(4.0)
    window("client", "activate")
    check("normal windows do not pause", lambda *s: not paused(*s))
    window("client", "maximize")
    check("maximized pauses", lambda locked, m, f: m and m[0][2] and f[2] and not f[3])
    helper("ShowDesktop")
    check("show desktop resumes", lambda *s: not paused(*s))
    helper("ShowDesktop")
    check("leaving show desktop pauses again", paused)
    window("client", "minimize")
    check("minimized resumes", lambda *s: not paused(*s))
    window("client", "activate")
    check("restored pauses", paused)
    window("client", "unmaximize")
    window("client", "fullscreen")
    check("fullscreen pauses", lambda locked, m, f: m and m[0][1] and f[1] and f[3])
    window("client", "unfullscreen")
    check("unfullscreen resumes", lambda *s: not paused(*s))
    window("manager", "activate")
    window("manager", "maximize")
    check("the manager window counts like any application", paused)
    window("manager", "unmaximize")
    check("and resumes", lambda *s: not paused(*s))
    helper("Lock")
    check("lock is reported", lambda locked, m, f: locked and not m)
    helper("Unlock")
    check("unlock is reported", lambda locked, m, f: not locked)
finally:
    for client in clients:
        client.terminate()
print("FAILED: " + ", ".join(failed) if failed else "all checks passed")
sys.exit(1 if failed else 0)
