# Linux support for frame-rust — design

- **Date:** 2026-12-20
- **Branch:** `linux` (fork `Zamiul-rashid/frame-rust`)
- **Target:** Ubuntu 26.04 LTS (GNOME Shell 50) on Wayland; floor GNOME 46
- **Rules:** [`AGENTS.md`](../../../AGENTS.md) (zones, patterns, branch flow) apply throughout

## 0. Scope of this document

This spec covers three things at different depths:

1. **Roadmap** of all Linux slices. Brief; each later slice gets its own spec.
2. **Slice 1, "Linux core build"**. Full design, ready for an implementation plan.
3. **Slice 2, "Wayland desktop host + GNOME backend"**. The seam inside `frame-desktop-host` is
   designed here. The GNOME mechanism is **gated on a spike** (§5.3), because nothing about it
   has been verified on a live GNOME 50 session yet.

Assumption: we take the foundation plus GNOME. Before slice 1 starts, post in the upstream issue
proposing that split so nobody duplicates work (§7, Q1).

## 1. Goals and non-goals

**Goals**
- `cargo xtask ci` (unchanged) passes on Linux for the whole workspace.
- Windows behaviour, output, performance and defaults are unchanged.
- `frame-tools` builds on Linux **with no `cfg` added to it** (owner request).
- Scene and Live2D wallpapers render behind windows on GNOME 46–50 Wayland (slice 2).
- Platform code is structured so layer-shell (KDE/Sway/Hyprland) and later X11 slot in behind
  one Linux-internal trait.

**Non-goals (for now)**
- X11, GNOME on X11, a Plasma wallpaper plugin.
- Application wallpapers (`run-app`). Wayland forbids reparenting another client's window.
- Video, audio capture, media info, auto-pause, web wallpapers and the UI on Linux are later
  slices (§6). In slices 1–2 they return clean "unsupported" errors or neutral values.

## 2. Facts gathered (2026-12-20, on Ubuntu 26.04 / GNOME Shell 50.1 / Wayland)

| Crate | `cargo check` on Linux | Cause |
| --- | --- | --- |
| `frame-pkg`, `frame-scene` | ✅ builds | — |
| `frame-video` | ✅ builds | only loads a library by path; D3D11 is in config enums, not linked |
| `frame-audio` | ❌ | `rodio`→`cpal`→`alsa-sys` needs `libasound2-dev`; `wasapi.rs`, `media.rs` use Win32/WinRT |
| `frame-script`, `frame-render`, `frame-tools` | ❌ (blocked by `frame-audio`) | plus `render/src/video_tex.rs` (MF/D3D11) and desktop-host use in tools |
| `frame-desktop-host` | ❌ 82 errors | all Win32 (`windows::Win32`, `windows::core`) |
| `frame-web`, `frame-ui` | ❌ | `wry` on Linux needs GTK/WebKitGTK system libraries; `ui` also uses Win32 |

Once `libasound2-dev` is installed, re-run `cargo check --workspace --keep-going` and attach the
error list to the slice 1 plan.

## 3. Approaches considered

**A. Same public names on every OS, Linux modules behind `cfg` (recommended).**
Each platform crate exports, on Linux, the same names and signatures `frame-tools` already uses.
Where Linux has no implementation yet, the item returns a clean error or a neutral value.
`frame-tools` compiles untouched, and Windows files are only gated, not edited.
*Cost:* a contained stub file per crate that must track the Windows signatures.

**B. Trait-object abstraction used by `frame-tools`** (`Box<dyn DesktopBackend>`).
Rejected: it means rewriting `frame-tools` and wrapping the owner's Windows host in a new
trait, which is a rework of working code.

**C. `#[cfg]` in `frame-tools` around Windows-only subcommands.**
Rejected: the owner explicitly asked to avoid scattered `cfg`s in `frame-tools`.

A trait **does** exist, but only *inside* the Linux module, to choose between GNOME and
layer-shell at runtime (§5.2). Windows never sees it.

## 4. Slice 1 — Linux core build (full design)

