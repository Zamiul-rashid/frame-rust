// frame-rust GNOME Shell extension.
//
// Pins frame-rust wallpaper windows (ordinary xdg toplevels with app id
// `io.github.frame_rust.Wallpaper` and title `frame-rust-wallpaper@<connector>`) behind the
// desktop, hides them from Alt-Tab / overview / dash, and exposes the cursor and the monitor
// layout to the wallpaper worker over D-Bus (`io.github.frame_rust.Wallpaper1`).
//
// Two adoption paths:
//  * `Meta.Window.set_type` exists (GNOME 50 verified): make the window a DESKTOP-type window.
//  * Otherwise (GNOME 46): reparent the window actor into the shell background group, fake
//    `skip_taskbar` and filter the window's app out of `Shell.AppSystem.get_running`.
//
// Written from the GNOME Shell / Mutter / Clutter API documentation. No subprocesses, no
// unsafe mode, no eval.

import Gio from 'gi://Gio';
import GObject from 'gi://GObject';
import GLib from 'gi://GLib';
import Meta from 'gi://Meta';
import Mtk from 'gi://Mtk';
import Shell from 'gi://Shell';

import {Extension, InjectionManager} from 'resource:///org/gnome/shell/extensions/extension.js';
import * as Main from 'resource:///org/gnome/shell/ui/main.js';

const APP_ID = 'io.github.frame_rust.Wallpaper';
const TITLE_PREFIX = 'frame-rust-wallpaper@';
const BUS_NAME = 'io.github.frame_rust.Wallpaper';
const OBJECT_PATH = '/io/github/frame_rust/Wallpaper';
const PROTOCOL_VERSION = 1;
const CURSOR_MIN_INTERVAL_US = 33333; // <= 30 Hz

const DBUS_XML = `<node>
  <interface name="io.github.frame_rust.Wallpaper1">
    <property name="Version" type="u" access="read"/>
    <method name="GetMonitors">
      <arg type="a(siiiidb)" direction="out" name="monitors"/>
    </method>
    <signal name="CursorMoved">
      <arg type="i" name="x"/>
      <arg type="i" name="y"/>
      <arg type="i" name="monitor"/>
    </signal>
    <signal name="MonitorsChanged"/>
  </interface>
</node>`;

const DISPLAY_CONFIG_STATE_TYPE = '(ua((ssss)a(siiddada{sv})a{sv})a(iiduba(ssss)a{sv})a{sv})';

function isWallpaperWindow(w) {
    if (w.get_wm_class() !== APP_ID)
        return false;
    return (w.get_title() ?? '').startsWith(TITLE_PREFIX);
}

export default class FrameRustWallpaper extends Extension {
    enable() {
        try {
            this._enable();
        } catch (e) {
            // Leave nothing half-installed (D-Bus name, handlers, patches).
            this.disable();
            throw e;
        }
    }

    _enable() {
        this._useDesktopType = typeof Meta.Window.prototype.set_type === 'function';
        this._injections = new InjectionManager();
        this._watched = new Map();   // Meta.Window -> {ids: number[], adopted: object|null}
        this._connectors = [];       // [{connector, x, y}] from org.gnome.Mutter.DisplayConfig
        this._prevFocus = null;
        this._prevFocusId = 0;
        this._lowerSource = 0;
        this._focusSource = 0;
        this._cursorTimer = 0;
        this._cursorLast = 0;
        this._cursorPending = null;
        this._handlers = [];

        if (!this._useDesktopType)
            this._installFallbackPatches();

        this._exportDBus();

        this._connect(global.display, 'window-created', (_d, w) => this._watch(w));
        this._connect(global.display, 'notify::focus-window', () => this._onFocusChanged());
        this._connect(Main.layoutManager, 'monitors-changed', () => this._onMonitorsChanged());
        if (this._useDesktopType)
            this._connect(global.display, 'restacked', () => this._scheduleLower());
        this._connectCursor();

        this._refreshConnectors();

        // Windows that exist already (extension enabled after the worker started, or re-enabled
        // after the lock screen).
        for (const actor of global.get_window_actors())
            this._watch(actor.meta_window);
    }

