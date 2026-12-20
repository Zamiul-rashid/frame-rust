# Slice 2b — Wayland Desktop Host + GNOME Backend Implementation Plan

> **For agentic workers:** execute task-by-task with review after each. Steps use checkbox (`- [ ]`) syntax.

**Goal:** Real Linux `DesktopHost` / `WallpaperWindow` on Wayland plus a GNOME Shell extension that pins those windows behind everything, so `frame-tools run-*` shows a live wallpaper on GNOME 50 (46 with limits).

**Architecture:** One xdg toplevel per monitor (app id plus `@connector` title). The extension adopts them (`set_type(DESKTOP)` or the reparent fallback). D-Bus is used only for the extension presence check and the cursor. A Linux-internal `ShellBackend` trait selects GNOME or (slot) layer-shell.

**Tech Stack:** smithay-client-toolkit (no default features), wayland-client/wayland-backend (`client_system`), wayland-protocols (fractional scale, viewporter), zbus (blocking), GJS ESM extension, wgpu via the existing `frame-render`.

**Spec:** `docs/superpowers/specs/2026-12-21-slice2b-gnome-host-design.md` (binding), facts from `docs/superpowers/specs/2026-12-21-gnome-backend-findings.md`.

## Global Constraints

- Everything in the run's `global-constraints.md` (owner style, zones, no AI attribution, live session never touched).
- `frame-tools` zero-line diff vs `upstream/main`; Windows files unchanged except amber `desktop-host/src/error.rs` (new variants) and Cargo.toml target tables.
- Shared names/values (exact): app id `io.github.frame_rust.Wallpaper`; title `frame-rust-wallpaper@<connector>`; D-Bus well-known name `io.github.frame_rust.Wallpaper`, object path `/io/github/frame_rust/Wallpaper`, interface `io.github.frame_rust.Wallpaper1`, `Version` = 1; extension uuid `frame-rust@zamiul-rashid.github.io`; `shell-version` `["46","47","48","49","50"]`; `session-modes` `["user","unlock-dialog"]`.
- Never `wl_surface.commit()` the Vulkan-owned surface (spec D8). sctk `default-features = false`.

## Review Focus

1. **Extension missing or disabled.** The worker must exit 1 with `GnomeExtensionMissing` before mapping any window. Pinned in Task 18 (unit test via an injectable presence check) and Task 20 (harness run without the extension).
2. **Monitor unplugged mid-run.** The host re-creates or drops windows and the renderer keeps going, with no panic. Pinned in Task 18 (topology diff unit test) and Task 20 (two-monitor run, remove one via `ApplyMonitorsConfig`).
3. **Fractional scale 1.5.** The swapchain is physical-size, not blurry upscaled. Pinned in Task 16 (`buffer_size` tests) and Task 20 (scale 1.5 run, screenshot crisp at 1920×1080).
4. **Extension enabled after the worker started, or disable/enable cycle (lock screen).** The window gets re-adopted. Pinned in Task 19 (enable rescan) and Task 20 (harness disable/enable via the helper).
5. **Compositor closes the window.** `poll_events` reports `quit_requested`, the worker exits cleanly. Pinned in Task 18 (unit test on the close → quit flag path).

---

### Task 15: Wayland connection and real monitor enumeration

**Files:** Create `crates/desktop-host/src/linux/wayland.rs`, `crates/desktop-host/src/linux/monitor.rs`. Modify `crates/desktop-host/Cargo.toml` (Linux target table: `smithay-client-toolkit` `default-features=false`, `wayland-client`, `wayland-backend` with `client_system`, `wayland-protocols` with `client,staging` as needed for fractional-scale/viewporter). Modify `linux/mod.rs` (wire real `enumerate_monitors`).

