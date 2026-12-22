// frame-rust GNOME Shell extension.
//
// Pins frame-rust wallpaper windows (ordinary xdg toplevels with app id
// `io.github.frame_rust.Wallpaper` and title `frame-rust-wallpaper@<connector>`) behind the
// desktop, hides them from Alt-Tab / overview / dash, and exposes the cursor, the monitor
// layout and the window state used for auto-pause to the wallpaper worker over D-Bus
// (`io.github.frame_rust.Wallpaper1`).
//
// Only windows owned by a process that called `Register()` on the D-Bus interface are adopted, and
// the cursor, layout and state signals are sent (unicast) to registered workers only.
//
// Versioning: `Version` is the base protocol and stays 1, so older workers keep working.
// The window state (`StateVersion`, `GetState`, `StateChanged`) is an optional addition. A
// package upgrade leaves the old extension loaded until the next login, so any change of the
// state's format must raise `StateVersion`, and `StateChanged` goes only to workers that have
// called `GetState` (which they do after checking the version).
//
// Adoption reparents the window actor into a group of our own inside the shell background group,
// on top of the stock background (Mutter restacks window actors inside their parent, which would
// put a direct child of the background group under the stock background). It is then painted
// below every window, whatever Mutter's stacking order says, so a
// desktop icons extension (whose window is DESKTOP-type and keeps itself at the bottom of the
// stack) stays above the wallpaper without the two restacking against each other. In addition:
//  * `Meta.Window.set_type` exists (GNOME 50 verified): make the window a DESKTOP-type window,
//    which also lets it cover the whole monitor.
//  * Otherwise (GNOME 46): fake `skip_taskbar` and filter the window's app out of
//    `Shell.AppSystem.get_running`.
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
// 1: focused window as geometry (development builds only). 2: a "covers the monitor" flag.
const STATE_VERSION = 2;
const STATE_DELAY_MS = 100;
// (locked, [(connector, fullscreen, maximized)], focused window:
// (connector, fullscreen, maximized, covers the whole monitor, pid))
// Deliberately no title, application name or geometry: see docs/linux/GNOME.md.
const STATE_SIGNATURE = '(ba(sbb)(sbbbu))';
const NO_FOCUS = ['', false, false, false, 0];
const COVER_TOLERANCE_PX = 2;
const CONNECTOR_RETRIES = 5;
const CONNECTOR_RETRY_MS = 1000;
// Desktop icon windows cover the whole desktop and take focus when it is clicked.
const DESKTOP_ICON_APPS = ['com.rastersoft.ding', 'com.desktop.ding'];
const STATE_WINDOW_SIGNALS = ['notify::minimized', 'notify::fullscreen',
    'notify::maximized-horizontally', 'notify::maximized-vertically',
    'position-changed', 'size-changed', 'workspace-changed'];
const CURSOR_MIN_INTERVAL_US = 33333; // <= 30 Hz
const INTERFACE_NAME = 'io.github.frame_rust.Wallpaper1';

