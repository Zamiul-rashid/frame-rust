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
sudo apt install build-essential pkg-config libasound2-dev libvulkan1 mesa-vulkan-drivers vulkan-tools
vulkaninfo --summary   # must list at least one device (a hardware GPU and/or llvmpipe)
```

Needed from slice 2: `libwayland-dev`.

Runtime, video slice only: `sudo apt install libmpv2`.

---

## Fixtures (Gitignored — Do Not Commit)

**Nothing under `tests/fixtures/` is ever committed.** The directory is gitignored (except `tests/fixtures/README.md`); keep it that way. No Wallpaper Engine assets may be copied into the repository or into these fixtures.

### Layout
```text
tests/fixtures/linux/
├── video/
│   ├── loop-1080p.mp4
│   └── loop-4k.mp4
├── image/
│   ├── still-4k.jpg
│   └── anim.gif
├── live2d/<model>/<model>.model3.json   # plus the model's textures/motions
└── scene-nowe/
    ├── project.json
    └── scene.json                        # hand-written; no .tex files
```

### Where to get them
| Fixture | Source | Licence note |
| --- | --- | --- |
| `video/*.mp4` | [Pexels](https://www.pexels.com/videos/) or [Pixabay](https://pixabay.com/videos/) | Free licence; pick a short seamless loop, trim/re-encode locally (H.264 for 1080p, 4K source for `loop-4k`) |
| `image/still-4k.jpg`, `image/anim.gif` | [Wallhaven](https://wallhaven.cc/) or [Unsplash](https://unsplash.com/) | Check each item's licence; local use only |
| `live2d/<model>/` | Live2D official sample models (Live2D Cubism SDK samples) | Free Material License — check its terms; this project uses the sample models locally only (never redistribute or commit) |
| `scene-nowe/` | Written by hand from the `frame-scene` parser tests (see plan Task 9) | Ours; still not committed |

**Never use MoeWalls, MotionBGs or similar wallpaper-rip sites.** Those files are ripped from Wallpaper Engine / third-party works and are not licensed for this use.

---

## Slice 1: Core crates and headless `frame-tools` on Linux

### Commands to Run
```bash
# 0. Gate (fmt check, clippy -D warnings, tests)
cargo xtask ci

# 1. Render the hand-written no-WE scene off-screen (quad + particle fallback layers)
cargo run --release -p frame-tools -- render-scene tests/fixtures/linux/scene-nowe --out /tmp/nowe.png --time 2.0

# 2. Render a Live2D sample model off-screen
cargo run --release -p frame-tools -- render-live2d tests/fixtures/linux/live2d/<model>/<model>.model3.json --out /tmp/live2d.png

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
| `render-scene` PNG shows the quad and glowing particles; log reports 0 skipped layers | Pass, with a note | `/tmp/frame-linux/nowe.png` is 1920x1080: dark navy background, about 200 soft white and orange glowing dots spread over a roughly 1200x600 area in the centre, and the orange 600x300 solid panel at the centre with the dots drawn on top. Log: `rendered=3, skipped=0, particles loaded=1`. The `shape: quad` layer is loaded but invisible (see recipe), so "the quad" is the `solid` panel. |
| `render-live2d` renders the model with correct alpha and masks | Not run | fixture not available (the sample model needs a licence accepted on live2d.com) |
| `tex-to-png` converts a sample and reports formats | Not run | no local `.tex` or `.pkg` available |
| `run-scene` exits 1 with the `Unsupported` message, no panic | Pass | `Error: desktop host is not supported on Linux yet`, exit=1 |
| `probe-desktop` exits 1 with the `Unsupported` message, no panic | Pass | `Error: monitor enumeration is not supported on Linux yet`, exit=1 |
| Results recorded from the GNOME 46 host as well | Not run | second host not used |

### Checklist
| Check | Pass | Fail | Notes |
| --- | --- | --- | --- |
| `cargo xtask ci` passes on Linux | [ ] | [ ] | |
| `render-scene` PNG shows the quad and glowing particles over the clear colour; log reports 0 skipped layers | [ ] | [ ] | |
| `render-live2d` PNG renders the model with correct alpha and masks (compare by eye with the official preview) | [ ] | [ ] | |
| `tex-to-png` converts a sample and reports formats | [ ] | [ ] | |
| `run-scene` exits 1 with the `Unsupported` message, no panic | [ ] | [ ] | |
| `probe-desktop` exits 1 with the `Unsupported` message, no panic | [ ] | [ ] | |
| Results recorded from the GNOME 46 host as well | [ ] | [ ] | |