**Outcome:** the whole workspace builds and passes fmt, clippy and tests on Linux. Headless
`frame-tools` commands (`pkg-extract`, `tex-to-png`, `scene-dump`, `shader-audit`,
`render-scene`, `compare`, `render-live2d`, `list-library`, `show-config`) work on Vulkan.
Desktop-facing commands fail with a clear "not supported on Linux yet" error.

### 4.1 Per-crate changes

| Crate | Zone | Change |
| --- | --- | --- |
| `frame-pkg`, `frame-scene`, `frame-script` | — | none |
| `frame-render` | amber | `lib.rs`: `#[cfg(windows)] pub mod video_tex;` plus `#[cfg(not(windows))] #[path = "linux/video_tex.rs"] pub mod video_tex;`. The stub `VideoTexturePlayer` has the same methods, and `from_mp4_bytes` returns `Err`. `scene_renderer.rs` already handles that `Err` (warns and skips the texture), so the red-zone file stays untouched. `Cargo.toml`: `windows` → `[target."cfg(windows)".dependencies]`. `context.rs`: `frame-tools` hardcodes `GraphicsBackendPreference::Dx12`, so the backend `match` in `GpuContext::create_instance` moves into `fn resolve_backends(GraphicsBackendPreference) -> wgpu::Backends`. A `#[cfg(not(windows))]` sibling returns `wgpu::Backends::VULKAN` for every preference. DX12 presentation fields are ignored off Windows. | `text.rs`: `load_font_bytes` splits its font directory and fallback list into `cfg(windows)` / `cfg(not(windows))` sibling functions; Linux tries DejaVu Sans, Liberation Sans and Noto Sans, and the Windows paths and order are unchanged.
| `frame-audio` | amber + green | `lib.rs`: gate `mod wasapi;`; for `media.rs`, gate only the Win32 items (`MediaPlaybackState` and `MediaMetadataSnapshot` are shared). New `src/linux.rs` exports `WasapiLoopbackCapture` (always a silent spectrum), `OtherAudioMonitor` (always `false`) and `SmtcMediaMonitor` (never changes), with identical method signatures. `rodio` stays, so scene sounds play via ALSA→PipeWire. `windows` → cfg(windows) table. Linux build dependency: `libasound2-dev`. |
| `frame-video` | amber | `mpv_ffi.rs`: add `libmpv.so.2` and `libmpv.so` to the candidate list under `#[cfg(target_os = "linux")]`. Nothing else in this slice. |
| `frame-web` | amber + green | `wry` → cfg(windows) table. `shim.rs` has no `wry` and stays shared. `host.rs`, `media_host.rs` and `protocol.rs` are mixed files: gate their `wry` imports and the `WebWallpaperView` / `MediaWallpaperView` types and impls, plus `serve_local_asset` / `serve_media_request`, item by item. The plain data types and pure helpers (`WebIpcMessage`, `WebWallpaperConfig`, `MediaWallpaperConfig`, `resolve_web_wallpaper_input`, `is_image_media_path`, `build_entry_url`) stay shared. New `src/linux.rs` provides uninhabited `WebWallpaperView` / `MediaWallpaperView` whose `build_for_window` returns `Err(WebError::Unsupported(..))`. |
| `frame-desktop-host` | amber + green | See §4.2. |
| `frame-tools` | — | **no changes.** Checked against the symbol tables below. |
| `frame-ui` | amber | `Cargo.toml`: `windows`, `wry` → cfg(windows) table. `lib.rs` gets an inner `#![cfg(windows)]`; `main.rs` gets a `#[cfg(not(windows))] fn main()` that prints "frame-ui is not supported on Linux yet" and exits 1. `build.rs` is already gated. |
| `.github/workflows/ci.yml` | green | New job `linux-check` on `ubuntu-latest`: install `libasound2-dev pkg-config`, then run the same three steps as the Windows job. The Windows job is not edited. |

