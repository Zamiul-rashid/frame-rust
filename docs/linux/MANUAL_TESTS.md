# Linux Manual Test Checklists

Some Linux behaviors cannot be reliably verified in headless CI or sandboxed agent sessions because they depend on a live GNOME Wayland session, physical monitors, GPU drivers, and external local media. This file is the Linux counterpart of [`docs/MANUAL_TESTS.md`](../MANUAL_TESTS.md).

Execute these commands from a normal terminal in the repository root and record Pass/Fail. Fill in the environment block first, once per run.

---

## Test Environment Metadata (Fill Per Run)
- **Ubuntu Version** (`lsb_release -d`): _Fill on run_ (slice 1 run: Ubuntu 26.04.1 LTS)
- **GNOME Shell** (`gnome-shell --version`): _Fill on run_ (slice 1 run: GNOME Shell 50.1)
- **Session type** (`echo $XDG_SESSION_TYPE`, expect `wayland`): _Fill on run_ (slice 1 run: wayland)
- **GPU(s) & Vulkan driver** (`vulkaninfo --summary`; note `deviceName`, `driverName`, `driverInfo`): _Fill on run_ (slice 1 run: Intel ADL GT2 / Mesa 26.2.4, NVIDIA RTX 3050 Ti Laptop / 595.112.07, llvmpipe; `render-scene` used the Intel GPU)
- **Monitor Topology** (count, resolutions, scale factors, arrangement): _Fill on run_ (slice 1 run: 3 monitors, HDMI-1 3840x2160, DP-1 2160x3840 portrait, eDP-1 3072x1920; none used by the headless commands)
- **libmpv version** (`dpkg -s libmpv2 | grep Version`; only needed from the video slice on): _Fill on run_ (slice 1 run: libmpv2 not installed, not needed)

### GNOME 46 test host
Ubuntu 26.04 (GNOME Shell 50) is the primary target and GNOME 46 is the floor. A second machine (Ubuntu 24.04, GNOME Shell 46.0, AMD Vega) is used for the GNOME 46 floor checks. Record which host each result came from.

---

## Build prerequisites

Ubuntu 26.04 (24.04 untested):

```bash
sudo apt install build-essential pkg-config libasound2-dev libwayland-dev libvulkan1 mesa-vulkan-drivers vulkan-tools
vulkaninfo --summary   # must list at least one device (a hardware GPU and/or llvmpipe)
```

`libwayland-dev` is required from slice 2 (the Wayland client).

Runtime, video slice only: `sudo apt install libmpv2`.

---

## Fixtures (Gitignored — Do Not Commit)

**Nothing under `tests/fixtures/` is ever committed.** The directory is gitignored (except `tests/fixtures/README.md`); keep it that way. No Wallpaper Engine assets may be copied into the repository or into these fixtures.

### Layout
```text
tests/fixtures/linux/
├── media/                                # slice 3, generated locally with mpv (see the slice 3 section)
│   ├── loop-1080p.mp4
│   ├── loop-4k.mp4
│   ├── anim.gif
│   └── still.png
├── live2d/<model>/<model>.model3.json   # plus the model's textures/motions
└── scene-nowe/
    ├── project.json
    └── scene.json                        # hand-written; no .tex files
```

### Where to get them
| Fixture | Source | Licence note |
| --- | --- | --- |
| `media/*` | Generated locally with mpv's encoder (`mpv av://lavfi:testsrc2=... --o=... --ovc=...`, commands in the slice 3 section) | Ours (synthetic test pattern); never downloaded or committed |
| `live2d/<model>/` | Live2D official sample models (Live2D Cubism SDK samples) | Free Material License — check its terms; this project uses the sample models locally only (never redistribute or commit) |
| `scene-nowe/` | Written by hand from the `frame-scene` parser tests (see the scene-nowe recipe below) | Ours; still not committed |

**Never use MoeWalls, MotionBGs or similar wallpaper-rip sites.** Those files are ripped from Wallpaper Engine / third-party works and are not licensed for this use.

---

## Slice 1: Core crates and headless `frame-tools` on Linux