    disable() {
        for (const [w, entry] of [...this._watched]) {
            for (const id of entry.ids)
                this._safeDisconnect(w, id);
            if (entry.adopted)
                this._release(entry.adopted);
        }
        this._watched.clear();

        for (const [obj, id] of this._handlers)
            this._safeDisconnect(obj, id);
        this._handlers = [];

        this._clearPrevFocus();
        for (const key of ['_lowerSource', '_focusSource', '_cursorTimer']) {
            if (this[key])
                GLib.source_remove(this[key]);
            this[key] = 0;
        }
        this._cursorPending = null;

        this._injections?.clear();
        this._injections = null;

        this._dbus?.unexport();
        this._dbus = null;
        if (this._busId) {
            Gio.bus_unown_name(this._busId);
            this._busId = 0;
        }
        this._connectors = [];
    }

    // ---------------------------------------------------------------- D-Bus

    _exportDBus() {
        this._dbus = Gio.DBusExportedObject.wrapJSObject(DBUS_XML, this);
        this._dbus.export(Gio.DBus.session, OBJECT_PATH);
        this._busId = Gio.bus_own_name_on_connection(Gio.DBus.session, BUS_NAME,
            Gio.BusNameOwnerFlags.NONE, null, null);
    }

    get Version() {
        return PROTOCOL_VERSION;
    }

    GetMonitors() {
        const rows = Main.layoutManager.monitors.map(m => [
            this._connectorFor(m),
            m.x, m.y, m.width, m.height,
            global.display.get_monitor_scale(m.index),
            m.index === Main.layoutManager.primaryIndex,
        ]);
        return new GLib.Variant('(a(siiiidb))', [rows]);
    }

    _connectorFor(monitor) {
        const hit = this._connectors.find(c => c.x === monitor.x && c.y === monitor.y);
        return hit ? hit.connector : '';
    }

    _refreshConnectors() {
        Gio.DBus.session.call('org.gnome.Mutter.DisplayConfig', '/org/gnome/Mutter/DisplayConfig',
            'org.gnome.Mutter.DisplayConfig', 'GetCurrentState', null,
            new GLib.VariantType(DISPLAY_CONFIG_STATE_TYPE), Gio.DBusCallFlags.NONE, -1, null,
            (conn, res) => {
                try {
                    const [, , logical] = conn.call_finish(res).recursiveUnpack();
                    if (!this._dbus)
                        return; // disabled meanwhile
                    // logical monitor: [x, y, scale, transform, primary, [[connector, ...]], props]
                    this._connectors = logical.map(l => ({x: l[0], y: l[1], connector: l[5][0][0]}));
                } catch (e) {
                    console.warn(`frame-rust: DisplayConfig.GetCurrentState failed: ${e.message}`);
                }
            });
    }

    _emit(name, signature, args) {
        try {
            this._dbus?.emit_signal(name, signature ? new GLib.Variant(signature, args) : null);
        } catch (e) {
            console.warn(`frame-rust: emitting ${name} failed: ${e.message}`);
        }
    }

    // ---------------------------------------------------------------- cursor

    // Event-driven, no polling. `Meta.CursorTracker::position-invalidated` fires for every pointer
    // move and, unlike `global.stage` `captured-event`, kept firing after the pointer had clicked
    // a Wayland client window (stage events went silent in the GNOME 50 headless tests).
    _connectCursor() {
        // `Backend.get_cursor_tracker` appeared after GNOME 46, where the display accessor is used.
        const tracker = global.backend.get_cursor_tracker?.() ??
            Meta.CursorTracker.get_for_display(global.display);
        this._connect(tracker, 'position-invalidated', () => {
            const [x, y] = global.get_pointer();
            this._onMotion(x, y);
        });
    }

    _onMotion(x, y) {
        const now = GLib.get_monotonic_time();
        if (now - this._cursorLast >= CURSOR_MIN_INTERVAL_US && !this._cursorTimer) {
            this._emitCursor(x, y, now);
            return;
        }
        // Throttled: remember the newest position and flush it when the interval has elapsed,
        // so the final resting position is never lost.
        this._cursorPending = [x, y];
        if (!this._cursorTimer) {
            const waitMs = Math.max(1, Math.ceil((CURSOR_MIN_INTERVAL_US - (now - this._cursorLast)) / 1000));
            this._cursorTimer = GLib.timeout_add(GLib.PRIORITY_DEFAULT, waitMs, () => {
                this._cursorTimer = 0;
                const p = this._cursorPending;
                this._cursorPending = null;
                if (p)
                    this._emitCursor(p[0], p[1], GLib.get_monotonic_time());
                return GLib.SOURCE_REMOVE;
            });
        }
    }

