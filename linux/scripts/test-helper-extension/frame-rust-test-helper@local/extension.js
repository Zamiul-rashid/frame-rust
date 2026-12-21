// TEST ONLY. Loaded by linux/scripts/headless-gnome.sh into an isolated headless shell.
// Never packaged, never installed into a real session. Uses unsafe mode on purpose.

import Clutter from 'gi://Clutter';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import Meta from 'gi://Meta';
import Shell from 'gi://Shell';

import {Extension} from 'resource:///org/gnome/shell/extensions/extension.js';
import * as Main from 'resource:///org/gnome/shell/ui/main.js';

Gio._promisify(Shell.Screenshot.prototype, 'screenshot');

const NAME = 'local.FrameRustTestHelper';
const PATH = '/local/FrameRustTestHelper';
const XML = `<node><interface name="${NAME}">
  <method name="Screenshot"><arg type="s" direction="in" name="path"/></method>
  <method name="TabList"><arg type="s" direction="out" name="json"/></method>
  <method name="SetLayout"><arg type="s" direction="in" name="spec"/></method>
  <method name="SetExtensionEnabled"><arg type="s" direction="in" name="uuid"/><arg type="b" direction="in" name="on"/></method>
  <method name="PersistEnabled"><arg type="as" direction="in" name="uuids"/></method>
  <method name="Click"><arg type="i" direction="in" name="x"/><arg type="i" direction="in" name="y"/></method>
  <method name="Move"><arg type="i" direction="in" name="x"/><arg type="i" direction="in" name="y"/></method>
  <method name="Window"><arg type="s" direction="in" name="title"/><arg type="s" direction="in" name="action"/><arg type="i" direction="in" name="monitor"/></method>
  <method name="ShowDesktop"/>
  <method name="Drag"><arg type="i" direction="in" name="x1"/><arg type="i" direction="in" name="y1"/><arg type="i" direction="in" name="x2"/><arg type="i" direction="in" name="y2"/></method>
  <method name="RightClick"><arg type="i" direction="in" name="x"/><arg type="i" direction="in" name="y"/></method>
  <method name="Workspace"><arg type="i" direction="in" name="index"/></method>
  <method name="Stack"><arg type="s" direction="out" name="json"/></method>
  <method name="Lock"/><method name="Unlock"/><method name="ShowOverview"/><method name="HideOverview"/>
</interface></node>`;
const STATE_TYPE = '(ua((ssss)a(siiddada{sv})a{sv})a(iiduba(ssss)a{sv})a{sv})';

export default class FrameRustTestHelper extends Extension {
    enable() {
        // Defence in depth: unsafe mode only inside the isolated sessions of headless-gnome.sh.
        if (!Main.sessionMode.currentMode.startsWith('frame-headless-')) {
            console.warn('frame-rust test helper: not a frame-headless-* session, staying disabled');
            return;
        }
        global.context.unsafe_mode = true;
        this._restacked = 0;
        this._restackedId = global.display.connect('restacked', () => this._restacked++);
        this._dbus = Gio.DBusExportedObject.wrapJSObject(XML, this);
        this._dbus.export(Gio.DBus.session, PATH);
        this._busId = Gio.bus_own_name_on_connection(Gio.DBus.session, NAME,
            Gio.BusNameOwnerFlags.NONE, null, null);
    }

    disable() {
        if (this._restackedId)
            global.display.disconnect(this._restackedId);
        this._restackedId = 0;
        this._dbus?.unexport();
        this._dbus = null;
        if (this._busId)
            Gio.bus_unown_name(this._busId);
        this._busId = 0;
    }

    async Screenshot(path) {
        const shooter = new Shell.Screenshot();
        const stream = Gio.File.new_for_path(path)
            .replace(null, false, Gio.FileCreateFlags.NONE, null);
        await shooter.screenshot(false, stream);
        stream.close(null);
    }

    TabList() {
        const ws = global.workspace_manager.get_active_workspace();
        const windows = global.get_window_actors().map(a => {
            const w = a.meta_window;
            const r = w.get_frame_rect();
            return {
                title: w.get_title(), type: w.get_window_type(), skip_taskbar: w.skip_taskbar,
                rect: [r.x, r.y, r.width, r.height], on_all_workspaces: w.is_on_all_workspaces(),
                monitor: w.get_monitor(), parent: a.get_parent()?.constructor?.name ?? null,
            };
        });
        return JSON.stringify({
            windows,
            tab_list: global.display.get_tab_list(Meta.TabList.NORMAL_ALL, ws)
                .filter(w => !w.skip_taskbar).map(w => w.get_title()),
            running_apps: Shell.AppSystem.get_default().get_running().length,
            monitors: Main.layoutManager.monitors.map(m => [m.x, m.y, m.width, m.height]),
        });
    }