### Commands to Run
```bash
# 0. Gate (fmt check, clippy -D warnings, tests)
cargo xtask ci

# 1. Render the hand-written no-WE scene off-screen (quad + particle fallback layers)
cargo run --release -p frame-tools -- render-scene tests/fixtures/linux/scene-nowe --out /tmp/frame-linux/nowe.png --time 2.0

# 2. Render a Live2D sample model off-screen
cargo run --release -p frame-tools -- render-live2d tests/fixtures/linux/live2d/<model>/<model>.model3.json --out /tmp/frame-linux/live2d.png

# 3. Convert .tex / .pkg content to PNG and audit formats (needs a local .tex or .pkg; skip and mark "not run" if you have none)
cargo run --release -p frame-tools -- tex-to-png <in.tex|folder|in.pkg> /tmp/tex-out

# 4. Desktop commands must fail cleanly on Linux (exit 1, "not supported on Linux yet", no panic)
cargo run -p frame-tools -- run-scene tests/fixtures/linux/scene-nowe; echo "exit=$?"
cargo run -p frame-tools -- probe-desktop; echo "exit=$?"
```

### scene-nowe recipe
The fixture is a loose directory (no `.pkg`, no `.tex`):
- `project.json`: `{ "title": ..., "type": "scene", "file": "scene.json" }`.
- `scene.json`: `general.clearcolor` `0.05 0.08 0.2`, 1920x1080 `orthogonalprojection`, and three objects: a `"shape": "quad"` object, a `"solid": true` 600x300 panel (`"color": "0.9 0.4 0.1"`), and a particle object pointing at `particles/glow.json`.
- `particles/glow.json`: a `boxrandom` emitter, `sprite` renderer, and a `material` whose texture (`particle/does_not_exist`) is absent, so the procedural `soft_radial_glow` fallback is used.
- A `"shape": "quad"` layer with no texture draws with the transparent fallback and is invisible; the `solid` panel is what makes a coloured block show up.

### Slice 1 results
Run on 2026-12-21, Ubuntu 26.04 host (see the environment block above). GNOME 46 host: not run.

| Check | Result | Notes |
| --- | --- | --- |
| `cargo xtask ci` passes on Linux | Pass | fmt, `clippy --workspace --all-targets -- -D warnings` and `test --workspace` all pass, exit 0 |
| `git diff upstream/main --stat -- crates/tools` is empty | Pass | zero-line diff |
| `render-scene`: PNG shows the solid panel and glowing particles over the clear colour; log reports 0 skipped layers | Pass | `/tmp/frame-linux/nowe.png` is 1920x1080: dark navy background, about 200 soft white and orange glowing dots spread over a roughly 1200x600 area in the centre, and the orange 600x300 `solid` panel at the centre with the dots drawn on top. Log: `rendered=3, skipped=0, particles loaded=1`. The textureless `"shape": "quad"` layer is loaded but renders nothing by existing design (transparent fallback texture), so it is not visible in the PNG. |
| `render-live2d` renders the model with correct alpha and masks | Not run | fixture not available (the sample model needs a licence accepted on live2d.com) |
| `tex-to-png` converts a sample and reports formats | Not run | no local `.tex` or `.pkg` available |
| `run-scene` exits 1 with the `Unsupported` message, no panic | Pass | `Error: desktop host is not supported on Linux yet`, exit=1 |
| `probe-desktop` exits 1 with the `Unsupported` message, no panic | Pass | `Error: monitor enumeration is not supported on Linux yet`, exit=1 |
| Results recorded from the GNOME 46 host as well | Not run | second host not used |

---

## Slice 2b: GNOME wallpaper host (isolated headless harness)

All of this runs in a throw-away headless GNOME Shell with its own session bus, runtime directory and Wayland display, so a live desktop session is never touched. The harness is `linux/scripts/headless-gnome.sh` (see its header); the test-only helper extension in `linux/scripts/test-helper-extension/` provides screenshots, the window list, monitor layout changes and extension toggles. **The helper uses GNOME's unsafe mode and is never shipped or installed anywhere else.**

