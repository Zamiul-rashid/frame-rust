# GNOME backend spike: findings (slice 2a)

Status: spike result, input to the slice 2b design. All spike code was throwaway and lives
outside the repo (`/tmp/frame-linux/spike/`). Screenshots are referenced by path only.

## Test setup

- **GNOME 50.1 (mutter 50.1)**, this machine (Ubuntu 26.04, Intel ADL GT2 + NVIDIA). Every test ran in an
  isolated headless shell on a private D-Bus (`dbus-run-session -- gnome-shell --headless
  --virtual-monitor 1920x1080 [--virtual-monitor 1280x720] --wayland-display=frame-spike-0 --mode=frame-spike`),
  with its own HOME/XDG dirs and `GSETTINGS_BACKEND=memory`. The live session was never touched.
- **GNOME 46.0**, `server0` (Ubuntu 24.04), same recipe, cleaned up afterwards.
- Session mode file: `{"parentMode":"user","enabledExtensions":["frame-rust@zamiul-rashid.github.io"]}`.
  Gotchas verified against `js/ui/sessionMode.js` / `extensionSystem.js` (GNOME 50):
  - Mode files are read only from `GLib.get_system_data_dirs()` (`$XDG_DATA_DIRS/gnome-shell/modes`), never from
    `XDG_DATA_HOME`. So `XDG_DATA_DIRS=$SPIKE/data:/usr/share`.
  - If the same extension directory is also reachable through `XDG_DATA_HOME`, the shell logs
    "already installed ... will not be loaded". Point `XDG_DATA_HOME` at an empty dir.
  - A stale `$XDG_RUNTIME_DIR/gnome-shell-disable-extensions` file (left by a killed shell) must be deleted before
    each start.
  - The headless shell starts in the overview; `Main.overview.hide()` first.
- Test-only: the spike extension set `global.context.unsafe_mode = true` so `org.gnome.Shell.Eval` works on the
  private bus, and exported `Screenshot`/`Click` helper methods (`Shell.Screenshot.screenshot`,
  `Clutter.VirtualInputDevice`). None of that belongs in the shipped extension.
- Client: `smithay-client-toolkit 0.20` + `wgpu 31.0.1` (Vulkan), app id `io.github.frame_rust.Wallpaper`, title
  `frame-rust-wallpaper@<connector>`, FIFO present, 30 FPS sleep pacing, FPS logged per second. GPU in all
  runs: Intel Mesa 26.2.4 (Vulkan). NVIDIA and real KMS outputs were **not** tested (virtual monitors only).
- GNOME 47/48/49 were **not** tested (no host available).

Screenshots: `/tmp/frame-linux/spike/shots/*.png` (50) and `/tmp/frame-linux/spike/shots/server0/*.png` (46).

## 1. Placement

**Answer: yes on GNOME 50, with a native Mutter mechanism; partly on GNOME 46.**

- Identification works with `window.get_wm_class() === 'io.github.frame_rust.Wallpaper'` (for Wayland toplevels
  `wm_class` is the xdg `app_id`) plus `window.get_title().startsWith('frame-rust-wallpaper@')`. The connector name
  after `@` maps to a monitor via `global.backend.get_monitor_manager().get_monitor_for_connector('Meta-1')`
  (returned the right index for two virtual monitors; falls back to the primary index).