Standalone fix commits that are not part of a feature and can go upstream on their own:
- Lint allows so `cargo xtask ci` passes on Rust 1.97 on every OS: `#[allow(clippy::needless_range_loop)]` on four index loops in `render/src/particles.rs` and `puppet.rs`, and `#[allow(clippy::useless_conversion)]` on the `c_ulong` call in `video/src/mpv_ffi.rs` (`c_ulong` is `u32` on Windows and `u64` on Linux).
- `fix: reject drive-letter .pkg entry paths on every OS`: `frame-pkg` `validate_safe_relative_path` relied on `Component::Prefix`, which only exists on Windows, so `C:/x` was accepted on Linux. This is a cross-platform archive-extraction safety gap with no behaviour change on Windows, approved as an exception to the red zone.

### 4.2 `frame-desktop-host` symbol table

Every name `frame-tools` imports or calls, and what Linux provides in slice 1.

| Symbol | Today | Linux in slice 1 |
| --- | --- | --- |
| `PixelRect`, `MonitorInfo`, `MonitorTopologyDiff`, `DEFAULT_DPI` | `monitor.rs` (mixed) | **shared**; gate `impl From<RECT>` and the Win32 fns item by item |
| `PausePolicy`, `PauseReason`, `PauseSignals`, `AppPauseRule`, `AppRuleBehavior`, `FullscreenPauseScope`, `evaluate_pause_states`, `evaluate_app_rule_mute` | `pause.rs` (mixed) | **shared**; gate the Win32 sampling fns item by item |
| `CursorSnapshot`, `project_cursor_to_monitors` | `input.rs` (mixed) | **shared**; gate Win32 fns |
| `DesktopHostConfig`, `HostFrameEvents` | `host.rs` (Win32 file) | **verbatim move to `lib.rs`**, still re-exported from `host` |
| `SurfaceCompositionHint` | `embed.rs` (Win32 file) | **verbatim move to `lib.rs`**; ignored on Linux |
| `TrayCommand`, `EmbeddedWindowInspection`, `AppWallpaperConfig` | `tray.rs`, `window.rs`, `app_embed.rs` (Win32 files) | **verbatim move to `lib.rs`**: plain data with no Win32 field types, and `frame-tools` matches their variants or reads their fields |
| `DesktopHostError`, `Result` | `error.rs` | shared; gate the `Win32 { source: windows::core::Error }` variant and helpers; add `Unsupported(&'static str)` for all OSes |
| `NativeWindowHandle` (new, Linux only) | n/a (Windows uses `HWND`) | `pub struct NativeWindowHandle(pub *mut c_void)`, mirroring `HWND`'s shape so `frame-tools` can keep `target.parent_hwnd.0 as isize`. Used by `DesktopEmbedTarget.parent_hwnd`, `DesktopEmbedTarget.insert_after_hwnd` and `refresh_desktop_surface(NativeWindowHandle)` (a no-op on Linux). |
| `DesktopHost` (`new`, `windows`, `reveal_windows`, `pause_states`, `sample_cursor_now`, `enable_raw_mouse_input_now`, `take_raw_left_button_events`, `wait_for_events`, `poll_events`, `embed_target`, `last_cursor`) | `host.rs` | `linux` module type; `new` returns `Err(Unsupported("desktop host"))` in slice 1 and gets a real implementation in slice 2 |
| `WallpaperWindow` (`monitor`, `local_rect`, `hwnd_isize`, `fill_solid_gdi`, `inspect_live_state`, plus the associated functions `create_embedded` and `create_embedded_with_visibility`) | `window.rs` | `linux` type, uninhabited; `create_embedded{,_with_visibility}` are placeholders returning `Err(Unsupported("wallpaper window"))`, because `frame-tools` calls `create_embedded`. All the uninhabited placeholder types also implement `Drop` (`match self.never {}`) so `drop(x)` in `frame-tools` passes `clippy::drop_non_drop`. |
| `DesktopEmbedTarget`, `EmbeddingMode` | `embed.rs` | `linux` types; `EmbeddingMode` has Linux variants (`GnomeShellExtension`, `WlrLayerShell`). `DesktopEmbedTarget` is a real struct, not uninhabited, with the same four fields `frame-tools` reads (`mode`, `parent_hwnd`, `insert_after_hwnd`, `snapshot`); the two handle fields use `NativeWindowHandle`, and `snapshot` is the uninhabited `DesktopHierarchySnapshot`. |
| `EmbeddedWindowInspection` | `window.rs` | `linux` type, same fields that `frame-tools` reads |
| `Synthetic24h2Host`, `SystemTrayIcon`, `EmbeddedAppWallpaper`, `DesktopHierarchySnapshot`, `probe_and_prepare_desktop`, `inspect_desktop_hierarchy`, `list_top_level_shell_windows`, `refresh_desktop_surface`, `enumerate_monitors`, `enable_per_monitor_dpi_awareness` | Win32 files | `linux/unsupported.rs`: same signatures, returning `Err(Unsupported(..))`, empty values or `false` |
| `poll_left_mouse_button`, `signal_named_event`, `trim_process_working_set`, `trim_process_tree_working_sets`, `lower_process_priority_below_normal`, `lower_process_tree_priority_below_normal` | `lib.rs`, `input.rs` | `linux` no-ops in slice 1 (`(false, false)` / nothing). Priority lowering via `setpriority` and the ready-signal mechanism are decided in slice 2. |

