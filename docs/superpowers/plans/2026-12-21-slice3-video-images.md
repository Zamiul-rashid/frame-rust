# Slice 3 — Video and Image Wallpapers on Linux Implementation Plan

> **For agentic workers:** execute task-by-task with review after each. Steps use checkbox (`- [ ]`) syntax.

**Goal:** `frame-tools run-video` plays videos, GIFs and stills behind all windows on GNOME via libmpv's render API on an EGL Wayland surface.

**Architecture:** A per-player render thread owns an EGL context on the slice 2b wallpaper `wl_surface`. mpv renders into FBO 0 on its update callback. A new cross-platform `VideoPlayer::attach_to_window` delegates to the untouched Windows `attach_to_hwnd`. On Linux, `MediaWallpaperView` (frame-web) wraps frame-video for images.

**Tech Stack:** libmpv render API (dynamic, `libmpv.so.2`), `khronos-egl` (dynamic), `wayland-egl` / `wayland-sys` `egl`, raw-window-handle 0.6.

**Spec:** `docs/superpowers/specs/2026-12-21-slice3-video-images-design.md` (binding).

## Global Constraints

- Everything in the run's `global-constraints.md` (owner style, zones, no AI attribution, live session never touched, isolated-env rule, unique display names, PID-kill rule).
- Windows: `attach_to_hwnd` body and all D3D11 options byte-identical; Windows-target clippy green for video and web.
- frame-tools diff vs `upstream/main`: exactly the three `attach_to_hwnd` → `attach_to_window` call sites (spec V5), nothing else.
- Render-context rules: render only on the thread that owns the current EGL context; free the render context before `mpv_terminate_destroy`; no mpv API call from inside the update callback except signalling.
- Fixtures generated with mpv's encoder into `tests/fixtures/linux/media/` (gitignored), never committed or downloaded.

## Review Focus

1. **libmpv missing.** `run-video` exits 1 with `LibraryNotFound` listing the Linux sonames, with no panic. Pinned in Task 24 (headless run with `FRAME_MPV_DLL=/nonexistent` and an empty `LD_LIBRARY_PATH`).
2. **Shutdown while a frame is rendering, and Ctrl+C.** No hang, no EGL/mpv error lines. Pinned in Task 22 (drop ordering test with a stub GL, if factorable) and Task 24 (repeat start/stop 5× in the harness).
3. **Monitor unplug during playback.** The player for that window is dropped before its surface is retired (slice 2b contract). Pinned in Task 24 (two-monitor run, remove one).
4. **Paused wallpaper.** The frame stays visible (no black), and CPU drops. Pinned in Task 24 (pause screenshot plus CPU sample).
5. **No hardware decode available** (llvmpipe / VA-API missing). Falls back to software decode with a log line, still plays. Pinned in Task 24 (run with `LIBVA_DRIVER_NAME=nonexistent`).

---

### Task 22: EGL + mpv render-API player in frame-video

**Files:** Create `crates/video/src/linux/{mod.rs, egl.rs, render.rs}`. Modify `crates/video/src/mpv_ffi.rs` (render-API symbols as optional resolutions, plus the `mpv_render_param` constants and structs, written from the public `render.h` / `render_gl.h` docs), `crates/video/src/player.rs` (item-level cfg; Linux `VideoPlayer` variant fields), `crates/video/src/lib.rs`, `crates/video/Cargo.toml` (Linux target table: `khronos-egl` with dynamic loading, `wayland-sys` with `client`+`egl` or the `wayland-egl` crate, `raw-window-handle`).