- **`wm_class` and title are not reliable at `display::window-created`.** The first version of the spike adopted
  only at creation and silently missed the window. The extension must watch `notify::title`, `notify::wm-class` and
  `shown` on every new window and re-check (done in the final spike; the window was then adopted before its first
  configure, the client's very first `configure` was already 1920x1080, no visible flash).
- Recipe that worked on 50 (`/tmp/frame-linux/spike/extension/.../extension.js`, `_adopt`):

  ```js
  w.set_type(Meta.WindowType.DESKTOP);          // GNOME 50 only, see section 6
  w.stick();                                    // all workspaces
  w.move_resize_frame(true, m.x, m.y, m.width, m.height);   // m = Main.layoutManager.monitors[idx]
  w.lower();                                    // re-run on display 'restacked'
  ```

  Result in the dump: `type=1 (DESKTOP)`, `layer=0 (Meta.StackLayer.DESKTOP)`, `skip_taskbar=true`,
  `on_all_ws=true`, rect `[0,0,1920,1080]` (covers the top bar area; the panel is drawn above it).
  Two monitors: Meta-0 `[0,0,1920,1080]`, Meta-1 `[1920,0,1280,720]`, both clients 30 FPS
  (`shots/two-mon.png`, white area is outside the 1280x720 monitor).
- Below normal windows: yes (`shots/scene1.png`: two normal windows above the wallpaper; normal windows raise
  and focus normally, the DESKTOP-layer window never covers them).
- Monitor changes: `org.gnome.Mutter.DisplayConfig.ApplyMonitorsConfig` removing then re-adding Meta-1
  (`/tmp/frame-linux/spike/dispcfg.py`). On removal the window falls back to the primary monitor, on re-add the
  `monitors-changed` handler (`Main.layoutManager`) re-places it at `[1920,0,1280,720]`. Clients survived, FPS stayed
  30. A real `wl_output` hotplug (ScreenCast `RecordVirtual`) was not run.
- Scale: with `ApplyMonitorsConfig` scale 2.0 the client received `wp_fractional_scale_v1.preferred_scale=240`,
  integer `scale_factor_changed 2` and `configure 960x540` (logical size, extension placed it at the logical rect).
  Scale 1.5 (accepted by the isolated shell with default settings) gave `preferred_scale=180` and
  `configure 1280x720`. So the real client must size the swapchain as `logical x preferred_scale/120` and attach
  `wp_viewporter`, otherwise Mutter upscales a logical-size buffer (my spike client did not, it rendered 960x540 at
  scale 2).
- **Below Ubuntu's desktop icons (DING): partially verified.** DING (`ding@rastersoft.com`) would not start in the
  isolated shell here (`Gio.IOErrorEnum: Unable to find default local file monitor type`, caused by the host's
  `fs.inotify.max_user_instances=128` being exhausted by the live session; I cannot raise it without sudo). I did
  not read DING's source (clean-room). Substitute: a second window forced to `DESKTOP` type (`standin-icons`).
  Without `lower()`, the later-mapped wallpaper window was **above** the stand-in (`shots/standin-after-wallpaper.png`
  pixel at (200,150) = wallpaper colour). With `w.lower()` on `restacked` the wallpaper went below it
  (`shots/standin-lower.png`, pixel = stand-in green). Both windows share the DESKTOP stack layer, so ordering
  among them is by stack position and must be enforced. **Must be re-tested against real DING on the owner's
  session before shipping** (open question).

## 2. Mechanism

**Answer: frame callbacks keep flowing for every approach, so no heavy compositing trick is needed. Recommended:
`set_type(DESKTOP)` where it exists (GNOME 50 verified), actor reparent into the background group as the fallback.**

Client FPS, log lines from consecutive seconds (target 30). `cb` = `wl_surface.frame` callbacks completed per
second as counted by the client (an extra callback armed on every commit).

| Variant (GNOME 50) | Client FPS | Visible result |
|---|---|---|
| Baseline: untouched normal window | 27, 30, 30, 31, 30 (cb 51-60) | normal window |
| `set_type(DESKTOP)` (+stick, move_resize) | 30, 30, 31, 29, 30, 30 | full-screen wallpaper, panel above (`shots/type.png`) |
| (a) reparent actor into `Main.layoutManager._backgroundGroup` | 30, 30, 31, 30, 30, 30 | visible (measured with no other windows open on 50; below normal windows was verified on 46 only, see section 3) |
| reparent + `set_type(DESKTOP)` | 30, 31, 30, 30, 31, 30 | visible (`shots/reparent+type.png`) |
| (b) `Clutter.Clone` in bg group + `actor.hide()` | 30, 31, 30, 30, 30, 31 | clone shows live frames |
| (b) `Clutter.Clone` + `actor.opacity = 0` | 30, 31, 30, 30, 31, 30 | clone shows live frames |
| (b) `Clutter.Clone` + window moved offscreen (`-20000`, clamped to `-1845,-973`) | 30, 30, 31, 30, 30, 31 | **clone is blank** (default shell blue), unusable |

GNOME 46 (GTK4 python client counting `Gtk.Widget.add_tick_callback` ticks, which are driven by the frame clock;
~100-120 ticks/s steady): reparent, clone+opacity0 and clone+hideactor all kept ticking and were visible
(`shots/server0/v46-clone+opacity0+fakeskip.png` etc.).

Notes:
- `shell log`: zero `CRITICAL` from the reparent/clone/type paths. (Three `meta_window_is_focusable:
  assertion '!window->unmanaging'` criticals came from the spike's focus-restore idle callback firing for a window
  being closed; guard against unmanaging windows.)
- **Frame callbacks are not proof of "visible".** While a normal window was fullscreen on top of the wallpaper,
  `cb` dropped from 30/s to 0 although the client's FIFO presents kept running at 30 FPS (it does not block). Mutter
  stopped delivering callbacks to a fully occluded surface (I did not observe whether they resume when the
  window leaves fullscreen). A client that paces on callbacks stops by itself, one that
  sleeps keeps burning GPU. Pause hints from the extension are still wanted (section 5).
- **GNOME 46 only:** with a normal window above, `reparent+fakeskip+nofocus` kept the wallpaper visible below both
  normal windows (`shots/server0/v46-scene-nolower.png`), also on workspace 2 (sticky), 109 ticks/s, 0 shell
  CRITICAL, focus stayed on the normal window after two virtual-pointer clicks on the empty desktop. Adding
  `lower()` to the reparented actor made the wallpaper **disappear** (`shots/server0/v46-scene.png`, default blue):
  `lower()` is only for the DESKTOP-type path, never combine it with the reparent fallback. Whether those 46 clicks
  reached the wallpaper client was not observed (the GTK test client does not log pointer events).
- Reparent was chosen over clone as the fallback because it has no second copy of the texture and no
  clone-geometry sync, and it behaved equally in FPS. `hideactor` without a clone and `opacity0` without a clone were
  not measured.
- Overview/workspaces: the wallpaper window is **not** shown there. The overview backdrop is the shell's own
  `Meta.BackgroundActor` (default blue, `shots/type-overview.png`), so during the overview the wallpaper disappears.
  Frame callbacks still flowed (`cb` 57-60) with the window out of the overview. Re-parenting did not change this
  (`window_group` is hidden by the overview). Showing the wallpaper in the overview needs a Clone inside the
  overview's workspace backgrounds: out of scope, recorded as a known visual limit.

## 3. Hiding

**Answer: on GNOME 50 `set_type(DESKTOP)` hides it from everything with no extra patching.**

Evidence (`Dump()` after adoption, `/tmp/frame-linux/spike/logs/dump-scene1.json`, two normal windows open):
- `global.display.get_tab_list(Meta.TabList.NORMAL_ALL, ws)` = `[normal-B, normal-A]` (wallpaper absent);
  Alt-Tab (`altTab.js`) additionally filters `!w.skip_taskbar`, and `skip_taskbar` became `true`.
- `Shell.AppSystem.get_default().get_running()` = two entries (the two normal windows), the wallpaper has none.
  The overview showed two window previews and two dash icons, none for the wallpaper (`shots/scene-overview.png`).
  Overview's window picker uses `_isOverviewWindow(window) = !window.skip_taskbar`.
- Focus: Mutter focuses DESKTOP-type windows on map (`focused: true` in the first test), and a click on the empty
  desktop activates it. With a `window.connect('focus', ...)` handler that re-activates the previous window
  (`w.activate(global.get_current_time())`, else `global.display.unset_input_focus(time)`) it stays unfocused.
  Caveat: the handler I wrote picked `get_tab_list(NORMAL, ws)[0]`, which reordered the MRU list after a desktop
  click (B,A became A,B). Slice 2b should remember `global.display.focus_window` while it is not ours and restore
  exactly that one.
- Not covered: Ubuntu Dock behaviour was not tested (not enabled in the isolated mode); GNOME's stock dash was.

**GNOME 46 differs** (no `set_type`, see section 6). With reparent only, the window stayed in the tab list, in
`get_running()` and in the overview picker. What worked in the 46 shell:
- Alt-Tab and overview picker: define an own `skip_taskbar` getter on the window object,
  `Object.defineProperty(w, 'skip_taskbar', {get: () => true, configurable: true})` (the JS consumers read the
  property). Verified: `tab_list_filtered_like_altTab` empty.
- Dash: the C side still created a `window:N` app, so the dash showed a gear icon with a running dot. Patching
  `Shell.AppSystem.prototype.get_running` to drop apps whose windows are all wallpaper windows made the icon
  disappear (`shots/server0/v46-dashpatch-crop.png`). Ubuntu 24.04's `ubuntu-dock` was not tested and may need its own
  workaround.
- Height: the window is `NORMAL`, so Mutter constrains it to the work area: `1920x1048` (top bar 32 px) and a
  32 px default-blue strip stays at the bottom (`shots/server0/v46-reparent.png`). A fullscreen client (xdg
  fullscreen) gets the full 1080 but `global.display.get_monitor_in_fullscreen(0)` becomes true and the **panel
  hides** (verified), so that is not acceptable. `Meta.Window.override_constraints` (4 args) exists on 46, not tried.
  Unsolved on 46.

## 4. Input

**Answer: clicks on the empty desktop reach the client; the cursor can be forwarded by the extension.**

- Virtual pointer (`seat.create_virtual_device(Clutter.InputDeviceType.POINTER_DEVICE)`, `notify_absolute_motion`,
  `notify_button`) clicks at (200,800) and (1700,300), with two normal windows elsewhere. Client log:
  `POINTER enter (200.0, 800.0)`, `POINTER press button=272 at (200.0, 800.0)`, `POINTER release button=272`
  (second click: `(1700.0, 300.0)`). Surface-local coordinates equal global ones because the surface sits at the
  monitor origin. Clicks on normal windows were not tested against the wallpaper client (expected to go to the normal window, untested).
- Consequence: GNOME's own desktop right-click menu (`BackgroundMenu`, attached to the shell's background actor) no
  longer fires, because the wallpaper window now owns the click. Document this. The client must decide what to do
  with clicks (the Windows build ignores them).