    _emitCursor(x, y, now) {
        this._cursorLast = now;
        const ix = Math.round(x);
        const iy = Math.round(y);
        const monitor = global.display.get_monitor_index_for_rect(
            new Mtk.Rectangle({x: ix, y: iy, width: 1, height: 1}));
        this._emit('CursorMoved', '(iii)', [ix, iy, monitor]);
    }

    // ---------------------------------------------------------------- window watching

    _connect(obj, signal, fn) {
        this._handlers.push([obj, obj.connect(signal, fn)]);
    }

    _safeDisconnect(obj, id) {
        try {
            obj.disconnect(id);
        } catch (_e) {
            // object already finalized
        }
    }

    // wm_class and title are not known yet at `window-created`, so every new window is watched
    // until it either matches or goes away.
    _watch(w) {
        if (this._watched.has(w))
            return;
        const entry = {ids: [], adopted: null};
        this._watched.set(w, entry);
        const check = () => this._check(w);
        entry.ids.push(w.connect('notify::title', check));
        entry.ids.push(w.connect('notify::wm-class', check));
        entry.ids.push(w.connect('shown', check));
        entry.ids.push(w.connect('unmanaged', () => this._forget(w)));
        check();
    }

    _forget(w) {
        const entry = this._watched.get(w);
        if (!entry)
            return;
        this._watched.delete(w);
        // The adopted state dies with the window; nothing to restore.
        if (entry.adopted)
            this._dropAdoptedSignals(entry.adopted);
        if (this._prevFocus === w)
            this._clearPrevFocus();
    }

    _check(w) {
        const entry = this._watched.get(w);
        if (!entry || entry.adopted)
            return;
        if (!isWallpaperWindow(w) || !w.get_compositor_private())
            return;
        entry.adopted = this._adopt(w);
    }

    // ---------------------------------------------------------------- adoption

    _monitorRect(w) {
        const name = (w.get_title() ?? '').slice(TITLE_PREFIX.length);
        let index = -1;
        try {
            index = global.backend.get_monitor_manager().get_monitor_for_connector(name);
        } catch (_e) {
            // unknown connector
        }
        if (index < 0 || index >= Main.layoutManager.monitors.length)
            index = Main.layoutManager.primaryIndex;
        return Main.layoutManager.monitors[index];
    }

    _adopt(w) {
        const actor = w.get_compositor_private();
        const st = {w, actor, origParent: actor.get_parent(), ids: [], desktopType: this._useDesktopType};

        if (st.desktopType) {
            w.set_type(Meta.WindowType.DESKTOP);
        } else {
            // GNOME 46 path. Own getter so JS consumers (Alt-Tab, overview) skip the window.
            Object.defineProperty(w, 'skip_taskbar', {get: () => true, configurable: true});
        }
        w.stick();
        this._place(st);
        if (!st.desktopType) {
            const group = Main.layoutManager._backgroundGroup;
            if (group && st.origParent) {
                st.origParent.remove_child(actor);
                group.add_child(actor);
            } else {
                console.warn('frame-rust: background group unavailable, window stays a normal window');
            }
        } else {
            this._lowerIfNeeded(st);
        }
        st.ids.push(w.connect('size-changed', () => this._place(st)));
        st.ids.push(w.connect('position-changed', () => this._place(st)));

        // A DESKTOP-type window takes focus on map; give it back right away.
        if (w.has_focus())
            this._scheduleFocusRestore();
        return st;
    }

    _place(st) {
        const m = this._monitorRect(st.w);
        if (!m)
            return;
        const r = st.w.get_frame_rect();
        if (r.x === m.x && r.y === m.y && r.width === m.width && r.height === m.height)
            return;
        st.w.move_resize_frame(true, m.x, m.y, m.width, m.height);
    }

    _dropAdoptedSignals(st) {
        for (const id of st.ids)
            this._safeDisconnect(st.w, id);
        st.ids = [];
    }