    // Window actors bottom to top (paint order), with Mutter's own stacking order and layer.
    Stack() {
        // Desktop-icons extensions hide their windows from `get_window_actors()`, so the
        // actors are taken from the window group itself, and every window from the display.
        // Children of a group inside it (the background group, where the wallpaper is moved)
        // are painted at that group's place.
        const windowActors = a => a.meta_window ? [a] : a.get_children().flatMap(windowActors);
        const actors = windowActors(global.window_group);
        const all = global.display.list_all_windows();
        const sorted = global.display.sort_windows_by_stacking(all);
        const listed = global.get_window_actors();
        const windows = actors.map(a => {
            const w = a.meta_window;
            const r = w.get_frame_rect();
            return {
                title: w.get_title(), wm_class: w.get_wm_class(), type: w.get_window_type(),
                layer: w.get_layer(), stacking: sorted.indexOf(w), monitor: w.get_monitor(),
                rect: [r.x, r.y, r.width, r.height], skip_taskbar: w.skip_taskbar,
                minimized: w.minimized, visible: a.visible, focus: w.has_focus(),
                above: w.is_above(), sticky: w.is_on_all_workspaces(),
                parent: a.get_parent()?.constructor?.name ?? null,
                listed: listed.includes(a),
            };
        });
        // The background group, bottom to top: stock backgrounds and wallpaper actors.
        const flat = a => a.meta_window || !a.get_n_children() ? [a] : a.get_children().flatMap(flat);
        const background = flat(Main.layoutManager._backgroundGroup).map(a =>
            `${a.meta_window?.get_title() ?? a.constructor.name}@${a.x},${a.y} ${a.width}x${a.height}` +
            ` visible=${a.visible} opacity=${a.opacity}`);
        return JSON.stringify({
            windows, background, restacked: this._restacked,
            stacking: sorted.map(w => w.get_title()),
            extensions: Main.extensionManager.getUuids().filter(
                u => Main.extensionManager.lookup(u)?.state === 1),
        });
    }

    // spec: "all" | "only:<connector>" | "scale:<factor>"
    SetLayout(spec) {
        Gio.DBus.session.call('org.gnome.Mutter.DisplayConfig', '/org/gnome/Mutter/DisplayConfig',
            'org.gnome.Mutter.DisplayConfig', 'GetCurrentState', null, new GLib.VariantType(STATE_TYPE),
            Gio.DBusCallFlags.NONE, -1, null, (conn, res) => {
                try {
                    const [serial, monitors] = conn.call_finish(res).recursiveUnpack();
                    this._apply(serial, monitors, spec);
                } catch (e) {
                    console.error(`test helper: SetLayout failed: ${e.message}`);
                }
            });
    }

    _apply(serial, monitors, spec) {
        // monitor: [[connector, vendor, product, serial], [[modeId, w, h, refresh, ...]], props]
        const info = monitors.map(m => {
            const modes = m[1];
            const mode = modes.find(x => x[6]['is-current']) ?? modes.find(x => x[6]['is-preferred']) ?? modes[0];
            return {connector: m[0][0], mode: mode[0], width: mode[1]};
        });
        let scale = 1.0;
        let list = info;
        if (spec.startsWith('only:'))
            list = info.filter(i => i.connector === spec.slice(5));
        else if (spec.startsWith('scale:'))
            scale = parseFloat(spec.slice(6));
        let x = 0;
        const logical = list.map((i, n) => {
            const row = [x, 0, scale, 0, n === 0, [[i.connector, i.mode, {}]]];
            x += Math.round(i.width / scale);
            return row;
        });
        Gio.DBus.session.call('org.gnome.Mutter.DisplayConfig', '/org/gnome/Mutter/DisplayConfig',
            'org.gnome.Mutter.DisplayConfig', 'ApplyMonitorsConfig',
            new GLib.Variant('(uua(iiduba(ssa{sv}))a{sv})', [serial, 1, logical, {}]), null,
            Gio.DBusCallFlags.NONE, -1, null, (conn, res) => {
                try {
                    conn.call_finish(res);
                } catch (e) {
                    console.error(`test helper: ApplyMonitorsConfig failed: ${e.message}`);
                }
            });
    }

    SetExtensionEnabled(uuid, on) {
        if (on)
            Main.extensionManager.enableExtension(uuid);
        else
            Main.extensionManager.disableExtension(uuid);
    }

    PersistEnabled(uuids) {
        global.settings.set_strv('enabled-extensions', uuids);
    }

    _device() {
        const backend = global.stage.context?.get_backend() ?? Clutter.get_default_backend();
        this._pointer ??= backend.get_default_seat()
            .create_virtual_device(Clutter.InputDeviceType.POINTER_DEVICE);
        return this._pointer;
    }

