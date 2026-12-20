# Linux Port Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Run frame-rust on Ubuntu 26.04 / GNOME 46+ Wayland without changing its Windows behaviour. Start with a Linux build of the whole workspace, then a GNOME desktop host, then the remaining features slice by slice.

**Architecture:** Each platform crate exports the same public names on Linux as on Windows. Linux code sits in `src/linux/` modules behind `#[cfg]`, so `frame-tools` compiles unchanged. Features Linux doesn't have yet return `Unsupported` errors or neutral values. Inside Linux only, one `ShellBackend` trait picks GNOME (Shell extension) or wlr-layer-shell at runtime.

**Tech Stack:** Rust 2024 stable, wgpu 31 (Vulkan), `smithay-client-toolkit` / `wayland-client` (slice 2), GNOME Shell extension (ESM JavaScript, slice 2), libmpv (slice 3), PipeWire / MPRIS (slice 7), GitHub Actions.

**Spec:** `docs/superpowers/specs/2026-12-20-linux-support-design.md`. Rules: `AGENTS.md`.

## How this plan is organised

| Part | Slice | Detail level | Gate before starting |
|---|---|---|---|
| A | 0: docs + no-WE fixtures | full tasks | none |
| B | 1: Linux core build + CI | full tasks | owner Q1 answered in the issue (who does the core build) |
| C | 2a: GNOME spike | full tasks (throwaway) | slice 1 merged on `linux` |
| D | 2b–10 | outline tasks | each needs its own spec plus a detailed plan written from it (writing-plans), using the spike or previous slice results |

Detailed tasks for 2b–10 can't be written honestly yet, because they depend on spike answers and owner decisions. Part D gives each slice's scope, files, entry gate and acceptance, so the roadmap is complete and ordered.

## Global Constraints

- Platform: Ubuntu 26.04 LTS (GNOME Shell 50) on Wayland is primary; GNOME 46 is the floor. X11 and app wallpapers are out of scope.
- Windows behaviour, output, performance and defaults are unchanged; Windows CI stays green.
- `cargo xtask ci` (fmt check, `clippy --workspace --all-targets -- -D warnings`, `test --workspace`) passes on Linux, with `xtask` itself unchanged.
- `frame-tools` has a **zero-line diff** in slice 1.
- Edit only green/amber files per `AGENTS.md` §3; list every amber file with a reason in the PR.
- Every `unsafe` block has `// SAFETY:`; no `todo!()`, `unimplemented!()` or `panic!` in Linux paths.
- Owner's style: `//!` module header, `///` on every public item, hand-written error enums (no `thiserror`/`anyhow`), `tracing::warn!` fully qualified, inline `#[cfg(test)] mod tests`.
- Linux dependencies go under `[target."cfg(target_os = \"linux\")".dependencies]`, Windows dependencies under `[target."cfg(windows)".dependencies]`; licences MIT/Apache-2.0/BSD/Zlib only.
- Clean-room only: nothing from `linux-wallpaperengine`, GNOME Hanabi, Komorebi or other GPL projects. No Wallpaper Engine assets in git.
- Commits use the owner's prefixes without scopes (`feat:`, `fix:`, `docs:`, `ci:`, `chore:`), work lands on `linux`, and upstream PRs come from `linux-<slice>` branches cut from `upstream/main`.
- `Unsupported` error text: "`<feature>` is not supported on Linux yet".

## Review Focus

1. **Headless GPU tests on a GPU-less CI runner.** `render` tests call `GpuContext::new` (`scene_renderer.rs`, `animated_color.rs`). On Linux CI they must find Mesa's software Vulkan driver (lavapipe), not fail. Pinned in Task 10: the CI job installs `mesa-vulkan-drivers` and the render tests run.
2. **`Dx12` hardcoded in `frame-tools`** (`phase4b.rs:451`, `live2d.rs:138/339`, `main.rs:247–271`) must still find an adapter on Linux. Pinned in Task 3 (`resolve_backends` maps every preference to `VULKAN` off Windows) and Task 9 (`render-live2d` produces a PNG).
3. **An embedded MP4 `.tex` video texture in a scene on Linux** must log one warning and skip that texture, not crash or blank the scene. Pinned in Task 3 by the stub contract (`from_mp4_bytes` returns `Err`); the scene path already handles `Err` (`scene_renderer.rs:9939–9958`).
4. **Running a desktop command on Linux** (`run-scene`, `run-wallpaper`, `probe-desktop`) must exit with code 1 and the `Unsupported` message, not panic. Pinned in Task 7 (unit test) and Task 9 (CLI check).
5. **A scene with no Wallpaper Engine assets installed** must still render its particle and `"shape": "quad"` layers using fallbacks. Pinned in Task 9 by the no-WE fixture scene.

---

# Part A — Slice 0: docs and no-WE test fixtures

### Task 0: Linux manual-test doc and fixture recipe

**Files:**
- Create: `docs/linux/MANUAL_TESTS.md`
- Modify: `AGENTS.md` (add §10 "Testing without Wallpaper Engine")

**Interfaces:**
- Produces: fixture layout used by Tasks 9 and later slices:
  `tests/fixtures/linux/{video/loop-1080p.mp4, video/loop-4k.mp4, image/still-4k.jpg, image/anim.gif, live2d/<model>/<model>.model3.json, scene-nowe/{project.json, scene.json, ...}}` (all gitignored).