**Interfaces (produces):**
- `pub(crate) fn monitor_info_from_output(connector: &str, global_id: u32, logical_x: i32, logical_y: i32, logical_w: i32, logical_h: i32, scale_120: u32, is_primary: bool) -> MonitorInfo`: `device_name = connector`, `handle = global_id as isize`, `bounds` = logical rect × scale/120 (rounded), `work_area = bounds`, `dpi_x = dpi_y = 96 × scale_120 / 120`.
- `pub(crate) fn buffer_size(logical_w: u32, logical_h: u32, scale_120: u32) -> (u32, u32)`: `round(v × scale_120 / 120)`, minimum 1.
- `pub(crate) struct WaylandState` (sctk state holder) + `pub(crate) fn connect() -> Result<(Connection, EventQueue<WaylandState>, WaylandState)>` performing the initial roundtrips.
- `enumerate_monitors() -> Result<Vec<MonitorInfo>>` real on Linux (connect, roundtrip, map outputs; primary = first output until the extension says otherwise). Error when there's no Wayland display: `DesktopHostError::Wayland("<reason>")`.

- [ ] Step 1: tests in `monitor.rs`: `buffer_size(1920,1080,120)==(1920,1080)`, `(1280,720,180)==(1920,1080)`, `(960,540,240)==(1920,1080)`, `(1366,768,180)==(2049,1152)`; `monitor_info_from_output("DP-1", 7, 1280, 0, 1280, 720, 180, false)` gives bounds `(1920,0,1920,1080)`, `dpi_x == 144`, `device_name == "DP-1"`.
- [ ] Step 2: run, see FAIL. Step 3: implement (amber: add `Wayland(String)` and `GnomeExtensionMissing` variants to `error.rs` with Display texts from spec §2, plus tests for both texts). Step 4: `cargo test -p frame-desktop-host`, clippy Linux plus Windows-target, fmt.
- [ ] Step 5: manual: a tiny `#[ignore]`d test or doc command that runs `enumerate_monitors()` against `WAYLAND_DISPLAY` of the isolated headless shell (1920×1080 virtual monitor → one entry). Record the output in the report.
- [ ] Step 6: commit `feat: enumerate Wayland outputs as desktop-host monitors on Linux`.

### Task 16: `WallpaperWindow` as an xdg toplevel

**Files:** Create `crates/desktop-host/src/linux/window.rs`; modify `linux/mod.rs`.

**Interfaces (produces):**
- `pub(crate) const WALLPAPER_APP_ID: &str = "io.github.frame_rust.Wallpaper";`
- `pub(crate) fn wallpaper_title(connector: &str) -> String` → `"frame-rust-wallpaper@" + connector`; `pub(crate) fn connector_from_title(title: &str) -> Option<&str>`.
- `WallpaperWindow` (inhabited now): constructed by the host (`pub(crate) fn create(state: &mut WaylandState, qh: &QueueHandle<WaylandState>, monitor: MonitorInfo) -> Result<Self>`), with the same public methods as the Windows type that frame-tools uses (`monitor`, `local_rect`, `hwnd_isize` → 0, `fill_solid_gdi` → `Err(Unsupported("GDI fill"))`, `inspect_live_state`, `create_embedded*` → still `Unsupported` because Linux windows are created by `DesktopHost`). `HasWindowHandle`/`HasDisplayHandle` return `WaylandWindowHandle`/`WaylandDisplayHandle` from the live `wl_surface`/`wl_display` pointers (each `unsafe` gets `// SAFETY:`).
- Tracks the last acked configure (logical size) and the preferred fractional scale; sets the viewport destination to the logical size (spec D7); exposes `pub(crate) fn physical_size(&self) -> (u32, u32)` via `buffer_size`. `monitor()` returns `MonitorInfo` with bounds of the physical size.
- Never commits the surface after creation except the single initial empty commit required by xdg-shell before the first configure (spec D8).

- [ ] Step 1: tests: `wallpaper_title("DP-1") == "frame-rust-wallpaper@DP-1"`, `connector_from_title("frame-rust-wallpaper@HDMI-A-1") == Some("HDMI-A-1")`, `connector_from_title("other") == None`, `connector_from_title("frame-rust-wallpaper@") == None`.
- [ ] Steps 2–4: RED, implement, GREEN plus clippy/fmt/Windows-target.
- [ ] Step 5: commit `feat: create Linux wallpaper windows as Wayland xdg toplevels with fractional scaling`.

### Task 17: `ShellBackend` trait, selection, GNOME backend

**Files:** Create `crates/desktop-host/src/linux/backend.rs`, `crates/desktop-host/src/linux/gnome.rs`; Cargo.toml Linux table adds `zbus` (blocking API only, check the current feature names).

