# Slice 2b — Wayland desktop host + GNOME backend — design

- **Date:** 2026-12-21 · **Branch:** `linux` · **Rules:** `AGENTS.md`
- **Inputs:** spec `2026-12-20-linux-support-design.md` §5; spike findings `2026-12-21-gnome-backend-findings.md` (binding facts).
- **Outcome:** `frame-tools run-color`, `run-scene` and `run-live2d` render behind all windows on every monitor on GNOME 50 Wayland. GNOME 46 works with documented limits. `frame-tools` still has a zero-line diff.

## 1. Decisions

| # | Decision | Why |
|---|---|---|
| D1 | The worker opens one ordinary **xdg toplevel per monitor**: app id `io.github.frame_rust.Wallpaper`, title `frame-rust-wallpaper@<connector>`, no fullscreen request. | Findings §1, §7. GNOME places it via the extension. |
| D2 | A **GNOME Shell extension** (`linux/gnome-shell-extension/frame-rust@zamiul-rashid.github.io/`) adopts matching windows. Where `typeof w.set_type === 'function'`: `set_type(DESKTOP)`, `stick()`, `move_resize_frame(monitor rect)`, `lower()` on `restacked`. Otherwise (GNOME 46 path): reparent the actor into `Main.layoutManager._backgroundGroup`, add an own `skip_taskbar` getter, and patch `Shell.AppSystem.get_running` via `InjectionManager`. **Never** combine `lower()` with the reparent path. | Findings §2, §3, §6. |
| D3 | Extension behaviour required by the findings: re-check on `notify::title`, `notify::wm-class` and `shown`; rescan existing windows in `enable()`; disconnect everything and undo injections in `disable()`; restore exactly the previously focused window when ours takes focus; guard against unmanaging windows; re-place on `monitors-changed`; `"session-modes": ["user", "unlock-dialog"]`. | Findings §1, §3, §5, §7. |
| D4 | **D-Bus** `io.github.frame_rust.Wallpaper1`, owned by the extension: property `Version` (u, =1), method `GetMonitors()`, signals `CursorMoved(i x, i y, i monitor)` and `MonitorsChanged()`. The cursor is driven by a stage motion signal (not polling) and rate-limited to ≤ 30 Hz. `PauseHint` is reserved for slice 6 and **not** implemented now. | Findings §4, §5. YAGNI. |
| D5 | The Rust D-Bus client is **`zbus`** (MIT), blocking API, used only on Linux. At `DesktopHost::new`, when the backend is GNOME, check that the name has an owner and `Version == 1`. If not, return `Err(DesktopHostError::GnomeExtensionMissing)` with install instructions, **before** any window is mapped (an unadopted window would show as a normal app window). | Findings §5 "no owner → hint and exit". |
| D6 | Backend selection is a pure fn: if `zwlr_layer_shell_v1` is advertised → `WlrLayerShell` (slot only, returns `Unsupported("wlr-layer-shell backend")` in this slice); else if `XDG_CURRENT_DESKTOP` contains `GNOME` → `GnomeShell`; else `Unsupported("this Wayland compositor")`. A `ShellBackend` trait in `linux/backend.rs` hides the choice from `host.rs`. | Spec §5.2. |
| D7 | **Fractional scale:** bind `wp_fractional_scale_v1` + `wp_viewporter`. Buffer size = `round(logical × preferred_scale / 120)`, viewport destination = logical size. `MonitorInfo.bounds` is in physical pixels and `dpi_x = 96 × scale`. Fallback without the protocol: integer `wl_output` scale. | Findings §1 (scale 1.5 → 180, 2.0 → 240). |
| D8 | **Never call `wl_surface.commit()` on the surface Vulkan owns**; only arm `wl_surface.frame()` when needed. The first frame comes from the renderer after the initial configure has been acked. | Findings "wgpu surface" (explicit-sync protocol error). |
| D9 | `smithay-client-toolkit` with `default-features = false` (no xkbcommon); `wayland-backend` with `client_system`; raw-window-handle Wayland handles, so `frame-render` is unchanged. CI and docs add `libwayland-dev`. | Findings "wgpu surface". |
| D10 | Pause states are `Active` for every monitor in this slice (slice 6 adds hints). Wallpaper clicks are received but ignored, as on Windows. Ship `linux/io.github.frame_rust.Wallpaper.desktop` (`NoDisplay=true`). Extension directory licence: MIT (pending owner sign-off). | Findings §4, §7; owner Qs. |
| D11 | All shell testing uses the **isolated headless recipe** (findings "Test setup") via a committed harness script `linux/scripts/headless-gnome.sh`. A separate test-only helper extension (screenshot method, unsafe mode) lives only in `linux/scripts/test-helper-extension/` and is never packaged. | Safety rule; findings test setup. |