- [ ] **Step 1: Write `docs/linux/MANUAL_TESTS.md`** in the same structure as `docs/MANUAL_TESTS.md` (environment metadata block, then per-slice "Commands to run" and Pass/Fail table). Include:
  - The fixture sources: Pexels/Pixabay videos (free licence); Wallhaven/Unsplash images; Live2D official sample models (Free Material License, local use only); and that MoeWalls/MotionBGs-style rips must never be used.
  - The fixture paths above, and a rule that nothing under `tests/fixtures/` is committed.
  - Slice 1 section: the `render-scene` / `render-live2d` / `tex-to-png` commands from Task 9.
  - Environment block fields: Ubuntu version, `gnome-shell --version`, GPU and Vulkan driver (`vulkaninfo --summary`), monitor topology, libmpv version.
- [ ] **Step 2: Add §10 to `AGENTS.md`**: Workshop scenes need Wallpaper Engine ownership. Contributors without it test with the fixtures above. Workshop-scene checks are requested from someone who owns it, or marked "not run" in the PR.
- [ ] **Step 3: Commit** (`AGENTS.md` is ignored upstream, so force-add it on `linux` only)

```bash
git add docs/linux/MANUAL_TESTS.md docs/superpowers/specs docs/superpowers/plans
git add -f AGENTS.md
git commit -m "docs: add Linux port rules, design spec, plan, and no-WE manual test fixtures"
```

---

# Part B — Slice 1: Linux core build + CI

Work on `linux`. When the slice is done, cut `linux-core-build` from `upstream/main` and cherry-pick only the code commits (Task 11).

### Task 1: Linux build prerequisites and baseline inventory

**Files:**
- Modify: `docs/linux/MANUAL_TESTS.md` (append "Build prerequisites")

- [ ] **Step 1: Install build dependencies**

Run: `sudo apt install build-essential pkg-config libasound2-dev libvulkan1 mesa-vulkan-drivers vulkan-tools`
Expected: `vulkaninfo --summary` lists at least one device (hardware GPU and/or `llvmpipe` lavapipe).

- [ ] **Step 2: Record the baseline**

Run: `mkdir -p /tmp/frame-linux && cargo check --workspace --all-targets --keep-going 2>&1 | grep -E "^error" | sort | uniq -c | sort -rn > /tmp/frame-linux/baseline-errors.txt`
Expected: errors only in `frame-audio` (`windows::` in `wasapi.rs`, `media.rs`), `frame-render` (`video_tex.rs`), `frame-desktop-host`, `frame-web` / `frame-ui` (GTK `-sys` build scripts, Win32). Errors anywhere else are new information: add them to the matching task below before continuing.

- [ ] **Step 3: Append the apt line to the "Build prerequisites" section** of `docs/linux/MANUAL_TESTS.md`, then commit (`docs: add Linux build prerequisites`).

### Task 2: `frame-audio` builds on Linux with neutral stubs

**Files:**
- Modify: `crates/audio/Cargo.toml` (move `windows` to the `cfg(windows)` table)
- Modify: `crates/audio/src/lib.rs` (`#[cfg(windows)]` on `pub mod wasapi;` and its `pub use`; add `#[cfg(target_os = "linux")] mod linux;` + `pub use linux::{OtherAudioMonitor, SmtcMediaMonitor, WasapiLoopbackCapture};`)
- Modify: `crates/audio/src/media.rs` (item-level `#[cfg(windows)]` on the `windows::` imports, `SharedMediaState`, `SmtcMediaMonitor` and its impl/helpers; `MediaPlaybackState` and `MediaMetadataSnapshot` stay shared)
- Create: `crates/audio/src/linux.rs`

**Interfaces:**
- Produces (Linux; same signatures as Windows):
  - `WasapiLoopbackCapture::start() -> Self`, `set_paused(&self, bool)`, `snapshot(&self) -> AudioSpectrumSnapshot`, `stop(&mut self)`
  - `OtherAudioMonitor::start() -> Self`, `is_other_app_playing(&self) -> bool`, `stop(&mut self)`
  - `SmtcMediaMonitor::start() -> Self`, `snapshot_if_changed(&self, &mut u64) -> Option<MediaMetadataSnapshot>`, `timeline_if_changed(&self, &mut u64) -> Option<(f64, f64)>`, `latest(&self) -> MediaMetadataSnapshot`, `stop(&mut self)`

