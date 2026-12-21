# Linux port: handover

Status as of **2026-12-21**. Read this first, then `AGENTS.md`.

## 1. Where things stand

| Stage | What | Status |
|---|---|---|
| 0 | Rules (`AGENTS.md`), Linux design spec, roadmap plan, Wallpaper Engine–free test fixtures | ✅ |
| 1 | Whole workspace builds and passes `cargo xtask ci` on Linux; Linux CI job | ✅ |
| 2a | GNOME spike: can an extension pin our window behind everything? (yes) | ✅ |
| 2b | Real Wayland desktop host + GNOME Shell extension | ✅ (headless-verified) |
| 3 | Video, GIF and image wallpapers via libmpv on EGL | ✅ (headless-verified) |
| 4 | Worker plumbing (hotswap signal, process priority, memory trim) | ⏳ next |
| 5 | XDG paths + Linux Steam/WE detection | ⏳ (touches red-zone files, so ask the owner first) |
| 6 | Auto-pause (fullscreen, lock, battery) via the extension's D-Bus | ⏳ |
| 7 | Audio (PipeWire capture, MPRIS) | ⏳ |
| 8 | `frame-ui` on Linux | ⏳ (largest remaining piece) |
| 9 | Web wallpapers (WebKitGTK) | ⏳ |
| 10 | Packaging (`.deb` / AppImage) | ⏳ |

**What works today (Ubuntu 26.04, GNOME 50 Wayland):** `frame-tools run-scene | run-color | run-live2d | run-video <file>` draws a live wallpaper behind all windows, on every monitor:
- survives monitor hotplug;
- renders at physical resolution under fractional scaling;
- is hidden from Alt-Tab, the overview and the dash;
- re-adopts its windows if the extension restarts;
- exits cleanly if the extension is missing.

Video plays at 30 fps with hardware decode (NVDEC tested). GNOME 46 works through a fallback with a 32 px strip at the bottom.

**Not verified yet:**
- the user's live session (everything was tested in isolated headless shells);
- real Ubuntu desktop icons and dock (DING, Ubuntu Dock);
- Intel VA-API;
- NVIDIA as the primary GPU on real KMS;
- GNOME 47–49.

## 2. Branch and commits

- Repo: fork `Zamiul-rashid/frame-rust`, branch **`linux`** (local only, **not pushed**). Upstream: `aliumutidiz/frame-rust`; base = `upstream/main` (`2367a03`).
- 50 commits on `linux`. Every commit uses the owner's prefixes (`feat:`/`fix:`/`docs:`/`ci:`/`test:`), with **no Claude/AI attribution** (user rule; keep it that way).
- `AGENTS.md` and `docs/superpowers/**` are fork-only and never go upstream (upstream ignores `/AGENTS.md`).
- Upstream PR order when the time comes. Each PR comes from its own `linux-<slice>` branch cut from `upstream/main`, as a draft, with an "amber files" list.
  1. `fix: allow needless_range_loop Clippy lints flagged by Rust 1.97` (`5cbb672`): standalone, also fixes upstream CI on current stable.
  2. `fix: reject drive-letter .pkg entry paths on every OS` (`7401282`): standalone.
  3. Slice 1 core build (squash `98a9100` into `b2f72f3`; keep `401ae8b` in this PR).
  4. Slice 2b, then slice 3.

## 3. Build and test

```bash
sudo apt install build-essential pkg-config libasound2-dev libvulkan1 mesa-vulkan-drivers \
                 vulkan-tools libwayland-dev fonts-dejavu-core libmpv2
env -u WAYLAND_DISPLAY -u DISPLAY cargo xtask ci
```