**Decision rule for every symbol:** (1) plain cross-platform data (no `HWND`/`RECT` fields) that
lives in an all-Win32 file → verbatim move to `lib.rs`; (2) a Windows-semantic type that
`frame-tools` only constructs or calls → a Linux **uninhabited** type (a private
`std::convert::Infallible` field), whose constructor returns `Err(Unsupported)` and whose
methods are `match self.never {}`. No fake values exist, and slice 2 replaces `DesktopHost` and
`WallpaperWindow` with real types; (3) a free function → a Linux sibling returning
`Err(Unsupported)` or a neutral value.

Before a Windows-only item is stubbed, its exact signature must be checked against the Windows
source. Any type in a stub signature that is Win32 (`HWND`, `RECT`) gets a Linux-neutral
equivalent or is left out, which is only possible if `frame-tools` does not name it. The plan
verifies this per symbol.

Linux module layout in slice 1:

```
crates/desktop-host/src/
  lib.rs              (amber: cfg on mods + re-exports + moved shared types)
  linux/mod.rs        DesktopHost, WallpaperWindow, DesktopEmbedTarget, EmbeddingMode, ...
  linux/unsupported.rs  Windows-only diagnostics, returning Unsupported
```

### 4.3 `frame-web` names used by `frame-tools`

`MediaPlaybackState`, `MediaPropertiesEvent`, `MediaTimelineEvent`, `MediaWallpaperConfig`,
`MediaWallpaperView`, `WebIpcMessage`, `WebWallpaperConfig`, `WebWallpaperView`,
`is_image_media_path`, `resolve_web_wallpaper_input`. Data types and pure helpers stay shared if
they do not touch `wry`. View types get Linux stubs.

### 4.4 Error handling

- Unsupported features: `Err(XxxError::Unsupported("<feature>"))`, displayed as
  "`<feature>` is not supported on Linux yet". `frame-tools` already prints errors through
  `map_err(|e| e.to_string())`.
- Neutral stubs (silent audio, `Active` pause, `None` cursor) emit one `tracing::debug!` at
  construction so behaviour can be diagnosed without log spam.
- No `todo!()`, `unimplemented!()` or `panic!` in Linux paths.

### 4.5 Testing

- `cargo xtask ci` on Linux (local and the new CI job), and the existing Windows CI on the fork.
- Unit tests: each stub crate asserts its Unsupported/neutral contract (for example
  `WasapiLoopbackCapture::start().snapshot()` is all zeros, and `DesktopHost::new` returns `Unsupported`).