**Interfaces (produces):**
- `pub(crate) enum BackendKind { GnomeShell, WlrLayerShell }` (Debug, Clone, Copy, PartialEq, Eq).
- `pub(crate) fn select_backend(has_layer_shell: bool, xdg_current_desktop: Option<&str>) -> Result<BackendKind>`: truth table in Step 1. GNOME matches a `:`-separated token equal to `GNOME` (case-insensitive).
- `pub(crate) trait ShellBackend: Send { fn kind(&self) -> BackendKind; fn latest_cursor(&self) -> Option<(i32, i32, i32)>; }`
- `pub(crate) struct GnomeShellBackend`; `pub(crate) fn connect_gnome_backend() -> Result<GnomeShellBackend>`: name-owner check plus `Version == 1` (else `GnomeExtensionMissing`), then a background thread subscribing to `CursorMoved` that stores the latest value. The thread ends when the backend drops (no leak).
- `pub(crate) fn cursor_snapshot_from_signal(x: i32, y: i32, monitor_index: i32, monitors: &[MonitorInfo]) -> Option<CursorSnapshot>`: logical stage coords × that monitor's scale → physical, then the shared `project_cursor_to_monitors` (read its signature in `input.rs`).
- `WlrLayerShell` → `Err(Unsupported("wlr-layer-shell backend"))` when constructed (slot).

- [ ] Step 1: tests: `select_backend(true, None) == Ok(WlrLayerShell)`; `select_backend(false, Some("ubuntu:GNOME")) == Ok(GnomeShell)`; `(false, Some("GNOME-Flashback:GNOME"))` → GnomeShell; `(false, Some("KDE"))` → `Err(Unsupported("this Wayland compositor"))`; `(false, None)` → same Err; `cursor_snapshot_from_signal(960, 540, 0, &[one 1920×1080 scale-1 monitor])` → `normalized_xy == (0.5, 0.5)`.
- [ ] Steps 2–4: RED, implement, GREEN plus clippy/fmt/Windows-target.
- [ ] Step 5: commit `feat: add Linux shell-backend selection and GNOME extension D-Bus client`.

### Task 18: Real Linux `DesktopHost`

**Files:** Create `crates/desktop-host/src/linux/host.rs`; modify `linux/mod.rs` (remove the placeholder `DesktopHost`; inhabited `DesktopEmbedTarget` + `DesktopHierarchySnapshot` per spec §2), `linux/unsupported.rs` (drop items that became real).