- Wayland clients cannot read the global cursor. The extension polls `global.get_pointer()` (33 ms `GLib.timeout_add`
  in the spike; a `Clutter` motion signal on `global.stage` would be better) and emitted the D-Bus signal
  `io.github.frame_rust.Wallpaper1.CursorMoved(x, y, monitor)`, observed with `gdbus monitor`: `(400, 500, 0)`,
  `(1000, 200, 0)`. Works on 50 and 46 (46 needs `Clutter.get_default_backend()`, see section 6).

## 5. Channel

**Answer: use both. Title/app-id convention for placement (proven reliable once all of `notify::title`,
`notify::wm-class` and `shown` are watched); a small D-Bus interface for everything that flows at runtime.**

Why not title only: pause signals (fullscreen on a monitor, screen lock, overview), the cursor, primary monitor and
extension version cannot be expressed in a title, and the client cannot see them (the fullscreen test above shows
callbacks stopping but the client still rendering). Facts verified on GNOME 50:
`global.display.get_monitor_in_fullscreen(idx)` goes `false` to `true` when another window is made fullscreen;
`Main.screenShield.locked`/`.active` flip on `lock(true)`; `Main.overview.visible`.

Sketch (bus name owned by the extension on the session bus; client subscribes after startup; a client that
finds no owner falls back to "no extension: show a hint and exit"):