- [ ] **Step 1: Write the failing tests** in `crates/audio/src/linux.rs`

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use crate::MediaMetadataSnapshot;

    #[test]
    fn loopback_capture_is_always_silent() {
        let mut cap = WasapiLoopbackCapture::start();
        cap.set_paused(false);
        let snap = cap.snapshot();
        assert!(snap.is_silent());
        assert_eq!(snap.peak, 0.0);
        cap.stop();
    }

    #[test]
    fn other_audio_monitor_never_reports_playback() {
        assert!(!OtherAudioMonitor::start().is_other_app_playing());
    }

    #[test]
    fn media_monitor_never_reports_changes() {
        let m = SmtcMediaMonitor::start();
        let mut rev = 0_u64;
        assert!(m.snapshot_if_changed(&mut rev).is_none());
        assert!(m.timeline_if_changed(&mut rev).is_none());
        assert_eq!(m.latest(), MediaMetadataSnapshot::default());
        assert_eq!(rev, 0);
    }
}
```

- [ ] **Step 2: Run them to see the failure**

Run: `cargo test -p frame-audio`
Expected: FAIL to compile (types not defined on Linux, or `windows::` errors).

- [ ] **Step 3: Implement the three stub types in `crates/audio/src/linux.rs`.** Use a `//!` header such as "Linux placeholders for loopback capture, other-app audio and media session monitoring until the PipeWire/MPRIS slice". Unit structs, one `tracing::debug!` in each `start()`, and `snapshot()` returns `AudioSpectrumSnapshot::default()`. Then apply the `Cargo.toml` / `lib.rs` / `media.rs` gating listed under Files. `rodio` stays unconditional.
- [ ] **Step 4: Run the tests to see them pass**

Run: `cargo test -p frame-audio && cargo clippy -p frame-audio --all-targets -- -D warnings`
Expected: PASS, no warnings (if gating leaves an unused Win32 helper, gate that helper too; no blanket `allow`).

- [ ] **Step 5: Commit**: `feat: build frame-audio on Linux with neutral loopback, media and other-audio placeholders`

### Task 3: `frame-render` builds on Linux; Vulkan for every backend preference

**Files:**
- Modify: `crates/render/Cargo.toml` (move `windows` to the `cfg(windows)` table)
- Modify: `crates/render/src/lib.rs` (`#[cfg(windows)] pub mod video_tex;` + `#[cfg(not(windows))] #[path = "linux/video_tex.rs"] pub mod video_tex;`)
- Create: `crates/render/src/linux/video_tex.rs`
- Modify: `crates/render/src/context.rs:103-109` (extract the backend `match` into `resolve_backends`)

**Interfaces:**
- Produces:
  - `pub(crate) fn resolve_backends(pref: GraphicsBackendPreference) -> wgpu::Backends`. On Windows it is identical to today's match; on Linux it always returns `wgpu::Backends::VULKAN`.
  - Linux `VideoTexturePlayer` with the same public API as `video_tex.rs`: `from_mp4_bytes(gpu: &GpuContext, mp4_bytes: &[u8], flags_raw: u32, label: &str) -> Result<(Self, GpuTexture), String>` (always `Err("embedded MP4 video textures are not supported on Linux yet".into())`), `const fn width(&self) -> u32`, `const fn height(&self) -> u32`, `request_time(&self, f32)`, `upload_ready(&self, &GpuContext, &mut wgpu::CommandEncoder, &GpuTexture)`. Make it uninhabited (`never: std::convert::Infallible`, methods `match self.never {}`) so no instance can exist.

- [ ] **Step 1: Write the failing tests** in `context.rs`'s test module (create one if absent)

```rust
#[cfg(not(windows))]
#[test]
fn every_backend_preference_resolves_to_vulkan_off_windows() {
    for pref in [
        GraphicsBackendPreference::Dx12,
        GraphicsBackendPreference::Vulkan,
        GraphicsBackendPreference::Dx12WithVulkanFallback,
    ] {
        assert_eq!(resolve_backends(pref), wgpu::Backends::VULKAN);
    }
}

#[cfg(windows)]
#[test]
fn windows_backend_resolution_is_unchanged() {
    assert_eq!(resolve_backends(GraphicsBackendPreference::Dx12), wgpu::Backends::DX12);
    assert_eq!(resolve_backends(GraphicsBackendPreference::Vulkan), wgpu::Backends::VULKAN);
    assert_eq!(
        resolve_backends(GraphicsBackendPreference::Dx12WithVulkanFallback),
        wgpu::Backends::DX12 | wgpu::Backends::VULKAN
    );
}
```

- [ ] **Step 2: Run** `cargo test -p frame-render resolve` → Expected: FAIL (`resolve_backends` not found).
- [ ] **Step 3: Implement** `resolve_backends` (a `#[cfg(windows)]` / `#[cfg(not(windows))]` sibling pair, following the `steam.rs` pattern), call it from `create_instance`, and add the Linux `video_tex` stub and the `Cargo.toml` / `lib.rs` gating.
- [ ] **Step 4: Run** `cargo test -p frame-render && cargo test -p frame-script && cargo clippy -p frame-render -p frame-script --all-targets -- -D warnings`
  Expected: PASS. The GPU tests in `scene_renderer.rs` / `animated_color.rs` run on lavapipe or your GPU. If one fails only on pixel tolerance, record it in the PR, don't change the test, and ask the owner.
- [ ] **Step 5: Commit**: `feat: build frame-render on Linux with Vulkan backend resolution and video texture placeholder`

### Task 4: `frame-video` finds the system `libmpv` on Linux

**Files:**
- Modify: `crates/video/src/mpv_ffi.rs` (`candidate_mpv_dll_paths`, append Linux names)

**Interfaces:**
- Produces: on Linux, `candidate_mpv_dll_paths(None)` ends with `libmpv.so.2` and then `libmpv.so` (bare names, so `dlopen` uses the system library path).