    Move(x, y) {
        this._device().notify_absolute_motion(GLib.get_monotonic_time(), x, y);
    }

    Click(x, y) {
        const d = this._device();
        const t = GLib.get_monotonic_time();
        d.notify_absolute_motion(t, x, y);
        d.notify_button(t + 1000, Clutter.BUTTON_PRIMARY, Clutter.ButtonState.PRESSED);
        d.notify_button(t + 2000, Clutter.BUTTON_PRIMARY, Clutter.ButtonState.RELEASED);
    }

    // Left button down at the first point, moves in steps, up at the second.
    Drag(x1, y1, x2, y2) {
        const d = this._device();
        let step = 0;
        d.notify_absolute_motion(GLib.get_monotonic_time(), x1, y1);
        GLib.timeout_add(GLib.PRIORITY_DEFAULT, 50, () => {
            const t = GLib.get_monotonic_time();
            if (step === 0)
                d.notify_button(t, Clutter.BUTTON_PRIMARY, Clutter.ButtonState.PRESSED);
            else if (step <= 20)
                d.notify_absolute_motion(t, x1 + (x2 - x1) * step / 20, y1 + (y2 - y1) * step / 20);
            else
                d.notify_button(t, Clutter.BUTTON_PRIMARY, Clutter.ButtonState.RELEASED);
            return step++ > 20 ? GLib.SOURCE_REMOVE : GLib.SOURCE_CONTINUE;
        });
    }

    RightClick(x, y) {
        const d = this._device();
        const t = GLib.get_monotonic_time();
        d.notify_absolute_motion(t, x, y);
        d.notify_button(t + 1000, Clutter.BUTTON_SECONDARY, Clutter.ButtonState.PRESSED);
        d.notify_button(t + 2000, Clutter.BUTTON_SECONDARY, Clutter.ButtonState.RELEASED);
    }

    Workspace(index) {
        const manager = global.workspace_manager;
        while (manager.n_workspaces <= index)
            manager.append_new_workspace(false, global.get_current_time());
        manager.get_workspace_by_index(index).activate(global.get_current_time());
    }

    // action: maximize | unmaximize | fullscreen | unfullscreen | minimize | activate | move
    Window(title, action, monitor) {
        const w = global.get_window_actors().map(a => a.meta_window)
            .find(x => x.get_title() === title);
        if (!w)
            throw new Error(`no window titled ${title}`);
        if (action === 'move')
            w.move_to_monitor(monitor);
        else if (action === 'activate')
            w.activate(global.get_current_time());
        else if (action === 'fullscreen')
            w.make_fullscreen();
        else if (action === 'unfullscreen')
            w.unmake_fullscreen();
        else if (action === 'minimize')
            w.minimize();
        else if (action === 'maximize' || action === 'unmaximize')
            // Mutter 49 dropped the flags argument.
            w[action](...(w[action].length ? [Meta.MaximizeFlags.BOTH] : []));
    }

    // Presses Super+D, bound to "show desktop" as on Ubuntu (memory settings of this shell only).
    ShowDesktop() {
        new Gio.Settings({schema_id: 'org.gnome.desktop.wm.keybindings'})
            .set_strv('show-desktop', ['<Super>d']);
        const backend = global.stage.context?.get_backend() ?? Clutter.get_default_backend();
        this._keyboard ??= backend.get_default_seat()
            .create_virtual_device(Clutter.InputDeviceType.KEYBOARD_DEVICE);
        GLib.timeout_add(GLib.PRIORITY_DEFAULT, 200, () => {
            let time = GLib.get_monotonic_time();
            for (const [key, state] of [[Clutter.KEY_Super_L, Clutter.KeyState.PRESSED],
                [Clutter.KEY_d, Clutter.KeyState.PRESSED],
                [Clutter.KEY_d, Clutter.KeyState.RELEASED],
                [Clutter.KEY_Super_L, Clutter.KeyState.RELEASED]])
                this._keyboard.notify_keyval(time += 1000, key, state);
            return GLib.SOURCE_REMOVE;
        });
    }

    // Without a display manager (the private system bus of headless-gnome.sh) there is no
    // screen shield; pushing the session mode is what locking does to extensions.
    Lock() {
        if (Main.screenShield)
            Main.screenShield.lock(true);
        else
            Main.sessionMode.pushMode('unlock-dialog');
    }

    Unlock() {
        if (Main.screenShield)
            Main.screenShield.deactivate(true);
        else
            Main.sessionMode.popMode('unlock-dialog');
    }

    ShowOverview() {
        Main.overview.show();
    }

    HideOverview() {
        Main.overview.hide();
    }
}