```
interface io.github.frame_rust.Wallpaper1
  property u Version                      // protocol version, client checks
  method  GetMonitors() -> a(sssiiiid)    // connector, ... x, y, w, h, scale, primary flag
  signal  CursorMoved(i x, i y, i monitor)
  signal  PauseHint(s connector, b paused, s reason)   // reason: fullscreen | locked | overview | idle
  signal  MonitorsChanged()
```

Rules: the extension never trusts the client for geometry (it always forces the monitor rect), the client
identifies itself only by `app_id` + title; the D-Bus object is read-only for clients in v1.
The spike implemented `Version`, `CursorMoved` and test helpers only. `PauseHint` was not implemented, only the
underlying queries were verified.

Lock screen: with default metadata the extension is **disabled** while the screen is locked (session mode
`unlock-dialog`), which releases the window (it reverted to NORMAL, 1048 px high) and re-adopts after unlock only if
the enable path rescans existing windows (a spike bug had it not rescan; fixed). With
`"session-modes": ["user", "unlock-dialog"]` in `metadata.json` and the extension enabled via the user's
`enabled-extensions` key, the state stayed ENABLED (1) while locked and the window stayed adopted. (When the
extension is only in the session mode's `enabledExtensions`, as in my test mode, it stays disabled in
`unlock-dialog`: a test-setup artefact.) EGO reviewers ask for a justification for `unlock-dialog`.