## 2. Rust structure (`crates/desktop-host/src/linux/`)

| File | Responsibility | Replaces |
|---|---|---|
| `wayland.rs` | Connection, registry, sctk state (compositor, xdg shell, outputs, seat/pointer, fractional scale, viewporter), event-queue dispatch, fd wait with timeout | — |
| `monitor.rs` | Pure `monitor_info_from_output(..) -> MonitorInfo`, scale math, real `enumerate_monitors()` | placeholder `enumerate_monitors` |
| `window.rs` | `WallpaperWindow`: toplevel, title/app id, configure + scale tracking, Wayland raw handles, `monitor()`, `local_rect()` | uninhabited placeholder |
| `backend.rs` | `ShellBackend` trait, `BackendKind`, pure `select_backend(..)` | — |
| `gnome.rs` | `GnomeShellBackend`: zbus presence/version check, `CursorMoved` subscription on a background thread into an atomic/mutex slot | — |
| `host.rs` | Real `DesktopHost`: creates windows (all monitors or `target_monitor`; `span_all_monitors` → `Unsupported` for now), `poll_events`, `wait_for_events`, topology diff and window re-creation, cursor snapshot via shared `project_cursor_to_monitors`, quit on xdg `close` | uninhabited placeholder |
| `mod.rs` | Re-exports; inhabited `DesktopEmbedTarget { mode, parent_hwnd: null, insert_after_hwnd: None, snapshot }` with an inhabited Linux `DesktopHierarchySnapshot` (backend description + `Display`) | uninhabited snapshot |
| `unsupported.rs` | Unchanged except removing items that became real | — |

New error variants (all OSes, amber `error.rs`): `GnomeExtensionMissing` ("frame-rust GNOME Shell extension is not installed or not enabled: see docs/linux/GNOME.md") and `Wayland(String)`.

## 3. Testing

- **Unit (cargo test, no compositor):** output → `MonitorInfo` mapping; buffer-size math for scales 120/180/240; `select_backend` truth table; title encode/parse round-trip; `CursorMoved(x, y, idx)` → `CursorSnapshot` via the shared projection.
- **Headless e2e (harness, not in cargo test):** `linux/scripts/headless-gnome.sh` starts the isolated GNOME 50 shell (1 or 2 virtual monitors) with the real extension plus the test helper, runs a `frame-tools` command, and saves screenshots. Required runs: `run-color` 1 monitor; `run-scene tests/fixtures/linux/scene-nowe` 1 monitor; `run-color` 2 monitors; extension missing → worker exits with `GnomeExtensionMissing` and no window mapped; an Alt-Tab/tab-list check via the helper.
- **GNOME 46:** the extension loads and adopts a window (python GTK client) in an isolated headless shell on server0. Record the 32 px strip.
- **Live session:** not touched by agents. The user's own final check is documented in `docs/linux/GNOME.md`.

## 4. Acceptance

- [ ] `cargo xtask ci` green on Linux. Windows-target clippy green for desktop-host. `frame-tools` zero diff.
- [ ] Harness screenshots show the scene full-screen behind two normal test windows, on 1 and 2 monitors; the wallpaper is absent from the tab list.
- [ ] Extension missing → clean error, exit 1, no stray window.
- [ ] GNOME 46 adoption verified (limits documented).
- [ ] `docs/linux/GNOME.md`: install, enable (log out/in), uninstall, known limits (overview shows the default background, 46 strip, desktop right-click menu lost, DING/dock unverified).

## 5. Known limits carried forward (from findings)

Wallpaper hidden in the overview; GNOME desktop right-click menu lost; GNOME 46 strip and dock patching; real DING / Ubuntu Dock ordering unverified (owner/user live test); NVIDIA/real KMS untested; 47–49 untested.