const DBUS_XML = `<node>
  <interface name="io.github.frame_rust.Wallpaper1">
    <property name="Version" type="u" access="read"/>
    <method name="Register"/>
    <method name="GetMonitors">
      <arg type="a(siiiidb)" direction="out" name="monitors"/>
    </method>
    <signal name="CursorMoved">
      <arg type="i" name="x"/>
      <arg type="i" name="y"/>
      <arg type="i" name="monitor"/>
    </signal>
    <signal name="MonitorsChanged"/>
    <property name="StateVersion" type="u" access="read"/>
    <method name="GetState">
      <arg type="b" direction="out" name="locked"/>
      <arg type="a(sbb)" direction="out" name="monitors"/>
      <arg type="(sbbbu)" direction="out" name="focus"/>
    </method>
    <signal name="StateChanged">
      <arg type="b" name="locked"/>
      <arg type="a(sbb)" name="monitors"/>
      <arg type="(sbbbu)" name="focus"/>
    </signal>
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
        this._holder = null;         // group of the wallpaper actors, inside the background group
        this._workers = new Map();    // unique bus name -> {pid, watchId}
        this._cursorHandler = null;   // [tracker, id] while at least one worker is registered
        this._prevFocus = null;
        this._prevFocusId = 0;
        this._focusSource = 0;
        this._cursorTimer = 0;
        this._cursorLast = 0;
        this._cursorPending = null;
        this._handlers = [];
        this._stateHandlers = [];    // only while at least one worker is registered
        this._stateSource = 0;
        this._lastState = null;      // printed form of the last state sent
        this._connectors = null;     // Map monitor index -> connector
        this._connectorSource = 0;   // pending retry of a failed connector read

        if (!this._useDesktopType)
            this._installFallbackPatches();

        this._exportDBus();

        this._connect(global.display, 'window-created', (_d, w) => this._watch(w));
        this._connect(global.display, 'notify::focus-window', () => this._onFocusChanged());
        this._connect(Main.layoutManager, 'monitors-changed', () => this._onMonitorsChanged());
        this._connect(global.display, 'window-created', () => this._scheduleState());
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
        this._holder?.destroy();
        this._holder = null;

        for (const [obj, id] of this._handlers)
            this._safeDisconnect(obj, id);
        this._handlers = [];

        this._clearPrevFocus();
        this._disconnectCursor();
        this._disconnectState();
        for (const [, worker] of this._workers)
            Gio.bus_unwatch_name(worker.watchId);
        this._workers.clear();
        for (const key of ['_focusSource', '_cursorTimer']) {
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
    }

    // ---------------------------------------------------------------- D-Bus

    _exportDBus() {
        this._dbus = Gio.DBusExportedObject.wrapJSObject(DBUS_XML, this);
        this._dbus.export(Gio.DBus.session, OBJECT_PATH);
        this._busId = Gio.bus_own_name_on_connection(Gio.DBus.session, BUS_NAME,
            Gio.BusNameOwnerFlags.NONE, null, null);
    }

    // Asks the shell's registry of workers to adopt windows of the caller's process. Resolving
    // the caller's PID is asynchronous, so the reply is sent once the registration is complete.
    RegisterAsync(_params, invocation) {
        const sender = invocation.get_sender();
        if (!sender) {
            invocation.return_dbus_error('org.freedesktop.DBus.Error.Failed', 'no sender');
            return;
        }
        Gio.DBus.session.call('org.freedesktop.DBus', '/org/freedesktop/DBus',
            'org.freedesktop.DBus', 'GetConnectionUnixProcessID',
            new GLib.Variant('(s)', [sender]), new GLib.VariantType('(u)'),
            Gio.DBusCallFlags.NONE, -1, null, (conn, res) => {
                try {
                    const [pid] = conn.call_finish(res).deepUnpack();
                    if (!this._dbus)
                        throw new Error('extension disabled');
                    this._addWorker(sender, pid);
                    invocation.return_value(new GLib.Variant('()', []));
                } catch (e) {
                    invocation.return_dbus_error('org.freedesktop.DBus.Error.Failed',
                        `registration failed: ${e.message}`);
                }
            });
    }

    _addWorker(name, pid) {
        if (this._workers.has(name))
            return;
        const watchId = Gio.bus_watch_name_on_connection(Gio.DBus.session, name,
            Gio.BusNameWatcherFlags.NONE, null, () => this._removeWorker(name));
        this._workers.set(name, {pid, watchId});
        this._syncCursor();
        this._syncState();
        // The worker registers before it maps its windows, but a window may already be waiting.
        for (const w of this._watched.keys())
            this._check(w);
    }

    _removeWorker(name) {
        const worker = this._workers.get(name);
        if (!worker)
            return;
        this._workers.delete(name);
        Gio.bus_unwatch_name(worker.watchId);
        this._syncCursor();
        this._syncState();
    }

    _isRegisteredPid(pid) {
        if (!pid)
            return false;
        for (const worker of this._workers.values()) {
            if (worker.pid === pid)
                return true;
        }
        return false;
    }

    get Version() {
        return PROTOCOL_VERSION;
    }

    // Connector names are resolved fresh so a reply never carries an unknown connector.
    GetMonitorsAsync(_params, invocation) {
        this._fetchConnectors().then(connectors => {
            const rows = [];
            for (const m of Main.layoutManager.monitors) {
                const connector = connectors.get(m.index);
                if (!connector)
                    throw new Error(`no connector for monitor ${m.index}`);
                rows.push([connector, m.x, m.y, m.width, m.height,
                    global.display.get_monitor_scale(m.index),
                    m.index === Main.layoutManager.primaryIndex]);
            }
            invocation.return_value(new GLib.Variant('(a(siiiidb))', [rows]));
        }).catch(e => {
            invocation.return_dbus_error('org.freedesktop.DBus.Error.Failed', `${e.message}`);
        });
    }

    get StateVersion() {
        return STATE_VERSION;
    }

    GetStateAsync(_params, invocation) {
        if (!this._workers.has(invocation.get_sender())) {
            invocation.return_dbus_error('org.freedesktop.DBus.Error.AccessDenied',
                'call Register() first');
            return;
        }
        const worker = this._workers.get(invocation.get_sender());
        this._refreshConnectors().then(() => {
            worker.wantsState = true;
            invocation.return_value(new GLib.Variant(STATE_SIGNATURE, this._state()));
            // The caller may now be ahead of the last broadcast: send the next one anyway.
            this._lastState = null;
            this._scheduleState();
        }).catch(e => {
            invocation.return_dbus_error('org.freedesktop.DBus.Error.Failed', `${e.message}`);
        });
    }

    // Maps monitor index -> connector using org.gnome.Mutter.DisplayConfig. Keyed by the index the
    // shell itself reports for a connector, so mirrored monitors cannot collide.
    _fetchConnectors() {
        return new Promise((resolve, reject) => {
            Gio.DBus.session.call('org.gnome.Mutter.DisplayConfig', '/org/gnome/Mutter/DisplayConfig',
                'org.gnome.Mutter.DisplayConfig', 'GetCurrentState', null,
                new GLib.VariantType(DISPLAY_CONFIG_STATE_TYPE), Gio.DBusCallFlags.NONE, -1, null,
                (conn, res) => {
                    try {
                        const [, , logical] = conn.call_finish(res).recursiveUnpack();
                        const monitorManager = global.backend.get_monitor_manager();
                        const map = new Map();
                        // logical monitor: [x, y, scale, transform, primary, [[connector, ...], ...], props]
                        for (const l of logical) {
                            for (const m of l[5]) {
                                const index = monitorManager.get_monitor_for_connector(m[0]);
                                if (index >= 0 && !map.has(index))
                                    map.set(index, m[0]);
                            }
                        }
                        resolve(map);
                    } catch (e) {
                        reject(e);
                    }
                });
        });
    }

    _isLocked() {
        return Boolean(Main.sessionMode.isLocked || Main.screenShield?.locked);
    }

    // Signals go to registered workers only (unicast), and never while the session is locked.
    _emit(name, signature, args) {
        if (this._workers.size === 0 || this._isLocked())
            return;
        this._emitVariant(name, signature ? new GLib.Variant(signature, args) : null);
    }

    _emitVariant(name, params, wanted = () => true) {
        for (const [worker, info] of [...this._workers]) {
            if (!wanted(info))
                continue;
            try {
                Gio.DBus.session.emit_signal(worker, OBJECT_PATH, INTERFACE_NAME, name, params);
            } catch (e) {
                console.warn(`frame-rust: emitting ${name} failed: ${e.message}`);
            }
        }
    }

    // ---------------------------------------------------------------- window state

    _refreshConnectors() {
        return this._fetchConnectors().then(connectors => {
            this._connectors = connectors;
        });
    }

    // State tracking only runs while at least one worker is registered.
    _syncState() {
        if (this._workers.size === 0) {
            this._disconnectState();
            return;
        }
        if (this._stateHandlers.length > 0)
            return;
        const listen = (obj, signal) => {
            // `signal_lookup` rejects detailed names such as `notify::focus-window`.
            if (obj && hasSignal(obj, signal.split('::')[0]))
                this._stateHandlers.push([obj, obj.connect(signal, () => this._scheduleState())]);
        };
        listen(global.display, 'notify::focus-window');
        listen(global.workspace_manager, 'active-workspace-changed');
        // "Show Desktop" hides windows without minimizing them.
        listen(global.workspace_manager, 'showing-desktop-changed');
        // These two are plain JS signal emitters, without GObject signal lookup.
        for (const [obj, signal] of [[Main.sessionMode, 'updated'],
            [Main.screenShield, 'locked-changed']]) {
            if (obj)
                this._stateHandlers.push([obj, obj.connect(signal, () => this._scheduleState())]);
        }
        this._lastState = null;
        this._loadConnectors(CONNECTOR_RETRIES);
    }

    // Without connectors no window can be attributed to a monitor, so a failed read is retried.
    _loadConnectors(retries) {
        if (this._connectorSource)
            GLib.source_remove(this._connectorSource);
        this._connectorSource = 0;
        this._refreshConnectors().then(() => this._scheduleState()).catch(e => {
            console.warn(`frame-rust: reading connectors failed: ${e.message}`);
            if (retries <= 0 || this._connectorSource || this._stateHandlers.length === 0)
                return;
            this._connectorSource = GLib.timeout_add(GLib.PRIORITY_DEFAULT, CONNECTOR_RETRY_MS, () => {
                this._connectorSource = 0;
                this._loadConnectors(retries - 1);
                return GLib.SOURCE_REMOVE;
            });
        });
    }

    _disconnectState() {
        for (const [obj, id] of this._stateHandlers)
            this._safeDisconnect(obj, id);
        this._stateHandlers = [];
        if (this._stateSource)
            GLib.source_remove(this._stateSource);
        this._stateSource = 0;
        if (this._connectorSource)
            GLib.source_remove(this._connectorSource);
        this._connectorSource = 0;
        this._lastState = null;
    }

    // Coalesces bursts (dragging, workspace animations) into one signal.
    _scheduleState() {
        if (this._stateSource || this._stateHandlers.length === 0)
            return;
        this._stateSource = GLib.timeout_add(GLib.PRIORITY_DEFAULT, STATE_DELAY_MS, () => {
            this._stateSource = 0;
            this._sendState();
            return GLib.SOURCE_REMOVE;
        });
    }

    // Unlike the cursor and layout signals this one is also sent while locked: it is how the
    // worker learns about the lock. A locked state carries no window information.
    _sendState() {
        const params = new GLib.Variant(STATE_SIGNATURE, this._state());
        const printed = params.print(false);
        if (printed === this._lastState)
            return;
        this._lastState = printed;
        this._emitVariant('StateChanged', params, worker => worker.wantsState);
    }

    // Application windows that can hide the wallpaper; never our own or the desktop's.
    _countsForPause(w) {
        const types = [Meta.WindowType.NORMAL, Meta.WindowType.DIALOG,
            Meta.WindowType.MODAL_DIALOG, Meta.WindowType.UTILITY];
        return types.includes(w.get_window_type()) &&
            w.get_wm_class() !== APP_ID &&
            !DESKTOP_ICON_APPS.includes(w.get_wm_class()) &&
            !w.skip_taskbar &&
            !this._isRegisteredPid(w.get_pid()) &&
            !w.minimized &&
            w.showing_on_its_workspace() &&
            w.located_on_workspace(global.workspace_manager.get_active_workspace());
    }

    _state() {
        if (this._isLocked())
            return [true, [], NO_FOCUS];
        const connectors = this._connectors ?? new Map();
        const monitors = new Map(); // connector -> [connector, fullscreen, maximized]
        for (const actor of global.get_window_actors()) {
            const w = actor.meta_window;
            if (!w || !this._countsForPause(w))
                continue;
            const connector = connectors.get(w.get_monitor());
            if (!connector)
                continue;
            const row = monitors.get(connector) ?? [connector, false, false];
            row[1] ||= w.is_fullscreen();
            row[2] ||= isMaximized(w);
            monitors.set(connector, row);
        }

        let focus = NO_FOCUS;
        const f = global.display.focus_window;
        if (f && this._countsForPause(f)) {
            const index = f.get_monitor();
            const m = Main.layoutManager.monitors[index];
            const connector = connectors.get(index);
            if (m && connector) {
                const fullscreen = f.is_fullscreen();
                const maximized = isMaximized(f);
                // A maximized window on a panel-less monitor is not "borderless fullscreen".
                const covers = fullscreen || (!maximized && coversMonitor(f.get_frame_rect(), m));
                focus = [connector, fullscreen, maximized, covers, Math.max(0, f.get_pid())];
            }
        }
        return [false, [...monitors.values()], focus];
    }

    // ---------------------------------------------------------------- cursor

    // Event-driven, no polling. `Meta.CursorTracker::position-invalidated` fires for every pointer
    // move and, unlike `global.stage` `captured-event`, kept firing after the pointer had clicked
    // a Wayland client window (stage events went silent in the GNOME 50 headless tests).
    _connectCursor() {
        if (this._cursorHandler)
            return;
        // `Backend.get_cursor_tracker` appeared after GNOME 46, where the display accessor is used.
        const tracker = global.backend.get_cursor_tracker?.() ??
            Meta.CursorTracker.get_for_display(global.display);
        const id = tracker.connect('position-invalidated', () => {
            const [x, y] = global.get_pointer();
            this._onMotion(x, y);
        });
        this._cursorHandler = [tracker, id];
    }

    _disconnectCursor() {
        if (this._cursorHandler) {
            this._safeDisconnect(...this._cursorHandler);
            this._cursorHandler = null;
        }
        if (this._cursorTimer) {
            GLib.source_remove(this._cursorTimer);
            this._cursorTimer = 0;
        }
        this._cursorPending = null;
    }

    // Cursor tracking only runs while at least one worker is registered.
    _syncCursor() {
        if (this._workers.size > 0)
            this._connectCursor();
        else
            this._disconnectCursor();
    }

    _onMotion(x, y) {
        if (this._isLocked())
            return;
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
        if (hasSignal(w, 'configure'))
            entry.ids.push(w.connect('configure', (_w, config) => this._configure(w, config)));
        entry.ids.push(w.connect('unmanaged', () => this._forget(w)));
        for (const signal of STATE_WINDOW_SIGNALS)
            entry.ids.push(w.connect(signal, () => this._scheduleState()));
        check();
    }

    _forget(w) {
        const entry = this._watched.get(w);
        if (!entry)
            return;
        this._watched.delete(w);
        this._scheduleState();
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
        // Only windows of a registered worker process are ours; anyone else can set the same
        // app id and title.
        if (!this._isRegisteredPid(w.get_pid()))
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

    // Mutter 49+: put a new wallpaper window on its monitor with its initial configuration, so
    // that it is never shown anywhere else.
    _configure(w, config) {
        this._check(w);
        if (!this._isAdopted(w) || !config.get_is_initial())
            return;
        const m = this._monitorRect(w);
        if (!m)
            return;
        config.set_position(m.x, m.y);
        config.set_size(m.width, m.height);
    }

    _adopt(w) {
        const actor = w.get_compositor_private();
        const st = {w, actor, origParent: actor.get_parent(), ids: [], desktopType: this._useDesktopType};
        // A new window on Mutter 49+ must not be moved before it is shown: GNOME 51 warns
        // (`priv->is_ready`) and then warns on every later move. Older versions have no
        // `configure` signal and place it at once. A window with a size is past that point.
        st.ready = !hasSignal(w, 'configure') || w.get_frame_rect().width > 0;
        if (!st.ready) {
            st.ids.push(w.connect('shown', () => {
                st.ready = true;
                this._place(st);
            }));
        }

        if (st.desktopType) {
            w.set_type(Meta.WindowType.DESKTOP);
        } else {
            // GNOME 46 path. Own getter so JS consumers (Alt-Tab, overview) skip the window.
            Object.defineProperty(w, 'skip_taskbar', {get: () => true, configurable: true});
        }
        w.stick();
        this._place(st);
        const holder = this._wallpaperGroup();
        if (holder && st.origParent) {
            st.origParent.remove_child(actor);
            holder.add_child(actor);
        } else {
            console.warn('frame-rust: background group unavailable, wallpaper stays in the window stack');
        }
        st.ids.push(w.connect('size-changed', () => this._place(st)));
        st.ids.push(w.connect('position-changed', () => this._place(st)));

        // A DESKTOP-type window takes focus on map; give it back right away.
        if (w.has_focus())
            this._scheduleFocusRestore();
        return st;
    }

    // The group the wallpaper actors live in, above the stock background actors, which the shell
    // adds at the bottom of the background group. `null` if the shell has no background group.
    _wallpaperGroup() {
        const background = Main.layoutManager._backgroundGroup;
        if (!this._holder && background) {
            this._holder = new Meta.BackgroundGroup();
            background.add_child(this._holder);
        }
        return this._holder;
    }

    _place(st) {
        if (!st.ready)
            return;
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
            const parent = actor.get_parent();
            if (st.origParent && parent && parent !== st.origParent) {
                parent.remove_child(actor);
                st.origParent.add_child(actor);
            }
            w.unstick();
            if (st.desktopType)
                w.set_type(Meta.WindowType.NORMAL);
            else
                delete w.skip_taskbar;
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
            const time = global.display.get_current_time_roundtrip();
            const prev = this._prevFocus;
            try {
                // `focus()` only moves the keyboard focus: unlike `activate()` it never raises,
                // unminimizes or switches workspaces. Give the focus back only to a window that is
                // showing on the active workspace; otherwise (the last window was minimized or we
                // changed to an empty workspace) leave nothing focused.
                if (prev && prev.get_compositor_private() && this._canRestoreFocusTo(prev))
                    prev.focus(time);
                else
                    global.display.unset_input_focus(time);
            } catch (e) {
                console.warn(`frame-rust: restoring focus failed: ${e.message}`);
            }
            return GLib.SOURCE_REMOVE;
        });
    }

    _canRestoreFocusTo(w) {
        return !w.minimized && w.showing_on_its_workspace() &&
            w.located_on_workspace(global.workspace_manager.get_active_workspace());
    }

    // ---------------------------------------------------------------- monitors

    _onMonitorsChanged() {
        for (const st of this._adoptedStates())
            this._place(st);
        this._emit('MonitorsChanged', null, null);
        if (this._stateHandlers.length > 0)
            this._loadConnectors(CONNECTOR_RETRIES);
    }

    // ---------------------------------------------------------------- GNOME 46 fallback patches

    _installFallbackPatches() {
        const isWallpaperApp = app => {
            const windows = app.get_windows();
            return windows.length > 0 &&
                windows.every(w => w.get_wm_class() === APP_ID && this._isAdopted(w));
        };
        this._injections.overrideMethod(Shell.AppSystem.prototype, 'get_running',
            original => function (...args) {
                return original.apply(this, args).filter(app => !isWallpaperApp(app));
            });
    }
}

function coversMonitor(r, m) {
    const t = COVER_TOLERANCE_PX;
    return r.x <= m.x + t && r.y <= m.y + t &&
        r.x + r.width >= m.x + m.width - t && r.y + r.height >= m.y + m.height - t;
}

function isMaximized(w) {
    return w.maximized_horizontally && w.maximized_vertically;
}

// `unmanaging` (emitted before the window is torn down) exists on newer Mutter only.
function hasSignal(obj, name) {
    return GObject.signal_lookup(name, obj.constructor.$gtype) !== 0;
}