- [ ] **Step 1: Write the failing test** in `mpv_ffi.rs` tests

```rust
#[cfg(target_os = "linux")]
#[test]
fn candidate_paths_end_with_linux_sonames() {
    let list = candidate_mpv_dll_paths(None);
    let n = list.len();
    assert_eq!(list[n - 2], Path::new("libmpv.so.2"));
    assert_eq!(list[n - 1], Path::new("libmpv.so"));
}
```

- [ ] **Step 2: Run** `cargo test -p frame-video candidate` → Expected: FAIL.
- [ ] **Step 3: Implement**: a `#[cfg(target_os = "linux")]` block at the end of `candidate_mpv_dll_paths` pushing the two names. Add one doc line stating the Linux names.
- [ ] **Step 4: Run** `cargo test -p frame-video` → Expected: PASS (existing Windows-path tests still pass on Linux).
- [ ] **Step 5: Commit**: `feat: search system libmpv.so.2 on Linux`

### Task 5: `frame-web` builds on Linux without wry

**Files:**
- Modify: `crates/web/Cargo.toml` (`wry` → `cfg(windows)` table)
- Modify: `crates/web/src/host.rs`, `media_host.rs`, `protocol.rs` (item-level `#[cfg(windows)]` on `wry` imports, `WebWallpaperView` + impl, `MediaWallpaperView` + impl, `serve_local_asset`, `serve_media_request`, and helpers only they use)
- Modify: `crates/web/src/lib.rs` (gate the two view re-exports; add `#[cfg(target_os = "linux")] mod linux;` + `pub use linux::{MediaWallpaperView, WebWallpaperView};`)
- Modify: `crates/web/src/error.rs` (add `Unsupported(&'static str)` with the global message format)
- Create: `crates/web/src/linux.rs`

**Interfaces:**
- Produces (Linux): uninhabited `WebWallpaperView` and `MediaWallpaperView` with every public method of the Windows types, same signatures (`build_for_window<W: HasWindowHandle>(..) -> Result<Self>` returns `Err(WebError::Unsupported("web wallpapers"))` / `Err(WebError::Unsupported("media wallpapers"))`, all other methods `match self.never {}`). The shared items `WebIpcMessage`, `WebWallpaperConfig`, `MediaWallpaperConfig`, `resolve_web_wallpaper_input`, `is_image_media_path`, `build_entry_url` and all of `shim.rs` are unchanged.

- [ ] **Step 1: Write the failing test** in `linux.rs`: build a `WebWallpaperView` for a dummy `HasWindowHandle` that returns `Err(HandleError::Unavailable)` and assert `matches!(err, WebError::Unsupported(_))`; likewise for `MediaWallpaperView` with `MediaWallpaperConfig` filled from its fields. Also assert `WebError::Unsupported("web wallpapers").to_string() == "web wallpapers is not supported on Linux yet"`.
- [ ] **Step 2: Run** `cargo test -p frame-web` → Expected: FAIL.
- [ ] **Step 3: Implement** the gating and `linux.rs`. Check each stub signature against `host.rs:96–483` and `media_host.rs:327–440`.
- [ ] **Step 4: Run** `cargo test -p frame-web && cargo clippy -p frame-web --all-targets -- -D warnings` → Expected: PASS; the `shim.rs` / `protocol.rs` pure tests now also run on Linux.
- [ ] **Step 5: Commit**: `feat: build frame-web on Linux with web and media view placeholders`

### Task 6: `frame-desktop-host` shared types (verbatim moves and item gating)

**Files:**
- Modify: `crates/desktop-host/Cargo.toml` (`windows` → `cfg(windows)` table)
- Modify: `crates/desktop-host/src/lib.rs`: receive **verbatim** `DesktopHostConfig`, `HostFrameEvents` (from `host.rs`), `SurfaceCompositionHint` (from `embed.rs`), `TrayCommand` (from `tray.rs`), `EmbeddedWindowInspection` (from `window.rs`), and `AppWallpaperConfig` with its `impl` (from `app_embed.rs`). Gate the Win32 free functions (`trim_*`, `lower_*`, `collect_descendant_pids`, `signal_named_event`) with `#[cfg(windows)]`, and gate the Win32 `pub mod`s and their `pub use` lines.
- Modify: `crates/desktop-host/src/{host,embed,tray,window,app_embed}.rs`: delete only the moved items and add `use crate::{...}` for them; nothing else changes.
- Modify: `crates/desktop-host/src/{monitor,pause,input}.rs`: item-level `#[cfg(windows)]` on `windows::` imports, `impl From<RECT> for PixelRect`, and the Win32 functions (`enable_per_monitor_dpi_awareness`, `enumerate_monitors`, `map_screen_rect_to_parent`, `query_*`, `sample_*`, `register_raw_mouse_input`, `poll_left_mouse_button`, `decode_raw_mouse_buttons` and their private helpers).
- Modify: `crates/desktop-host/src/error.rs`: `#[cfg(windows)]` on the `Win32` variant, its `Display`/`source` arms and `win32_err` / `last_win32_err`; add `Unsupported(&'static str)` on all OSes.