## 6. Versions

**Answer: one source loads and runs on 46 and 50; one needed API (`Meta.Window.set_type`) is 50-only, so the
extension needs a feature-detected fallback.**

Verified on both: ESM extension (`import {Extension} from 'resource:///org/gnome/shell/extensions/extension.js'`,
named export, `export default class`), `Gio.DBusExportedObject.wrapJSObject`, `global.get_window_actors()`,
`display::window-created`, `Meta.Window` `notify::title`/`notify::wm-class`/`shown`/`unmanaged`/`focus`,
`move_resize_frame`, `stick`, `lower`, `get_monitor_for_connector`, `Main.layoutManager.monitors`/`_backgroundGroup`
(private, but stable name in the versions seen), `Shell.Screenshot.screenshot`, `get_tab_list`,
`get_monitor_in_fullscreen`.

Differences hit:
| API | 46 | 50 |
|---|---|---|
| `Meta.Window.set_type()` | absent (`typeof` undefined) | present, works for Wayland toplevels |
| Pointer backend for a virtual device | `Clutter.get_default_backend()`; `global.stage.context` is undefined | `global.stage.context.get_backend()` |
| Rect type for `get_monitor_index_for_rect` | `Mtk.Rectangle` (`gi://Mtk`) works | `Mtk.Rectangle` (`new Meta.Rectangle()` is "not a constructor") |
| Window `NORMAL` height constraint | work area applies (1048) | n/a with DESKTOP type |
| Typelib namespaces | `Meta-14` | `Meta-18` (needs `GI_TYPELIB_PATH` for standalone gjs) |

47, 48 and 49 untested: `set_type` availability there is unknown, so detect it with
`typeof w.set_type === 'function'` rather than by version. Metadata used: `"shell-version": ["46","47","48","49","50"]`.