**Interfaces (produces):** every public method of the Windows `DesktopHost` that frame-tools calls, with identical signatures:
- `new(config)`: connect → `select_backend` → backend connect (presence check **before** creating windows) → one window per monitor, or only `config.target_monitor` (match on connector name) → dispatch until every window has its first configure. `span_all_monitors` → `Err(Unsupported("span mode"))`. `start_hidden` is accepted; `reveal_windows` is a no-op on Linux (windows don't present until the renderer draws).
- `poll_events(check_pause_now)`: dispatch pending → `HostFrameEvents` with `topology_diff` (via the shared `MonitorTopologyDiff::compute`; added outputs get windows, removed outputs drop theirs), `cursor` from the backend, `pause_states` all `Active`, `app_rule_mute: false`, `quit_requested` when any toplevel got xdg `close` or the connection died.
- `wait_for_events(timeout_ms)`: block on the Wayland fd up to the timeout.
- `windows()`, `pause_states()`, `sample_cursor_now()`, `last_cursor()`, `embed_target()` (`mode: GnomeShellExtension`), `enable_raw_mouse_input_now()` → `Ok(())`, `take_raw_left_button_events()` → `(0, 0)` (clicks ignored, spec D10).
- Make the presence check injectable for tests: `pub(crate) fn new_with(config, presence: impl FnOnce() -> Result<Box<dyn ShellBackend>>)`.

- [ ] Step 1: tests (no compositor needed): `new_with` with a presence fn returning `GnomeExtensionMissing` → that error, and the connect step for windows never runs (assert via a flag); the close-flag → `quit_requested` mapping fn; a topology-diff helper returns the right added/removed connectors.
- [ ] Steps 2–4: RED, implement, GREEN. `cargo check -p frame-tools --all-targets` passes with ZERO frame-tools edits. Clippy Linux plus Windows-target, fmt.
- [ ] Step 5: commit `feat: implement the Linux Wayland desktop host`.

### Task 19: GNOME Shell extension

**Files:** Create `linux/gnome-shell-extension/frame-rust@zamiul-rashid.github.io/{metadata.json, extension.js, LICENSE}` (MIT text, copyright "frame-rust contributors"), `linux/io.github.frame_rust.Wallpaper.desktop` (`Type=Application`, `Name=frame-rust wallpaper`, `NoDisplay=true`, `Exec=frame-tools`).

**Interfaces (produces):** the D-Bus interface exactly as the Global Constraints say: `Version` u=1; `GetMonitors() -> a(siiiidb)` (connector, x, y, w, h, scale, primary); signals `CursorMoved(iii)` from a `global.stage` motion handler throttled to ≤30 Hz, and `MonitorsChanged()`. Adoption behaviour per spec D2/D3. All patches via `InjectionManager`, undone in `disable()`. No `unsafe_mode`, no Eval, no subprocesses. Clean-room.

- [ ] Step 1: write the extension. Step 2: `gjs` syntax check if available, plus `gnome-extensions pack` succeeds (output under /tmp/frame-linux).
- [ ] Step 3: smoke test in the isolated headless GNOME 50 shell with the spike client or `frame-tools run-color` (Task 20's harness may be written first if that's easier). Adoption happens, the tab list doesn't include it, `gdbus introspect` shows the interface on the private bus.
- [ ] Step 4: commit `feat: add GNOME Shell extension that pins frame-rust wallpaper windows behind the desktop`.

### Task 20: Headless GNOME harness and end-to-end verification

**Files:** Create `linux/scripts/headless-gnome.sh` (isolated recipe from the findings: `env -i`, temp HOME/XDG dirs, `XDG_DATA_DIRS=$ENV/data:/usr/share`, empty `XDG_DATA_HOME`, `GSETTINGS_BACKEND=memory`, remove the stale `gnome-shell-disable-extensions` file, custom mode file, `--virtual-monitor` repeatable, prints the WAYLAND_DISPLAY/XDG_RUNTIME_DIR to use, records the PID, `stop` subcommand kills only that PID), `linux/scripts/test-helper-extension/` (test-only: Screenshot, TabList, ApplyMonitorsConfig and Disable/Enable helpers, unsafe mode allowed here only; the README states it's never shipped). Modify `docs/linux/MANUAL_TESTS.md` (slice 2b section with results).

- [ ] Run and record (screenshots viewed with the Read tool, paths in the doc):
  1. `run-color --seconds 8`, 1 monitor, two normal test windows open → wallpaper behind them; tab list excludes it.
  2. `run-scene tests/fixtures/linux/scene-nowe --seconds 8` → the scene full-screen behind windows.
  3. 2 monitors (1920×1080 + 1280×720) → both covered; then remove monitor 2 via the helper → the worker survives, the window drops, no panic.
  4. Scale 1.5 → the worker log shows a 1920×1080 swapchain for a 1280×720 logical monitor.
  5. Extension not in the mode → the worker exits 1 with the `GnomeExtensionMissing` text and no window ever mapped (helper window list).
  6. Disable/enable the extension while the worker runs → re-adopted.
  7. GNOME 46 on server0: copy the extension only, isolated headless shell, python GTK client with the app id/title → adopted via the fallback; record the 32 px strip. Clean up server0.
- [ ] Commit `test: add isolated headless GNOME harness and record slice 2b results` (script, helper, doc).

### Task 21: Docs, CI and rules

**Files:** Create `docs/linux/GNOME.md` (install: `gnome-extensions pack` + `install --force` + log out/in + `enable`; run; uninstall; known limits from spec §5; owner questions). Modify `.github/workflows/ci.yml` (Linux job apt line adds `libwayland-dev`), `AGENTS.md` (§3 green: `linux/**`; §8 deps add `libwayland-dev` to the slice list), `docs/linux/MANUAL_TESTS.md` build prerequisites.

- [ ] `cargo xtask ci` green; YAML loads; commit `docs: add GNOME install guide and Wayland build dependency`.
