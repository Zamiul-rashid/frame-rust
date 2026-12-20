# Slice 3 — Video and image wallpapers on Linux — design

- **Date:** 2026-12-21 · **Branch:** `linux` · **Rules:** `AGENTS.md` · **Depends on:** slice 2b (Linux `DesktopHost`/`WallpaperWindow` + GNOME extension)
- **Outcome:** `frame-tools run-video <file>` plays MP4/WebM/GIF/still images behind all windows on GNOME (via the slice 2b host), hardware-decoded where the driver allows, and pauses/mutes like Windows.

## 1. Decisions

| # | Decision | Why |
|---|---|---|
| V1 | Linux playback uses **libmpv's render API** (`mpv_render_context_create`, `MPV_RENDER_API_TYPE_OPENGL`) drawing into the wallpaper's `wl_surface` through **EGL** (`wl_egl_window` + `eglCreateWindowSurface`). | Wayland has no `wid` embedding. EGL owns that surface outright (no Vulkan on video windows), so the slice 2b commit rule doesn't apply here. |
| V2 | One render thread per player owns the EGL context: it waits on mpv's update callback (condvar), calls `mpv_render_context_render` to FBO 0, then `eglSwapBuffers` with swap interval 1 (frame callbacks throttle it; it blocks while occluded, which saves power). Shutdown: flag + wake + join; free the render context **before** `mpv_terminate_destroy`. | mpv render-API rules; power. |
| V3 | Pass `MPV_RENDER_PARAM_WL_DISPLAY` and set `hwdec=auto-safe` (VA-API/NVDEC interop via EGL). `vo=libmpv`. The Windows-only `MpvRenderBackend` variants are ignored on Linux (documented). | Zero-copy-ish decode where available. |
| V4 | **New cross-platform API** in frame-video: `VideoPlayer::attach_to_window<W: HasWindowHandle + HasDisplayHandle>(lib: &Arc<MpvLibrary>, window: &W, width: u32, height: u32, config: VideoPlayerConfig) -> Result<Self>`. On Windows it extracts the HWND from `Win32WindowHandle` and delegates to the unchanged `attach_to_hwnd`; on Linux it uses the Wayland handles (V1). Linux `attach_to_hwnd` → `Err(Unsupported("window-id video embedding"))`. | One portable entry point; Windows path untouched. |
| V5 | **frame-tools exception (ruled):** the three `VideoPlayer::attach_to_hwnd(&mpv_lib, win.hwnd_isize(), cfg)` call sites in `crates/tools/src/main.rs` change to `attach_to_window(&mpv_lib, win, w, h, cfg)` using `win.monitor().bounds` size. This is the only frame-tools change: no `cfg`, same behaviour on Windows. | The owner banned scattered `cfg`s, not API calls; a raw-pointer-through-`isize` hack would be worse. |
| V6 | **Images/GIF and the built-in media path:** on Linux, `frame_web::MediaWallpaperView` is implemented with frame-video (mpv) instead of WebView2 (`linux.rs` in frame-web gains a real `MediaWallpaperView`; `WebWallpaperView` stays `Unsupported`). mpv settings for stills: `image-display-duration=inf`, `loop-file=inf`; GIFs loop. `object_fit` maps onto the existing `VideoScaleMode`/`MpvScalingOptions`. frame-web gets a Linux-only dependency on frame-video. | frame-tools routes images to `MediaWallpaperView`; this keeps it unchanged for images. |
| V7 | `libmpv.so.2` is loaded at runtime (slice 1 search list); missing → the existing `LibraryNotFound` error. EGL/wayland-egl are loaded via `khronos-egl` (dynamic) and `wayland-egl`/`wayland-sys` (`egl` feature); no new build-time C libraries are required on CI (CI still compiles and unit-tests only). | Same dynamic-loading policy as Windows. |
| V8 | Fixtures are generated locally with mpv's encoder (`mpv av://lavfi:testsrc2=… --o=…`), never downloaded or committed: 1080p MP4 loop, 4K MP4, animated GIF, PNG still. | No WE/third-party media needed. |

## 2. Structure

- `crates/video/src/linux/{mod.rs, egl.rs, render.rs}`: EGL setup on a Wayland surface; mpv render-context lifecycle and the render thread; Linux `VideoPlayer` internals. `crates/video/src/player.rs` (amber): `attach_to_window` added; the Windows body of `attach_to_hwnd` untouched; Linux paths cfg-gated item by item. `mpv_ffi.rs` (amber): add the render-API symbols (`mpv_render_context_create/render/set_update_callback/update/free`) as optional symbols resolved at load (absent → `Unsupported` on Linux only).
- `crates/web/src/linux.rs`: real `MediaWallpaperView` (wraps a `frame_video::VideoPlayer`, implements `set_paused`, `set_muted`, `resize`, same signatures).
- `crates/tools/src/main.rs`: exactly the three call sites from V5.

## 3. Testing

- **Unit:** the object_fit → scale-mode mapping; render-API symbol table names; `attach_to_hwnd` Linux → `Unsupported`; the shutdown ordering helper (pure state machine, if factored).
- **Headless e2e** (slice 2b harness): `run-video` on the 1080p fixture (screenshot shows a test pattern behind two normal windows; worker log shows `hwdec` in use or the software fallback); the GIF and the PNG via the image path; pause (`set_paused`) leaves the frame frozen; two monitors; a missing libmpv gives a clean error.
- **Performance note:** record CPU% for 1080p30 over 30 s (`pidstat` or `/proc`) with hwdec on/off in `docs/linux/MANUAL_TESTS.md`.

## 4. Acceptance

- [ ] `cargo xtask ci` green on Linux; Windows-target clippy green for video, web; Windows `attach_to_hwnd` byte-identical.
- [ ] frame-tools diff vs `upstream/main` is exactly the V5 call sites.
- [ ] Headless screenshots: video, GIF and still behind windows; pause works; clean shutdown (no mpv/EGL errors in the log).