- Existing tests in shared code (`MonitorTopologyDiff`, `evaluate_pause_states`, ...) now also run on Linux.
- Manual, **no Wallpaper Engine needed**: `frame-tools render-scene` on the hand-made fixture
  scene (`scene.json` plus PNG layers, built-in fallback shaders) and `render-live2d` on a Live2D
  sample model produce correct PNGs on Vulkan. Recorded in `docs/linux/MANUAL_TESTS.md`. Workshop
  scenes are checked by someone who owns Wallpaper Engine (owner/Seraph) or skipped.

### 4.6 Acceptance

- [ ] `cargo xtask ci` passes on Ubuntu 26.04 and in the `linux-check` CI job
- [ ] Windows CI passes; no Windows file changed beyond the amber list in §4.1 / §4.2
- [ ] `frame-tools` has a zero-line diff
- [ ] `render-scene` (hand-made fixture scene) and `render-live2d` (sample model) produce correct PNGs on Linux

**Upstream PR:** branch `linux-core-build` from `upstream/main`, titled
`feat: build core crates and headless frame-tools on Linux, add Linux CI job`.

## 5. Slice 2 — Wayland desktop host + GNOME backend

### 5.1 Fixed design (independent of the spike)

- The real Linux `DesktopHost` / `WallpaperWindow` replace the slice 1 stubs in `linux/`.
- Wayland client via `smithay-client-toolkit` / `wayland-client` (MIT). The same stack covers
  `wl_output` enumeration, xdg toplevels, and layer-shell for the second backend.
- `WallpaperWindow` implements `HasWindowHandle` / `HasDisplayHandle` with
  `WaylandWindowHandle` / `WaylandDisplayHandle`, so `frame-render`'s existing surface creation
  works unchanged.
- `MonitorInfo` from `wl_output`: `device_name` = output name (`DP-1`), `handle` = global id,
  `bounds` = logical geometry × scale, `dpi_x/y` = `96 × scale`, `is_primary` from the extension if available, otherwise the first output.
- `wait_for_events(timeout)` blocks on the Wayland connection fd with a timeout; `poll_events`
  dispatches the queue and fills `HostFrameEvents` (topology diff from output events; pause and
  cursor from the backend, neutral until slice 5).

### 5.2 Linux-internal backend trait

```rust
// crates/desktop-host/src/linux/backend.rs (sketch, final names in the slice 2 spec)
pub(crate) trait ShellBackend {
    /// Turns a freshly created `wl_surface` into a wallpaper surface on `output`.
    fn attach(&mut self, surface: &WlSurface, output: &MonitorInfo) -> Result<()>;
    /// Called when outputs change.
    fn on_topology_changed(&mut self, monitors: &[MonitorInfo]);
    /// Per-monitor pause hints and cursor, if this backend can observe them.
    fn sample_signals(&mut self) -> BackendSignals;
    fn mode(&self) -> EmbeddingMode;
}
```

Selection at startup: if the compositor advertises `zwlr_layer_shell_v1`, use `LayerShell`
(implemented by whoever takes that slice); else if `XDG_CURRENT_DESKTOP` contains `GNOME`, use
`GnomeShell`; else return `Err(Unsupported("this Wayland compositor"))`.

### 5.3 GNOME spike (throwaway code, answers only)

Mutter does not implement layer-shell, so a GNOME Shell extension has to place our ordinary
toplevel windows into the background. The spike must answer, on GNOME 50 (and spot-check 46):

1. **Placement:** can the extension reliably identify our window (app id plus a per-monitor title
   or tag), keep it on the right monitor at full size, below all windows *and* below Ubuntu's
   desktop-icons extension, on all workspaces?
2. **Mechanism:** does moving the window actor into the Shell's background layer keep Wayland
   frame callbacks flowing (so the renderer keeps animating), or is a different approach needed?
   Compare the actor-move approach against the alternatives and pick one.
3. **Hiding:** keep it out of Alt-Tab, the overview window picker, the dash/taskbar and focus.
4. **Input:** do clicks on the empty desktop reach us, or pass through? Can the extension forward
   cursor position, since Wayland clients cannot read the global cursor?