    // Undo everything for a window that is still alive.
    _release(st) {
        this._dropAdoptedSignals(st);
        const {w, actor} = st;
        try {
            if (st.desktopType) {
                w.unstick();
                w.set_type(Meta.WindowType.NORMAL);
            } else {
                delete w.skip_taskbar;
                w.unstick();
                const parent = actor.get_parent();
                if (st.origParent && parent && parent !== st.origParent) {
                    parent.remove_child(actor);
                    st.origParent.add_child(actor);
                }
            }
        } catch (e) {
            console.warn(`frame-rust: releasing window failed: ${e.message}`);
        }
    }

    _adoptedStates() {
        const out = [];
        for (const entry of this._watched.values()) {
            if (entry.adopted)
                out.push(entry.adopted);
        }
        return out;
    }

    _isAdopted(w) {
        return this._watched.get(w)?.adopted != null;
    }

    // ---------------------------------------------------------------- stacking (DESKTOP path only)

    _scheduleLower() {
        if (this._lowerSource)
            return;
        this._lowerSource = GLib.idle_add(GLib.PRIORITY_DEFAULT_IDLE, () => {
            this._lowerSource = 0;
            for (const st of this._adoptedDesktopStates())
                this._lowerIfNeeded(st);
            return GLib.SOURCE_REMOVE;
        });
    }

    _adoptedDesktopStates() {
        return this._adoptedStates().filter(st => st.desktopType);
    }

    // Keep our window at the bottom of the DESKTOP layer, below other desktop-type windows
    // (e.g. a desktop icons extension). Only acts when it is not already the lowest, which also
    // keeps `lower()` from retriggering itself through `restacked`.
    _lowerIfNeeded(st) {
        const layerWindows = global.get_window_actors()
            .map(a => a.meta_window)
            .filter(x => x.get_window_type() === Meta.WindowType.DESKTOP);
        if (layerWindows.length < 2)
            return;
        const sorted = global.display.sort_windows_by_stacking(layerWindows);
        if (sorted[0] !== st.w)
            st.w.lower();
    }

    // ---------------------------------------------------------------- focus

    _onFocusChanged() {
        const f = global.display.focus_window;
        if (!f)
            return;
        if (this._isAdopted(f))
            this._scheduleFocusRestore();
        else
            this._setPrevFocus(f);
    }

    _setPrevFocus(w) {
        if (this._prevFocus === w)
            return;
        this._clearPrevFocus();
        this._prevFocus = w;
        const signal = hasSignal(w, 'unmanaging') ? 'unmanaging' : 'unmanaged';
        this._prevFocusId = w.connect(signal, () => this._clearPrevFocus());
    }

    _clearPrevFocus() {
        if (this._prevFocus && this._prevFocusId)
            this._safeDisconnect(this._prevFocus, this._prevFocusId);
        this._prevFocus = null;
        this._prevFocusId = 0;
    }

    _scheduleFocusRestore() {
        if (this._focusSource)
            return;
        this._focusSource = GLib.idle_add(GLib.PRIORITY_DEFAULT, () => {
            this._focusSource = 0;
            const current = global.display.focus_window;
            if (!current || !this._isAdopted(current))
                return GLib.SOURCE_REMOVE;
            const time = global.get_current_time();
            const prev = this._prevFocus;
            try {
                if (prev && prev.get_compositor_private())
                    prev.activate(time);
                else
                    global.display.unset_input_focus(time);
            } catch (e) {
                console.warn(`frame-rust: restoring focus failed: ${e.message}`);
            }
            return GLib.SOURCE_REMOVE;
        });
    }

    // ---------------------------------------------------------------- monitors

    _onMonitorsChanged() {
        this._refreshConnectors();
        for (const st of this._adoptedStates())
            this._place(st);
        this._emit('MonitorsChanged', null, null);
    }

    // ---------------------------------------------------------------- GNOME 46 fallback patches

    _installFallbackPatches() {
        const isWallpaperApp = app => {
            const windows = app.get_windows();
            return windows.length > 0 && windows.every(w => w.get_wm_class() === APP_ID);
        };
        this._injections.overrideMethod(Shell.AppSystem.prototype, 'get_running',
            original => function (...args) {
                return original.apply(this, args).filter(app => !isWallpaperApp(app));
            });
    }
}

// `unmanaging` (emitted before the window is torn down) exists on newer Mutter only.
function hasSignal(obj, name) {
    return GObject.signal_lookup(name, obj.constructor.$gtype) !== 0;
}