**Interfaces:**
- Produces: on all OSes, `PixelRect`, `MonitorInfo`, `MonitorTopologyDiff`, `DEFAULT_DPI`, all `pause.rs` policy types plus `evaluate_pause_states` / `evaluate_app_rule_mute`, `CursorSnapshot`, `project_cursor_to_monitors`, the six moved types, and `DesktopHostError::Unsupported(&'static str)` displaying "`<feature>` is not supported on Linux yet".
- The paths `frame_desktop_host::host::DesktopHostConfig` etc. keep working on Windows via `pub use crate::DesktopHostConfig;` in the old module.

- [ ] **Step 1: Write the failing test** in `error.rs` tests: `assert_eq!(DesktopHostError::Unsupported("desktop host").to_string(), "desktop host is not supported on Linux yet");`
- [ ] **Step 2: Run** `cargo test -p frame-desktop-host --lib error` → Expected: FAIL (crate does not build on Linux).
- [ ] **Step 3: Do the moves and gating.** A move is cut and paste: identical text, docs, derives and order. Verify with `git diff --color-moved=dimmed-zebra`: every moved block shows as moved, not edited.
- [ ] **Step 4: Run on Linux** `cargo test -p frame-desktop-host --lib` → Expected: the shared tests (`monitor.rs` ×4, `pause.rs` ×4, `input.rs` pure ones, `error`) PASS. The crate's Linux module comes in Task 7, so `lib.rs` may temporarily lack the Linux re-exports. That's fine as long as the crate compiles.
- [ ] **Step 5: Check Windows type correctness**: `rustup target add x86_64-pc-windows-msvc && cargo check -p frame-desktop-host --target x86_64-pc-windows-msvc`. If it fails only in C build scripts of other crates, it's not our error; otherwise fix. The authoritative check is Windows CI in Task 11.
- [ ] **Step 6: Commit**: `feat: share platform-neutral desktop-host types across OSes and add Unsupported error`

### Task 7: `frame-desktop-host` Linux module (placeholders)

**Files:**
- Create: `crates/desktop-host/src/linux/mod.rs`: `DesktopHost`, `WallpaperWindow`, `DesktopEmbedTarget`, `EmbeddingMode`, free fns
- Create: `crates/desktop-host/src/linux/unsupported.rs`: `Synthetic24h2Host`, `SystemTrayIcon`, `EmbeddedAppWallpaper`, `DesktopHierarchySnapshot`, Windows-only diagnostics
- Modify: `crates/desktop-host/src/lib.rs` (`#[cfg(target_os = "linux")] mod linux;` + `pub use linux::{...}` covering every name in spec §4.2)

**Interfaces:**
- Produces (Linux):
  - `pub enum EmbeddingMode { GnomeShellExtension, WlrLayerShell }` (`Debug, Clone, Copy, PartialEq, Eq`)
  - `pub struct DesktopEmbedTarget { pub mode: EmbeddingMode }`
  - `DesktopHost` (uninhabited): `new(DesktopHostConfig) -> Result<Self>` returns `Err(DesktopHostError::Unsupported("desktop host"))`; `windows(&self) -> &[WallpaperWindow]`, `reveal_windows(&self)`, `pause_states(&self) -> &HashMap<String, PauseReason>`, `sample_cursor_now(&mut self) -> Option<&CursorSnapshot>`, `enable_raw_mouse_input_now(&self) -> Result<()>`, `take_raw_left_button_events(&self) -> (u32, u32)`, `wait_for_events(&self, u32)`, `poll_events(&mut self, bool) -> Result<HostFrameEvents>`, `embed_target(&self) -> &DesktopEmbedTarget`, `last_cursor(&self) -> Option<&CursorSnapshot>`. Every signature must be copied from the Windows `host.rs`.
  - `WallpaperWindow` (uninhabited): `monitor(&self) -> &MonitorInfo`, `local_rect(&self) -> PixelRect`, `hwnd_isize(&self) -> isize`, `fill_solid_gdi(&self, u8, u8, u8) -> Result<()>`, `inspect_live_state(&self) -> EmbeddedWindowInspection`, plus `HasWindowHandle` / `HasDisplayHandle` (`match self.never {}`). Copy the signatures from `window.rs`.
  - Free fns: `poll_left_mouse_button() -> (bool, bool)` returns `(false, false)`; `enumerate_monitors() -> Result<Vec<MonitorInfo>>` returns `Err(Unsupported("monitor enumeration"))`; `enable_per_monitor_dpi_awareness() -> bool` returns `false`; `signal_named_event(&str)`, `trim_process_working_set()`, `trim_process_tree_working_sets()`, `lower_process_priority_below_normal()`, `lower_process_tree_priority_below_normal()` are no-ops; `probe_and_prepare_desktop()` and `inspect_desktop_hierarchy()` return `Err(Unsupported(..))`; `list_top_level_shell_windows()` returns `(0, Vec::new())`. `refresh_desktop_surface` takes `HWND` on Windows; check how `frame-tools` calls it (`main.rs`). Provide a Linux sibling accepting the argument type `frame-tools` passes; if that type is Win32-only, record it in the PR as an owner question rather than editing tools.
  - `unsupported.rs`: uninhabited `Synthetic24h2Host` (`create(PixelRect) -> Result<Self>` returns Err; `as_embed_target`, `overlay_hwnd_isize`, `parent_hwnd_isize`), `SystemTrayIcon` (`new`, `new_with_ui`, `new_with_ui_and_icon` return Err; `update_status`, `poll_commands`), `EmbeddedAppWallpaper` (`launch_into(&WallpaperWindow, &AppWallpaperConfig) -> Result<Self>` returns Err; `pid`, `child_hwnd_isize`, `is_alive`, `resize`, `set_paused`), and uninhabited `DesktopHierarchySnapshot` with `impl Display`.