### Safety rules
- Use a **unique NAME per run**; it selects the state directory (`$ROOT/headless-NAME`) and the display `frame-NAME-0`. `ROOT` is `$FRAME_HEADLESS_ROOT` if set, else `$XDG_RUNTIME_DIR/frame-headless`, else a fresh `mktemp -d`; the script creates it with mode 700 and refuses a root that is a symlink or is not owned by you with mode 700 (the test shell executes the extensions and mode files inside it, so it must not be writable by others). Never point it at `/tmp` itself or a shared directory.
- Run every command that can open a Wayland or session-bus connection through `headless-gnome.sh run NAME -- CMD...` (it sets `WAYLAND_DISPLAY`, `XDG_RUNTIME_DIR` and `DBUS_SESSION_BUS_ADDRESS` explicitly). Use `env -u WAYLAND_DISPLAY -u DISPLAY` for commands that need no compositor.
- `stop` kills only the recorded session PID (after checking that its command line names the display) and the processes whose environment carries that run's private `XDG_RUNTIME_DIR`. Never kill by name.

### Commands
```bash
H=linux/scripts/headless-gnome.sh
ROOT=${FRAME_HEADLESS_ROOT:-$XDG_RUNTIME_DIR/frame-headless}   # the harness default; override with FRAME_HEADLESS_ROOT
env -u WAYLAND_DISPLAY -u DISPLAY $H start a                       # 1 monitor 1920x1080, real extension + helper
$H run a -- target/debug/frame-tools run-color --seconds 8
$H helper a TabList                                                # JSON: windows, Alt-Tab list, running apps, monitors
$H helper a Screenshot "'$ROOT/headless-a/shots/x.png'"
$H helper a SetLayout "'only:Meta-0'"                              # also 'all' and 'scale:1.5'
$H helper a SetExtensionEnabled "'frame-rust@zamiul-rashid.github.io'" false
$H stop a
# 2 monitors:  start b --monitor 1920x1080 --monitor 1280x720      # no extension: start d --no-extension
```
The helper methods take `gdbus` syntax, so strings need the inner single quotes shown above.

### Slice 2b results
Run on 2026-12-21 on the Ubuntu 26.04 host (GNOME Shell 50.1, Intel ADL GT2 Mesa 26.2.4) in virtual monitors; GNOME 46 on the Ubuntu 24.04 host. Screenshots were viewed; they stay under `/tmp/frame-linux/t20root/` (not committed; this run used `FRAME_HEADLESS_ROOT=/tmp/frame-linux/t20root`, a private directory created for it, before the default moved to `$XDG_RUNTIME_DIR/frame-headless`).

| # | Check | Result | Evidence |
| --- | --- | --- | --- |
| 1 | `run-color`, 1 monitor, two normal windows | Pass | wallpaper (animated gradient) full-screen behind both windows and under the panel: `/tmp/frame-linux/t20root/headless-t20a/shots/t1-color-windows.png`. `TabList`: wallpaper type `1` (DESKTOP), `skip_taskbar` true, rect 0,0,1920,1080; Alt-Tab list `[normal-B, normal-A]`, 2 running apps (the wallpaper is in neither). The `Surface acquire error: Timeout` lines seen in this run (before the host fix) are explained, and gone, in the section below. |
| 2 | `run-scene tests/fixtures/linux/scene-nowe --seconds 8` | Pass | scene with particles full-screen behind a normal window: `.../t2-scene-windows.png`; `rendered_frames=420` in 14.07 s (30 FPS), 0 render warnings. |
| 3 | 2 monitors (1920x1080 + 1280x720); remove monitor 2; re-add it | Pass | both monitors covered (`/tmp/frame-linux/t20root/headless-t20b/shots/t3-two-monitors.png`, white area is outside the 1280x720 monitor). After `SetLayout only:Meta-0` the worker kept running, the second window was dropped, no panic (`t3-monitor2-removed.png`); after `SetLayout all` the window was re-created and adopted (rect 1920,0,1280,720). |
| 4 | Scale 1.5 | Pass | one 1920x1080 monitor at scale 1.5 = 1280x720 logical. `WAYLAND_DEBUG` of the worker: `wp_fractional_scale_v1.preferred_scale(180)`, `xdg_toplevel.configure(1280, 720)`, `wp_viewport.set_destination(1280, 720)` and the Vulkan swapchain buffers `zwp_linux_buffer_params_v1.create_immed(..., 1920, 1080, ...)`. |
| 5 | Extension not enabled | Pass | worker prints `Error: frame-rust GNOME Shell extension is not installed or not enabled: see docs/linux/GNOME.md`, exit status 1; `WAYLAND_DEBUG` shows 0 `get_toplevel`/`get_xdg_surface` requests and the helper's window list is empty. |
| 6 | Disable then enable the extension while the worker runs | Pass | `run-scene` kept rendering (`rendered_frames=900` in 30.05 s). Disabled: window released (type `0`, 1920x1048, in the tab list). Re-enabled: type `1`, 1920x1080, hidden again, without restarting the worker (the worker re-registers on its own, see `docs/linux/GNOME.md`). `run-color` shows the same re-adoption. Screenshots `t6-disabled.png`, `t6-reenabled.png`. |
| 7 | GNOME 46 (server0, Ubuntu 24.04, shell 46.0) | Pass with the known strip | extension only + python GTK client with the app id and title (it registers like the worker): adopted through the fallback, parent `Meta_BackgroundGroup`, `skip_taskbar` true, all workspaces, tab list empty, 0 running apps. Window height **1048** on a 1080p monitor: a 32 px strip of the default background is visible at the bottom (the screenshot was copied to `/tmp/frame-linux/t20root/t7-46.png`). The Python stand-in does not re-register after an extension restart, so it stayed a normal window then; the real worker re-registers. server0 was cleaned up. |