5. **Worker ↔ extension channel:** title/app-id convention only, or a small D-Bus interface
   (also needed later for pause signals: fullscreen windows, lock screen)?
6. **Versions:** which GNOME Shell versions can one extension source support (`shell-version`
   46–50), and what changed in the APIs we use?
7. **Install path:** where the extension lives in the repo (`linux/gnome-shell-extension/`), how
   users install it (`gnome-extensions install`, then log out and back in), and whether it can be
   published on extensions.gnome.org.

**Spike exit:** a short written answer to each question, plus a recommendation. That becomes
the slice 2 spec. The spike code is deleted.

### 5.4 Slice 2 acceptance (preliminary)

- `frame-tools run-scene <scene>` and `run-live2d <model>` render behind windows on every
  monitor on GNOME 50 Wayland, survive monitor hotplug, and exit cleanly. No visible window in
  Alt-Tab or the overview.
- `cargo xtask ci` is green on both OSes; Windows files are untouched beyond slice 1.

## 6. Later slices (each gets its own spec)

Ordered for developers without Wallpaper Engine: video and images come before audio.

3. **Video + images:** `libmpv.so.2` through mpv's render API into our own Wayland surface
   (embedding by window id is not possible on Wayland), plus the image/GIF path.
4. **Worker plumbing:** replace the Win32 named-event hotswap (`signal_named_event`) with a pipe or
   eventfd handshake; lower priority with `setpriority`; `malloc_trim` instead of working-set trimming.
5. **Paths + Steam detection:** XDG data/cache folders where the code reads `%LOCALAPPDATA%` (~10
   places, some in red-zone files, so raise with the owner first); Linux Steam roots
   (`~/.steam/steam`, `~/.local/share/Steam`, Flatpak Steam) for users who run Wallpaper Engine through Proton.
6. **Auto-pause:** fullscreen/maximized and lock screen via the GNOME extension channel; battery via UPower.
7. **Audio:** PipeWire monitor-stream capture for the spectrum and MPRIS (D-Bus) for media info,
   behind the existing audio names.
8. **UI:** `frame-ui` on Linux (wry/WebKitGTK, tray via StatusNotifierItem/AppIndicator, global
   shortcuts portal, XDG autostart, self-updater disabled).
9. **Web wallpapers:** WebKitGTK in its own wallpaper surface.
10. **Packaging + release:** `.deb` and AppImage bundling the GNOME extension; a Linux release job.
    Flatpak is deferred because its sandbox cannot install a Shell extension.

## 7. Open questions for the owner (post in the issue)

1. **Split:** we take the core build plus GNOME, and the layer-shell backend goes to whoever claims it. OK?
2. **Naming:** on Linux, keep exporting Windows-flavoured names (`WasapiLoopbackCapture`,
   `SmtcMediaMonitor`) so `frame-tools` stays untouched, or introduce neutral aliases later?
3. **Verbatim moves:** OK to move `DesktopHostConfig`, `HostFrameEvents` and
   `SurfaceCompositionHint` verbatim into `desktop-host/src/lib.rs`?
4. **Extension licence:** the GNOME Shell extension runs inside GPL GNOME Shell. Is licensing it
   `MIT OR Apache-2.0` like the rest acceptable, or should it be GPL-2.0-or-later as
   extensions.gnome.org commonly expects?

## 8. Risks

| Risk | Mitigation |
| --- | --- |
| Hidden or background-layer windows stop getting frame callbacks on GNOME | Spike question 2 decides the mechanism before any design is written |
| GNOME Shell private APIs change between versions | Pin `shell-version`, keep extension code minimal, run a manual test per release |
| Stub signatures drift from Windows | Unit tests per stub; the Linux CI job catches compile drift on every PR |
| Clippy dead-code warnings from gated Win32 helpers | Gate at the smallest item; no blanket `allow(dead_code)` |
| Windows regression from amber edits | Windows CI on the fork before every upstream PR; diff limited to §4.1 / §4.2 files |