- [ ] **Step 1: Write the failing tests** in `linux/mod.rs`

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DesktopHostConfig, DesktopHostError, PixelRect};

    #[test]
    fn desktop_host_reports_unsupported() {
        let err = DesktopHost::new(DesktopHostConfig::default()).err().expect("must fail");
        assert!(matches!(err, DesktopHostError::Unsupported("desktop host")));
    }

    #[test]
    fn windows_only_diagnostics_report_unsupported() {
        assert!(matches!(probe_and_prepare_desktop(), Err(DesktopHostError::Unsupported(_))));
        assert!(matches!(inspect_desktop_hierarchy(), Err(DesktopHostError::Unsupported(_))));
        assert!(Synthetic24h2Host::create(PixelRect::default()).is_err());
        assert!(SystemTrayIcon::new("frame-rust").is_err());
        assert_eq!(list_top_level_shell_windows(), (0, Vec::new()));
        assert_eq!(poll_left_mouse_button(), (false, false));
    }
}
```

(If `PixelRect` has no `Default`, construct it from its public fields. Don't add a derive to the shared type.)

- [ ] **Step 2: Run** `cargo test -p frame-desktop-host` → Expected: FAIL (names missing).
- [ ] **Step 3: Implement** `linux/mod.rs` and `linux/unsupported.rs` per the Interfaces block, using `//!` headers and `///` on each item explaining the Linux behaviour.
- [ ] **Step 4: Run** `cargo test -p frame-desktop-host && cargo clippy -p frame-desktop-host --all-targets -- -D warnings` → Expected: PASS.
- [ ] **Step 5: Commit**: `feat: add Linux desktop-host placeholders matching the Windows public API`

### Task 8: `frame-ui` compiles on Linux as an "unsupported" binary

**Files:**
- Modify: `crates/ui/Cargo.toml` (`windows`, `wry`, `sevenz-rust2`/`zip`/`image` only if Win-only; check usage first → `cfg(windows)` table)
- Modify: `crates/ui/src/lib.rs` (inner attribute `#![cfg(windows)]` after the `//!` header)
- Modify: `crates/ui/src/main.rs` (existing `main` gets `#[cfg(windows)]`; add `#[cfg(not(windows))] fn main() -> std::process::ExitCode` printing `frame-ui is not supported on Linux yet` to stderr and returning `ExitCode::FAILURE`)

- [ ] **Step 1: Run** `cargo build -p frame-ui` → Expected: FAIL (GTK `-sys` / Win32).
- [ ] **Step 2: Apply the three edits.**
- [ ] **Step 3: Run** `cargo build -p frame-ui && ./target/debug/frame-ui; echo "exit=$?"` → Expected: the message and `exit=1`. `cargo clippy -p frame-ui --all-targets -- -D warnings` passes.
- [ ] **Step 4: Commit**: `feat: build frame-ui on Linux as an unsupported-platform stub`

### Task 9: Whole-workspace check, zero-diff `frame-tools`, and no-WE smoke tests

**Files:**
- Create (gitignored): `tests/fixtures/linux/scene-nowe/project.json`, `scene.json`
- Modify: `docs/linux/MANUAL_TESTS.md` (slice 1 results)

- [ ] **Step 1: Run the whole gate**

Run: `cargo xtask ci`
Expected: fmt, clippy and tests all pass. Fix by revisiting the owning task, never by editing `frame-tools`.

- [ ] **Step 2: Prove `frame-tools` is untouched**

Run: `git diff upstream/main --stat -- crates/tools`
Expected: empty output.

- [ ] **Step 3: Unsupported paths fail cleanly**

Run: `cargo run -p frame-tools -- run-scene tests/fixtures/linux/scene-nowe; echo "exit=$?"`
Expected: `Error: desktop host is not supported on Linux yet` and `exit=1`, with no panic message. Repeat with `probe-desktop`.

- [ ] **Step 4: Build the no-WE fixture scene.** Base the `project.json` on the `frame-scene` project parser tests (`type: "scene"`, `file: "scene.json"`). The `scene.json` has `general.clearcolor`, `orthogonalprojection` 1920×1080, one object with `"shape": "quad"`, and one particle object whose texture does not exist (it should use the procedural `soft_radial_glow` fallback). Copy the field shapes from the parser tests in `crates/scene/src/scene.rs` / `particle.rs`. Image layers need `.tex` files, which can't be made without Wallpaper Engine, so leave them out.
- [ ] **Step 5: Render it**

Run: `cargo run --release -p frame-tools -- render-scene tests/fixtures/linux/scene-nowe --out /tmp/frame-linux/nowe.png --time 2.0`
Expected: the PNG shows the quad and glowing particles over the clear colour, and the log reports 0 skipped layers.

- [ ] **Step 6: Render a Live2D sample**