### `Surface acquire error: Timeout` from `run-color` (found; fixed by 19ab7a6)
Before the fix, `run-color` printed `Render warning on Meta-0: Surface acquire error: Timeout` about once per second and only managed about 2-6 frame ticks per second (28 ticks in 15.4 s, 401 in 70.8 s). This is **not** tied to the window state:

| Phase (one shell, one `run-color` run) | Seconds | Timeouts |
| --- | --- | --- |
| visible, no other windows | 12.0 | 7 |
| visible, two normal windows open | 6.0 / 10.6 / 16.2 | 4 / 9 / 16 |
| fully covered by a fullscreen normal window | 11.8 | 11 |
| fullscreen window removed | 7.7 | 7 |
| adopted (DESKTOP type) | 10.0 | 10 |
| same window forced to NORMAL type through Eval | 12.0 | 12 |
| DESKTOP type again | 12.0 | 12 |

The warnings are 1.02 s apart (one blocked `vkAcquireNextImageKHR`, the swapchain timeout) in every phase, including while visible and when the extension is not involved. `run-scene` on the same shell, same host code and same extension has **0** timeouts and runs at 30 FPS (`rendered_frames=420`/14 s and `900`/30 s).

Diagnosis (verified by an experiment on a throw-away copy of HEAD, not committed): `crates/desktop-host/src/linux/host.rs::wait_for_events` polls the shared Wayland socket and then calls `prepare_read()`/`read()` on it while the Vulkan WSI (Mesa) threads read the same `wl_display` and wait for presentation feedback and buffer release on their own queues. Replacing that wait with a plain `std::thread::sleep(timeout)` made the timeouts disappear (0 in 15 s) and the loop ran at 30 FPS (458 ticks in 15.07 s). The fix (19ab7a6) never blocks on the shared socket: `wait_for_events` sleeps in 8 ms slices and, after each, only does a non-blocking read, and `wait_configured` blocks in `poll` without holding the read guard. `run-scene` did not show the problem in any run (its loop differs; not investigated further). Wayland frame callbacks also stop while a window is fully covered (seen in the spike), which is expected and unrelated to these timeouts.

---

## Slice 3: video and image wallpapers (libmpv render API on EGL)

Host: this machine (Ubuntu 26.04, GNOME Shell 50.1, mpv 0.41 / libmpv client API 2.5, Intel ADL GT2 + NVIDIA RTX 3050 Ti, driver 595.112.07). Everything ran in an isolated headless shell (`--virtual-monitor 1920x1080 --virtual-monitor 1280x720`, private D-Bus, the real extension plus the test-only screenshot helper), every client command with `WAYLAND_DISPLAY`, `XDG_RUNTIME_DIR` and the private bus address set explicitly. Fixtures are generated locally and never committed (`tests/fixtures/linux/media/`):