**Interfaces (produces):**
- `VideoPlayer::attach_to_window<W: HasWindowHandle + HasDisplayHandle>(lib: &Arc<MpvLibrary>, window: &W, width: u32, height: u32, config: VideoPlayerConfig) -> Result<Self>` (all OSes). Windows: Win32 handle → `attach_to_hwnd(lib, hwnd, config)`; other handle kinds → `Err(VideoError::Unsupported(..))`. Linux: Wayland handles → EGL + render thread.
- Linux `attach_to_hwnd(..)` → `Err(VideoError::Unsupported("window-id video embedding"))`; add `VideoError::Unsupported(&'static str)` (all OSes) with the global message format.
- Every other public `VideoPlayer` method (`load_file`, `set_paused`, `set_muted`, `set_volume`, `set_scale_mode`, `drain_events`, `query_stats`) works on Linux with the same signatures.
- `pub fn resize(&self, width: u32, height: u32)` on all OSes (no-op on Windows; on Linux it resizes the `wl_egl_window` from the render thread).

- [ ] Step 1: tests: Linux `attach_to_hwnd` returns `Unsupported`; `VideoError::Unsupported("x").to_string() == "x is not supported on Linux yet"`; render-API symbol name list matches `["mpv_render_context_create", "mpv_render_context_set_update_callback", "mpv_render_context_update", "mpv_render_context_render", "mpv_render_context_free"]`.
- [ ] Steps 2–4: RED, implement, GREEN. `cargo test -p frame-video`, clippy Linux plus Windows-target, fmt.
- [ ] Step 5: generate the fixtures (spec V8) and run a scratch check in the isolated headless shell (a throwaway example outside the repo, or an `#[ignore]` test): open a slice 2b `DesktopHost`, `attach_to_window` on its window, play the 1080p fixture for 5 s, take a screenshot with the harness helper. Record the hwdec status from mpv's log.
- [ ] Step 6: commit `feat: play Linux video wallpapers through the libmpv render API on EGL`.

### Task 23: frame-tools call sites + Linux `MediaWallpaperView`

**Files:** Modify `crates/tools/src/main.rs` (exactly the three call sites at the lines using `VideoPlayer::attach_to_hwnd(&mpv_lib, win.hwnd_isize(), …)`), `crates/web/src/linux.rs` (real `MediaWallpaperView` built on frame-video; `WebWallpaperView` unchanged), `crates/web/Cargo.toml` (Linux-only dependency on frame-video).

**Interfaces:** `MediaWallpaperView::build_for_window(win, cfg) -> Result<Self>` loads libmpv (same search list), maps `object_fit` (`cover|contain|fill/stretch|none/center`) to `VideoScaleMode`, applies `muted`/`volume`/`speed`, and for image extensions sets `image-display-duration=inf` + `loop-file=inf`. `set_paused`, `set_muted`, `resize` delegate.

- [ ] Step 1: tests: the `object_fit` mapping table (pure fn); `is_image_media_path` routing unchanged.
- [ ] Steps 2–4: implement; `git diff upstream/main -- crates/tools` shows only the three call-site edits; frame-tools builds on both targets (Windows-target check of frame-tools is blocked by rquickjs, so rely on the read-through plus `cargo check -p frame-video -p frame-web --target x86_64-pc-windows-msvc`).
- [ ] Step 5: commit `feat: route Linux media wallpapers through libmpv and make video attach window-based`.

### Task 24: Headless end-to-end, performance notes, docs

**Files:** Modify `docs/linux/MANUAL_TESTS.md` (slice 3 section), `docs/linux/GNOME.md` (video/image usage, `libmpv2` runtime requirement), `AGENTS.md` §8 (runtime `libmpv2` already listed; confirm).

- [ ] Run with the slice 2b harness and record (screenshots viewed):
  1. `run-video tests/fixtures/linux/media/loop-1080p.mp4 --seconds 10` behind two normal windows.
  2. The same with the GIF, then the PNG (built-in/image path).
  3. Pause via the run's pause path (or `set_paused` through a short test hook) → the frame stays, CPU drops (numbers).
  4. Two monitors, remove one mid-playback → no crash.
  5. Start/stop 5× → no hang, no EGL/mpv error lines.
  6. `LIBVA_DRIVER_NAME=nonexistent` → software fallback logged, still plays.
  7. libmpv unavailable → exit 1, `LibraryNotFound`.
  8. CPU% for 1080p30 over 30 s with hwdec on and off.
- [ ] Commit `docs: record Linux video and image wallpaper results`.