Run: `cargo run --release -p frame-tools -- render-live2d tests/fixtures/linux/live2d/<model>/<model>.model3.json --out /tmp/frame-linux/live2d.png`
Expected: the model renders with correct alpha and masks (compare by eye with the model's official preview image).

- [ ] **Step 7: Record the results** (environment block, Pass/Fail per command) in `docs/linux/MANUAL_TESTS.md` and commit: `docs: record Linux slice 1 manual test results`

### Task 10: Linux CI job

**Files:**
- Modify: `.github/workflows/ci.yml` (append job `linux-check`; the existing job is not edited)

- [ ] **Step 1: Add the job.** `runs-on: ubuntu-latest`, `name: Linux fmt + clippy + test`. Steps: checkout v4, `dtolnay/rust-toolchain@stable` with `rustfmt, clippy`, `Swatinem/rust-cache@v2`, `sudo apt-get update && sudo apt-get install -y pkg-config libasound2-dev libvulkan1 mesa-vulkan-drivers`, then the same three `cargo` commands as the Windows job.
- [ ] **Step 2: Push `linux` to the fork and watch both jobs**

Run: `git push origin linux` (after asking the user), then `gh run watch --repo Zamiul-rashid/frame-rust`
Expected: `Windows fmt + clippy + test` and `Linux fmt + clippy + test` both succeed. If the GPU tests fail on Linux CI, check that lavapipe was found (log the adapter name). Don't skip the tests.

- [ ] **Step 3: Commit** (before the push in Step 2): `ci: add Linux fmt, clippy and test job`

### Task 11: Upstream PR for slice 1

- [ ] **Step 1: Cut the PR branch**: `git fetch upstream && git switch -c linux-core-build upstream/main && git cherry-pick <code commits from Tasks 2–8, 10>`. Leave out `AGENTS.md`, `docs/superpowers/**` and fixtures. `docs/linux/MANUAL_TESTS.md` is included only if the owner wants Linux docs upstream; ask in the PR.
- [ ] **Step 2: Append a Linux entry to `docs/PROGRESS.md`** under Completed (dense bullet style, files in backticks). Commit: `docs: add Linux core build to PROGRESS.md`.
- [ ] **Step 3: Run** `cargo xtask ci` on the branch → Expected: PASS.
- [ ] **Step 4: Open a draft PR** (after asking the user) titled `feat: build core crates and headless frame-tools on Linux, add Linux CI job`. Use the PR template, add an "Amber files changed" list with a one-line reason each, link the issue, and include the spec §7 questions that are still open.
- [ ] **Step 5: Merge `upstream/main` back into `linux`** once accepted (`git merge upstream/main`).

---

# Part C — Slice 2a: GNOME spike (throwaway)

Timebox: 2–3 days. The code lives on a local `spike-gnome` branch and is deleted afterwards. Output: `docs/superpowers/specs/<date>-gnome-backend-findings.md` answering spec §5.3 questions 1–7.

### Task 12: Minimal Wayland toplevel that renders with wgpu

- [ ] **Step 1:** In a scratch binary inside a throwaway crate (not a workspace member), open an xdg toplevel with app id `io.github.frame_rust.Wallpaper` and title `frame-rust-wallpaper@<output-name>` using `smithay-client-toolkit`. Create a wgpu Vulkan surface from its `wl_surface` / `wl_display`, and clear it to a colour that changes over time at 30 FPS.
- [ ] **Step 2:** Log the FPS the client actually achieves. This is the baseline for question 2.

### Task 13: Minimal GNOME Shell extension that backgrounds the window

- [ ] **Step 1:** Write `metadata.json` (uuid `frame-rust@zamiul-rashid.github.io`, `shell-version` `["46","47","48","49","50"]`) and an ESM `extension.js` that watches `global.display` `window-created`, matches the app id from Task 12, and moves or clones the window actor into the Shell's background layer, sized to the output named in the title. Write it from the GNOME Shell / Mutter API docs only (clean-room).
- [ ] **Step 2:** Install it with `gnome-extensions install --force`, log out and back in, run `gnome-extensions enable`, and run Task 12's binary.
- [ ] **Step 3:** Measure and answer questions 1–4. Is it below windows and Ubuntu's desktop icons, on every workspace and monitor? Do frame callbacks keep the FPS from Step 2 of Task 12 (record it)? Is it hidden from Alt-Tab, the overview and the dash? What happens to input? Try at least two mechanisms (actor move vs `Clutter.Clone`) and record which keeps animating.
- [ ] **Step 4:** Answer questions 5–7: the channel (title convention vs D-Bus; also needed for pause and cursor later), the version spread (test GNOME 46 in a VM or live ISO if available), and the install/publish story.

### Task 14: Findings doc and decision

- [ ] **Step 1:** Write the findings doc: one section per question with the evidence (FPS numbers, screenshots, API names used), then a recommended mechanism.
- [ ] **Step 2:** Delete the spike branch. Commit the findings on `linux`: `docs: record GNOME backend spike findings`.
- [ ] **Step 3:** Write the slice 2b spec from the findings (brainstorming), then its detailed plan (writing-plans).

---

# Part D — Later slices (outline; each gets spec → detailed plan first)

Each slice below is one upstream PR from a `linux-<slice>` branch, and each must keep `cargo xtask ci` green on both OSes and leave Windows unchanged.

### Slice 2b: Wayland desktop host + GNOME backend
- **Entry gate:** Task 14 findings accepted. Owner answers on spec §7 Q3/Q4.
- **Files:** `crates/desktop-host/src/linux/{mod,host,window,monitor,backend,gnome}.rs` (replacing slice 1 placeholders for `DesktopHost` / `WallpaperWindow` / `enumerate_monitors`), `linux/gnome-shell-extension/**`, `crates/desktop-host/Cargo.toml` (Linux table: `smithay-client-toolkit`, `wayland-client`).
- **Scope:** spec §5.1–5.2. `wl_output` → `MonitorInfo`, Wayland raw-window-handles, `wait_for_events` on the connection fd, the `ShellBackend` trait with runtime selection, the GNOME backend plus extension, hotplug. The layer-shell backend is left as a trait slot for whoever claims it.
- **Unit tests:** `wl_output` → `MonitorInfo` mapping (scale → `dpi_x = 96 × scale`), backend selection logic (globals list + `XDG_CURRENT_DESKTOP` → chosen backend), title/id encoding round-trip.
- **Acceptance:** `run-color`, `run-scene` (no-WE fixture) and `run-live2d` render behind windows on every monitor on GNOME 50; they survive unplug/replug and exit cleanly; nothing appears in Alt-Tab or the overview. Tested by you, with no Wallpaper Engine needed.

### Slice 3: Video + images
- **Entry gate:** 2b merged.
- **Files:** `crates/video/src/linux/**` (render-API player into the Wayland surface), `crates/video/src/lib.rs` (amber), plus the image/GIF path (decide in its spec whether this means a small wgpu image presenter or the video player).
- **Acceptance:** `run-video` plays the 1080p and 4K Pexels fixtures behind windows using hardware decode (`hwdec=vaapi` where available); stills and GIFs display; CPU/GPU usage recorded in `docs/linux/MANUAL_TESTS.md`.

### Slice 4: Worker plumbing
- **Files:** `crates/desktop-host/src/linux/process.rs` (green); Linux siblings of `signal_named_event`, `lower_process_*` (`setpriority`), `trim_*` (`malloc_trim`).
- **Acceptance:** zero-gap hotswap between two `run-wallpaper` workers on Linux (the `--ready-event` handshake works through the new mechanism), with a unit test for the handshake.

### Slice 5: Paths + Steam detection
- **Entry gate:** owner agrees to the amber/red edits in `we_shader.rs`, `config.rs`, `library.rs` (~10 `%LOCALAPPDATA%` sites).
- **Scope:** one shared helper for the app data/cache folders (XDG on Linux, unchanged on Windows), and Linux Steam roots (`~/.steam/steam`, `~/.local/share/Steam`, `~/.var/app/com.valvesoftware.Steam/.local/share/Steam`) fed into the existing `libraryfolders.vdf` parser.
- **Acceptance:** unit tests for XDG resolution and Linux Steam root discovery; shader cache persists across runs on Linux.

### Slice 6: Auto-pause
- **Entry gate:** 2b's extension channel exists.
- **Scope:** fullscreen/maximized-per-monitor and lock-screen signals from the extension → `PauseSignals`; battery from UPower (D-Bus).
- **Acceptance:** maximising a window pauses that monitor (0% GPU); locking the screen pauses all; unit tests on the signal → `PauseReason` mapping (reuses the shared `evaluate_pause_states`).

### Slice 7: Audio
- **Files:** `crates/audio/src/linux/{capture,mpris,other_audio}.rs` replacing the slice 1 placeholders.
- **Scope:** PipeWire monitor-stream capture into the existing `SpectrumAnalyzer`; MPRIS via D-Bus for `MediaMetadataSnapshot`; other-app playback detection.
- **Acceptance:** a web or test-shim spectrum moves with music; MPRIS metadata from a desktop player appears; unit tests on the MPRIS → snapshot mapping.

### Slice 8: UI
- **Entry gate:** slices 2b–5 merged.
- **Scope:** `frame-ui` on WebKitGTK; tray via StatusNotifierItem (works on Ubuntu through AppIndicator); single instance; global shortcuts via the xdg-desktop-portal GlobalShortcuts API (GNOME 48+); XDG autostart `.desktop`; self-updater disabled on Linux; the Discover sources' HTTP client ported off WinHTTP.
- **Acceptance:** the full manager workflow (library, apply to monitor, settings, tray) works on GNOME 50.

### Slice 9: Web wallpapers
- **Scope:** WebKitGTK in its own wallpaper surface behind the same backend trait; port the shim's pacing/pause behaviour.
- **Acceptance:** a CodePen/Shadertoy-style fixture page runs behind windows at the capped FPS and pauses with the monitor.

### Slice 10: Packaging + release
- **Scope:** `.deb` and AppImage bundling `frame-rust`, `frame-tools` and the GNOME extension (installed to `/usr/share/gnome-shell/extensions/` for the deb); a Linux job in `release.yml` (requires owner agreement, since it's a red-zone file).
- **Acceptance:** a clean Ubuntu 26.04 VM installs the `.deb`, enables the extension after re-login, and runs a video wallpaper from the UI.