```bash
mpv --no-config av://lavfi:testsrc2=size=1920x1080:rate=30:duration=10 --o=loop-1080p.mp4 --ovc=libx264
mpv --no-config av://lavfi:testsrc2=size=3840x2160:rate=30:duration=6 --o=loop-4k.mp4 --ovc=libx264 --ovcopts=preset=veryfast
mpv --no-config av://lavfi:testsrc2=size=480x270:rate=10:duration=3 --o=anim.gif --ovc=gif --of=gif
mpv --no-config av://lavfi:testsrc2=size=1920x1080:rate=1:duration=1 --frames=1 --o=still.png --ovc=png --of=image2
```

Run: `frame-tools run-video tests/fixtures/linux/media/loop-1080p.mp4 --seconds 10` (add `--monitor Meta-0` for one monitor, `--backend software` for software decode).

### Slice 3 results

| # | Check | Result | Evidence |
| --- | --- | --- | --- |
| 1 | `loop-1080p.mp4`, 10 s, two normal GTK windows open, 2 monitors | Pass | Screenshot: the test pattern fills both monitors under the panel and behind both normal windows; each monitor reports `vo=libmpv hwdec=nvdec-copy fps=30.1`; "Stopped video wallpaper cleanly", exit 0. |
| 2 | GIF and PNG (built-in image path, 2 monitors) | Pass | GIF animates (upscaled 480x270 fills the screen), PNG shows the pattern; both "Stopped built-in media wallpaper cleanly". GIF and PNG decode in software (`hwdec-current = no`, no hardware codec for them). |
| 3 | Pause (`set_paused`) | Pass | frame-tools has no runtime pause hook on Linux yet (pause states are always Active until slice 6), so a scratch `#[ignore]` test called `set_paused` through the real host. Two screenshots 10 s apart while paused are pixel-identical in the video area and not black (the last frame stays); the playing screenshot differs; after resume the frame changes again. CPU of the process (1080p30, one monitor, nvdec-copy): **10.7 % playing, 0.6 % paused** (one core = 100 %, 10 s windows). The GPU still renders nothing new while paused. |
| 4 | Remove a monitor mid-playback (ApplyMonitorsConfig to Meta-0 only, 5 s in) | Pass | The run kept going, finished "cleanly", exit 0, 0 error/panic lines in the full `RUST_LOG=debug` log; the screenshot afterwards shows the single 1920x1080 monitor still playing. The host keeps the removed monitor's window alive until the next poll, so the player is dropped first. |
| 5 | Start/stop 5x (`--seconds 2`, 2 monitors) | Pass | 5/5 exit 0, 2.55-2.76 s wall time each, 0 lines matching `error\|panick\|abort\|egl\|segfault\|fail`. Ctrl+C (SIGINT) also stops cleanly ("Stopped video wallpaper cleanly after 4.33s"). |
| 6 | Software fallback | Pass with caveats | NVDEC hidden (bind-mounting `/dev/null` over `libnvcuvid`/`libcuda` in a private mount namespace) with and without `LIBVA_DRIVER_NAME=nonexistent`: `hwdec=no`, 30.07 fps, screenshot shows the pattern. `LIBVA_DRIVER_NAME=nonexistent` alone changes nothing on this machine: the NVIDIA GPU is picked first (`nvdec-copy`), VA-API is never tried. `--backend software` also gives `hwdec=no`. mpv's own log is not surfaced; the `hwdec=...` line printed 1.2 s after start is the record. |
| 7 | libmpv unavailable | Pass | With the library hidden (private mount namespace, `FRAME_MPV_DLL=/nonexistent`): exit 1, `Error: Media playback error: Could not load LGPL libmpv DLL ...` listing the searched paths including `libmpv.so.2` and `libmpv.so`, no panic. `run-video` falls back to the built-in media path when libmpv cannot be loaded and that path reports the error. The text still talks about `.dll` files (shared Windows wording, not changed). |
| 8 | CPU for 1080p30 over 30 s (`/proc/<pid>/stat` utime+stime) | Done | see below |

CPU (percent of one core, whole `frame-tools` process incl. mpv threads, 30 s window):

| Case | One monitor (`--monitor Meta-0`) | Two monitors (1080p + a 720p monitor, one player each) |
| --- | --- | --- |
| hwdec on (`auto-safe`, picked `nvdec-copy` on the NVIDIA GPU) | 10.6 % | 23.1 % |
| hwdec off (`--backend software`, `hwdec=no`) | 20.3 % | 42.0 % |