Fallback for 46 (and any version without `set_type`): reparent into `_backgroundGroup` + own `skip_taskbar` getter +
`Shell.AppSystem.get_running` patch (the first two are in the spike's `extension.js`, the patch was applied via Eval; verified on 46 except Ubuntu dock) with
the 32 px height gap as the open defect.
Use `InjectionManager` (exported from `resource:///org/gnome/shell/extensions/extension.js`) for the patches so
`disable()` undoes them (the spike patched via Eval, only for measurement).

## 7. Install path

- Repo location: `linux/gnome-shell-extension/frame-rust@zamiul-rashid.github.io/` (`metadata.json`, `extension.js`).
- Build a zip with `gnome-extensions pack linux/gnome-shell-extension/frame-rust@zamiul-rashid.github.io --out-dir
  <dir>` (ran in the spike; produces `...shell-extension.zip` with `metadata.json` + `extension.js`).
- User install: `gnome-extensions install --force <zip>`, then log out and back in on Wayland (the shell cannot be
  restarted in place), then `gnome-extensions enable frame-rust@zamiul-rashid.github.io`. Do not run these in the
  developer's live session during development; use the isolated recipe above.
- The wallpaper client should also ship a desktop file `io.github.frame_rust.Wallpaper.desktop` (`NoDisplay=true`)
  matching the app id, otherwise Shell creates the anonymous `window:N` app seen in these tests.
- extensions.gnome.org: looks feasible. The repo licence is `MIT OR Apache-2.0`; EGO requires a GPL-2.0-or-later
  compatible licence for submitted code. MIT is compatible, Apache-2.0 is compatible with GPL-3 but not GPL-2, so
  the extension directory should be licensed MIT (owner decision, see below). Review points that will come up:
  `unlock-dialog` session mode, DBus name ownership, monkey-patching (`InjectionManager`, must be undone in
  `disable()`), no `unsafe_mode`, no synchronous subprocess spawning, no private-API excuses for the
  `_backgroundGroup` fallback.
- Version note from this run: the extension must also work when it is enabled after the client is already running
  (rescan existing windows in `enable()`), and `disable()` must disconnect every per-window handler (a leftover
  `_pending` map in the spike prevented re-adoption after the lock-screen disable/enable cycle).

## wgpu surface from `wl_surface`

- Crates: `wayland-backend` with feature **`client_system`** (needed for `Connection::backend().display_ptr()` and
  `ObjectId::as_ptr()`), `raw-window-handle 0.6`, `wgpu 31.0.1` with `std`, `vulkan`, `wgsl` (no Wayland feature
  needed; `wgpu-hal` always compiles `VK_KHR_wayland_surface` on Linux).
- Handles: `RawDisplayHandle::Wayland(WaylandDisplayHandle::new(NonNull(display_ptr)))`,
  `RawWindowHandle::Wayland(WaylandWindowHandle::new(NonNull(surface_ptr)))`, passed to
  `Instance::create_surface_unsafe(SurfaceTargetUnsafe::RawHandle { raw_display_handle: Some(..), raw_window_handle })`
  exactly as `frame-render`'s `create_surface_for_window` does, so no renderer change is needed.
- `smithay-client-toolkit 0.20` default features pull in `xkbcommon`, whose `pkg-config` file is **not installed**
  here (`libxkbcommon-dev` missing, and I cannot apt). Use `default-features = false` (wallpaper needs no keyboard),
  or add the package to the Linux build deps in the docs/CI.
- Do not make your own `wl_surface.commit()` on the surface that Vulkan owns: Mesa uses explicit sync and the first
  version of the spike crashed with `wp_linux_drm_syncobj_surface_v1#40: error 3: Release or Acquire point set but no
  buffer attached`. Arm frame callbacks with `wl_surface.frame()` only; the next WSI commit picks them up.
- Mutter warned `Buggy client ... committed initial non-empty content without acknowledging configuration` in
  the runs that still had the stray `commit()` (4 of 6 early shell logs); it did not appear in the last two runs after
  that commit was removed (0 occurrences), so it was most likely caused by the extra commit, not proven.
- Present modes offered: `Mailbox, Fifo`; formats `Bgra8UnormSrgb, ...`; alpha `Opaque, PreMultiplied`.

## Recommended mechanism

Client creates an ordinary xdg toplevel (`app_id io.github.frame_rust.Wallpaper`, title
`frame-rust-wallpaper@<connector>`, no fullscreen request). The extension adopts matching windows (watching
`notify::title`/`notify::wm-class`/`shown`), and per window: `set_type(DESKTOP)` where available, `stick()`,
`move_resize_frame()` to the monitor rect, `lower()` on `restacked`, drop focus. On shells without `set_type` use
actor reparent into `Main.layoutManager._backgroundGroup` plus the `skip_taskbar` getter and `get_running`
patches. A D-Bus interface `io.github.frame_rust.Wallpaper1` carries cursor, pause hints and monitor data.

## Risks

1. `set_type()` on a live Wayland window is mutter behaviour I only verified on 50.1; 47-49 unknown, and the GNOME
   46 floor needs the weaker fallback (32 px strip, dash/dock patching). The floor may need relaxing or the
   defect accepting.
2. Mutter can change window-type, focus and stacking semantics between releases (`_backgroundGroup` is private API).
3. Real DING / Ubuntu Dock interaction (ordering, dock icon) is unverified here.
4. Everything was measured on virtual monitors and Intel graphics; NVIDIA-primary or multi-GPU setups, real
   KMS frame clocks, hotplug of real connectors were not tested.
5. The wallpaper vanishes in the overview, a user-visible quirk.
6. Frame callbacks stop when the wallpaper is occluded, but the renderer must not rely on that for power saving.
7. The extension steals desktop clicks from GNOME's desktop menu.
8. `lower()` on every `restacked` could ping-pong with a desktop-icons extension that also pins its own window to the
   bottom of the DESKTOP layer. The real DING test is therefore a precondition for this recipe, not a nice-to-have.

## Open questions for the owner

1. Licence for the extension directory (MIT suggested) and willingness to submit to extensions.gnome.org
   (needs justification for `unlock-dialog`, review latency).
2. Is GNOME 46 truly required, given its fallback has the 32 px strip and dock patching? Alternatively raise the
   floor to the first version that has `Meta.Window.set_type` (to be found by testing 47-49).
3. Should clicks on the wallpaper be forwarded to the scene (interaction), or must the desktop menu keep working?
4. Is a missing wallpaper during the overview acceptable?
5. May a desktop file `io.github.frame_rust.Wallpaper.desktop` (NoDisplay) be shipped with the worker?
6. Can someone run the final extension against real DING and Ubuntu Dock on a live session (the isolated shell
   cannot start DING here)?