- **Known flake:** `frame-render` GPU tests segfault in about 3 of 10 parallel runs on multi-GPU machines (Intel + NVIDIA). It never happens with `RUST_TEST_THREADS=1`. Local lavapipe (Mesa 26.2) has not crashed in 60 runs, but the GitHub runner's older lavapipe crashed once in two CI runs, so the Linux CI job runs `frame-render` tests with `--test-threads=1`. It predates the port, and fixing it means touching the owner's tests, so raise it with the owner.
- **Windows check without Windows:** `cargo clippy -p <crate> --all-targets --target x86_64-pc-windows-msvc -- -D warnings` works for pkg, scene, audio, video, web, desktop-host and ui. render, script and tools can't be checked this way because rquickjs needs `lib.exe`, so real Windows CI on the fork is required before any upstream PR.
- **Live GNOME testing without risking your session:** `linux/scripts/headless-gnome.sh start NAME [--monitor 1920x1080]...`, then `run NAME -- <cmd>`, then `stop NAME`. It runs a private headless gnome-shell with the real extension plus a test-only helper extension (screenshots, tab list, monitor config). Read the script header first.
- D-Bus unit tests that need a service: `linux/scripts/run-dbus-tests.sh` (uses `dbus-mock-extension.py`).
- Fixtures (gitignored): `tests/fixtures/linux/scene-nowe/` (particle + solid-panel scene, no WE assets), `tests/fixtures/linux/media/` (generated with mpv's encoder, see `docs/linux/MANUAL_TESTS.md`).
- Results of every live check: `docs/linux/MANUAL_TESTS.md`. End-user install guide: `docs/linux/GNOME.md`.

## 4. Architecture in one page

- **Pattern:** every platform crate exports the same names on Linux as on Windows. Linux code lives in `src/linux/` behind `cfg`. Unsupported features return "`<feature>` is not supported on Linux yet". `frame-tools` is unchanged apart from **4 call sites** (3× `attach_to_window`, 1× `resize`), which are pending owner sign-off.
- **`crates/desktop-host/src/linux/`:**
  - `wayland.rs`: sctk state and an event wait that never starves Mesa's WSI.
  - `monitor.rs`: `wl_output` → `MonitorInfo`, fractional-scale math.
  - `window.rs`: one xdg toplevel per monitor, app id `io.github.frame_rust.Wallpaper`, title `frame-rust-wallpaper@<connector>`. Never commit a Vulkan-owned surface.
  - `backend.rs`: GNOME vs layer-shell selection. Layer-shell is a slot for whoever takes it.
  - `gnome.rs`: zbus client (presence, `Register()`, cursor, re-register on extension restart).
  - `host.rs`: `DesktopHost`. Removed windows stay alive until the next poll.
- **GNOME extension** `linux/gnome-shell-extension/frame-rust@zamiul-rashid.github.io/`:
  - Adopts only windows whose PID called `Register()`.
  - GNOME 50: `set_type(DESKTOP)` + `stick` + monitor rect + foreign-only `lower()`.
  - GNOME 46: reparent into the background group with `InjectionManager` patches.
  - D-Bus `io.github.frame_rust.Wallpaper1`: `Version`=1, `Register`, `GetMonitors`, unicast `CursorMoved`/`MonitorsChanged`. Nothing is sent while the screen is locked.
- **`crates/video/src/linux/`:** libmpv render API (OpenGL) on an EGL `wl_egl_window`, with one render thread per player and a refcounted EGL display. The render thread is always joined before the mpv core is destroyed. **The window must outlive the player.** On Linux, `frame-web`'s `MediaWallpaperView` uses this for images and GIFs.
- **Design docs:**
  - `docs/superpowers/specs/2026-12-20-linux-support-design.md` (overall);
  - `2026-12-21-gnome-backend-findings.md` (spike facts);
  - `2026-12-21-slice2b-gnome-host-design.md`;
  - `2026-12-21-slice3-video-images-design.md`.
  - Plans are in `docs/superpowers/plans/`.

## 5. Rules that bite (full list in `AGENTS.md`)

1. **Never touch the live GNOME session from automation.** Every compositor command sets `WAYLAND_DISPLAY`, `XDG_RUNTIME_DIR` and the bus explicitly, or goes through the harness. Non-compositor commands start with `env -u WAYLAND_DISPLAY -u DISPLAY`. Use a unique display name per run, and kill only PIDs you started whose cmdline names your display. (Two early incidents: two test runs briefly reached the live session; nothing visible happened, and these rules come from that.)
2. Edit zones: green `src/linux/**`, `linux/**`, `docs/linux/**`; amber = mechanical `cfg`/`Cargo.toml`/verbatim moves; red = the owner's Windows code, renderer and parsers. Ask before touching red.
3. Clean-room: no code from GPL projects (linux-wallpaperengine, Hanabi, Komorebi). No WE assets in git.
4. No AI attribution in commits. Don't push or open PRs without the user's OK.

## 6. Open questions for the owner (post in the issue)

1. Licence for the extension directory (MIT proposed) and whether to submit to extensions.gnome.org (it needs an `unlock-dialog` justification).
2. Sign-off on the ruled amber exceptions in `AGENTS.md` §3, especially the 4 frame-tools call sites and the shared-type moves.
3. Is GNOME 46 a hard requirement, given the 32 px strip? Or should the floor be the first version with `Meta.Window.set_type` (47–49 untested)?
4. Should desktop clicks reach the wallpaper (it currently swallows GNOME's desktop right-click menu)? Is the wallpaper disappearing in the overview acceptable?
5. The GPU test flake (above), and the `%LOCALAPPDATA%` changes needed in red-zone files for stage 5.

## 7. Known limits and follow-ups

- GPU keeps rendering while the wallpaper is fully covered (EGL swap interval 0; Vulkan path paced by tools). Stage 6 pause hints fix this.
- Host: hotplug can block `poll_events` for up to 5 s; idle loop wakes about 125 times per second; a dead video render thread isn't surfaced to callers.
- Extension: `lower()` could fight a desktop-icons extension (needs a real DING test); Register is spoofing protection, not a security boundary (same-user processes can register); Flatpak workers unsupported.
- `docs/linux/MANUAL_TESTS.md` slice 3 row 7 still mentions `.dll` wording (stale).
- New deps without `default-features = false`; some FFI types are `pub` (cleanup candidates).

## 8. Suggested next steps

1. **User live test on their own session:** follow `docs/linux/GNOME.md` (pack + install the extension, log out and in, enable, run `frame-tools run-scene tests/fixtures/linux/scene-nowe`). Check against real DING and Ubuntu Dock.
2. Push `linux` to the fork and open a PR `linux` → fork `main`, so both CI jobs run (Windows for the first time).
3. Post the owner questions; start upstream PRs in the order in §2.
4. Stage 4 (worker plumbing): write its spec and plan, then execute the same way. Specs come from the roadmap in `docs/superpowers/specs/2026-12-20-linux-support-design.md` §6.