Other decoders: `nvdec-copy` for the 1080p and 4K MP4 (4K: 30.0 fps). Intel VA-API was **not** tested: `vainfo` and the Intel VA driver (`iHD`) are not installed here (only `radeonsi`), and forcing Mesa's EGL vendor made `eglGetPlatformDisplay(wayland)` fail ("One or more argument values are invalid", reported cleanly as `Video render backend error`), so the Mesa path was not usable in this headless setup.

The wallpaper keeps decoding and rendering while it is hidden (for example in the overview or covered by windows): pause/occlusion handling arrives in slice 6.

**Fix and result.** `wait_for_events` now flushes, then sleeps in slices of at most 8 ms and does only a non-blocking read after each slice (returning early once events are queued), so it never polls or blocks on the shared socket. Re-run in the harness after the change: `run-color --seconds 15` on two monitors printed **0** `Surface acquire error` lines and ran 456 frame ticks in 15.08 s (30 FPS); `run-scene --seconds 15` rendered 450 frames in 15.03 s with 0 warnings; a 25 s `run-color` while monitor 2 was removed and re-added (`SetLayout only:Meta-0`, then `all`) detected both changes (one window, then two again, both adopted), 0 timeouts, 0 panics, 760 ticks.

**Result after the fix (19ab7a6):** `run-color` runs at 30 FPS with 0 `Surface acquire error: Timeout` lines, and the EGL video path (slice 3) showed no stall in any run. Cost: about 125 idle wakeups per second from the 8 ms slices (a power note for an always-on worker, listed in the known limits of `GNOME.md`).

### Final fix wave (headless runs after the review)

Same isolated harness (`linux/scripts/headless-gnome.sh`), GNOME 50.1, every client command through `headless-gnome.sh run` (explicit `WAYLAND_DISPLAY`, `XDG_RUNTIME_DIR`, private bus, `WAYLAND_SOCKET` unset).

| Check | Result | Evidence |
| --- | --- | --- |
| Slice 3 row 6 caveats | Noted | VA-API (the common Intel/AMD path) never ran on this machine: NVDEC wins, there is no `iHD` driver, and forcing Mesa's EGL failed at `eglGetPlatformDisplay`. The software fallback was exercised by hiding NVDEC, not by a failing VA-API driver, and there is no fallback log line: the `hwdec=...` value in the stats line is the record. |
| Video follows window size changes | Pass | Started at scale 1.0, `SetLayout scale:1.5` while `run-video` played: `preferred_scale(180)`, `set_destination(1280, 720)`, picture correct at 1.5 (the physical buffer stays 1920x1080 at fractional scale), back to `all` restores 1920x1080, exit clean. A forced window resize (`move_resize_frame` to 1600x900 through Eval) made the host report the window in `topology_diff.updated`, `run-video` called `resize`, and the EGL buffers were recreated at 1600x900 (`create_immed(..., 1600, 900, ...)` in `WAYLAND_DEBUG`). |
| Focus after the last window is minimized | Pass | Before the fix (HEAD of the extension): minimizing the only normal window bounced straight back (`minimized` false after 3 s). After: `minimized` true, nothing focused, 3 s later. |
| Switching to an empty workspace | Pass | After: workspace index stays 1, nothing focused. |
| Compositor closes the wallpaper toplevel (2b Review Focus 5) | Pass | Eval `w.delete()` on the wallpaper window 5 s in: `run-video` and `run-color` both exit 0 after about 5.3 s with "Stopped ... cleanly" (the host reports `quit_requested`). |
| Pause CPU test, committed | Pass | `cargo test -p frame-video paused_player_uses_little_cpu -- --ignored` (see its doc comment): 8.2 % playing, 1.0 % paused. |
| D-Bus mock tests, committed | Pass | `dbus-run-session -- linux/scripts/run-dbus-tests.sh`: no service, Version 1 (cursor reports, drop 0.7 ms), refused `Register()`, Version 2 all `ok`. |
| Missing libmpv wording | Pass | Linux message names `libmpv.so.2`, suggests `sudo apt install libmpv2`, lists only non-`.dll` locations. |
