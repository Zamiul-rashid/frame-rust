# Experimental Linux support (x86_64)

Linux support covers the manager app with its tray icon, desktop wallpapers on Wayland and headless
tools, on x86_64. The Windows application and release workflows retain their existing behavior.

This page is for people who build or change the code. To use the app, read:

- [User guide](linux/USER_GUIDE.md)
- [Making wallpapers](linux/MAKE_WALLPAPERS.md)
- [Troubleshooting](linux/TROUBLESHOOTING.md)
- [GNOME details and known limits](linux/GNOME.md)
- [Manual test list](linux/MANUAL_TESTS.md)

## How the pieces fit together

| Piece | Source | Job |
| --- | --- | --- |
| `frame-rust` (manager) | `crates/ui` | Window, tray icon, settings, library, downloads. Starts and stops workers. |
| `frame-tools run-wallpaper` (worker) | `crates/tools` | One process per wallpaper assignment. Draws the wallpaper. |
| Desktop host | `crates/desktop-host` | Wallpaper windows, monitors and auto-pause on Wayland |
| GNOME Shell extension | `linux/gnome-shell-extension` | Keeps worker windows behind everything; reports windows, lock and cursor over D-Bus |
| Renderer, scripts, formats | `crates/render`, `script`, `scene`, `pkg` | Scenes and Live2D through wgpu (Vulkan) |
| Video, web, audio | `crates/video`, `web`, `audio` | libmpv, WebKitGTK, PulseAudio capture and MPRIS |

GNOME uses the extension. Compositors with `wlr-layer-shell` use a second backend (see the
Hyprland section). The manager saves settings, then starts a worker with `--monitor` for each
display that has its own wallpaper.

## Compared with Windows

| Feature | Linux |
| --- | --- |
| Video, picture, GIF, web, scene and Live2D wallpapers | Supported |
| Application (`.exe`) wallpapers | Not supported |
| One wallpaper spanned over several displays | Not supported |
| Clicks on wallpapers | Not delivered; cursor movement is, on GNOME |
| Self-update | Not supported; the app opens the release page |
| Global shortcuts | Through the desktop portal; GNOME 48 or newer |
| Media information for visualisers | Through MPRIS, without album art |
| Volume slider of web wallpapers | No effect (the same as on Windows) |
| Ready-made package | None published yet; build the `.deb` |
| Tested desktops | GNOME 50 mainly; GNOME 51 in a virtual machine; Hyprland basics only |

While **Default display** is set to one display, **All Displays** and **Clone** cover only that
display. This is a known limit.

## Ubuntu dependencies

The Linux CI job installs these, and they are enough to build and test:

```sh
sudo apt install build-essential pkg-config libasound2-dev libwayland-dev libvulkan1 \
  mesa-vulkan-drivers fonts-dejavu-core libwebkit2gtk-4.1-dev libgtk-3-dev dbus
```

Running also needs `libmpv2` for video.

## Arch Linux dependencies

Install the build tools, ALSA headers, Vulkan loader and fallback fonts:

```sh
sudo pacman -S --needed base-devel alsa-lib wayland vulkan-icd-loader ttf-dejavu webkit2gtk-4.1 gtk3
```

Use stable Rust with Cargo, rustfmt and Clippy. If you manage Rust through
rustup, install the toolchain with:

```sh
sudo pacman -S --needed rustup
rustup toolchain install stable --component rustfmt --component clippy
```

Install the Vulkan driver for your GPU (for example, `vulkan-intel` for Intel,
`vulkan-radeon` for AMD, or the appropriate NVIDIA driver). For CI or a
machine without a render device, install `vulkan-swrast` and use Mesa's
Lavapipe ICD. Neither X11 nor a Wayland compositor is required for headless rendering.

## Build and test

```sh
cargo build --locked --release -p frame-ui -p frame-tools
cargo xtask ci
```

On Linux `cargo xtask ci` runs workspace formatting, strict Clippy and tests
for every crate and `xtask`. It uses `--locked` for Clippy and tests. To lock the entry point too,
run `cargo run --locked --package xtask -- ci`, as the Linux CI job does.
To run only the synthetic CLI smoke test, use
`cargo test --locked -p frame-tools --test linux_headless`.

GPU tests require a working Vulkan ICD. On a headless machine without a hardware
adapter, install `vulkan-swrast` and select Lavapipe:

```sh
icd=$(find /usr/share/vulkan/icd.d -name 'lvp_icd*.json' -print -quit)
test -n "$icd" && VK_DRIVER_FILES="$icd" cargo xtask ci
```

If no audio device is available, use an ALSA null PCM for the existing sound
player lifecycle test (this does not test physical audio output):

```sh
alsa_config=$(mktemp)
printf 'pcm.!default { type null }\n' > "$alsa_config"
ALSA_CONFIG_PATH="$alsa_config" cargo xtask ci
rm "$alsa_config"
```

Tests that need the D-Bus services run against mocks on a private bus:

```sh
env -u WAYLAND_DISPLAY -u DISPLAY dbus-run-session -- bash linux/scripts/run-dbus-tests.sh
```

`linux/scripts/headless-gnome.sh` starts a separate headless GNOME Shell for tests that need the
extension, without touching your desktop session.

## Headless CLI

| Command | Purpose |
| --- | --- |
| `render-scene` | Render a scene directory or PKG at a given time to PNG |
| `render-live2d` | Render a local Live2D model to PNG |
| `pkg-extract` | Extract PKG archives |
| `tex-to-png` | Decode supported TEX images |
| `shader-audit` | Translate and audit local Wallpaper Engine shaders |
| `compare` | Compare two PNGs and optionally generate a difference image |
| `list-library` | Discover Steam Workshop and local wallpaper projects |
| `scene-dump`, `show-config` | Inspect scene and application settings |

Minimal off-screen example (no desktop session or Wallpaper Engine assets needed):

```sh
scene_dir=$(mktemp -d)
cat > "$scene_dir/scene.json" <<'JSON'
{"general":{"orthogonalprojection":{"width":64,"height":64},"clearcolor":"0.1 0.2 0.3"},"objects":[]}
JSON
cargo run --locked -p frame-tools -- render-scene "$scene_dir" \
  --out "$scene_dir/frame.png" --size 64x64
```

Open `$scene_dir/frame.png` to inspect the result. For a real scene, pass a local
scene folder or PKG. Use `--we-assets <path>` or `FRAME_WE_ASSETS` for the
Wallpaper Engine assets directory when needed.
Do not distribute proprietary Wallpaper Engine assets or Workshop content.

## Paths

| Purpose | XDG base directory | Default path |
| --- | --- | --- |
| Settings | `XDG_CONFIG_HOME` | `$HOME/.config/frame-rust/settings.json` |
| Catalog and downloads | `XDG_DATA_HOME` | `$HOME/.local/share/frame-rust/{catalog,downloads}` |
| Caches | `XDG_CACHE_HOME` | `$HOME/.cache/frame-rust/{thumbs,shader-cache,ui-webview,animated-webp}` |
| Logs | `XDG_STATE_HOME` | `$HOME/.local/state/frame-rust/logs` |
| Start at login | `XDG_CONFIG_HOME` | `$HOME/.config/autostart/io.github.frame_rust.Manager.desktop` |

Linux uses the default when the corresponding XDG variable is unset, empty
or relative.

Steam discovery checks `STEAM_PATH`, the XDG data directory's `Steam` folder,
`~/.local/share/Steam`, `~/.steam/steam`, `~/.steam/root` and the standard
Flatpak Steam data location. It reads `steamapps/libraryfolders.vdf` and
`config/libraryfolders.vdf` for additional libraries, including a separate
Workshop library. Explicit asset and library directory overrides are retained.

## Desktop wallpapers on GNOME

On GNOME (Wayland), `frame-tools run-scene`, `run-color`, `run-live2d` and
`run-video` place wallpaper windows behind the desktop through a Wayland desktop
host and a small GNOME Shell extension. `run-video` plays videos, GIFs and still
images through the system `libmpv.so.2` (Ubuntu package `libmpv2`) on EGL. Install the extension and see the supported GNOME versions
in [docs/linux/GNOME.md](linux/GNOME.md).

## Workers and diagnostics

| Command | Purpose |
| --- | --- |
| `run-wallpaper [id-or-title-or-path]` | Resolve a wallpaper (or the saved one) and run the matching runner; this is what the manager app starts |
| `run-stream <dir>` | YouTube stream wallpaper (`stream.json`), resolved with an external `yt-dlp` and played by `libmpv.so.2` |
| `probe-libmpv` | Print the loaded libmpv path and client API version |
| `probe-desktop` | Print the outputs, the selected backend and whether the GNOME extension answers |
| `probe-audio [--seconds N]` | Check capture of the computer's audio output |
| `bench-video <video>` | Play on a real wallpaper window with hardware and software decoding and print statistics |

```sh
frame-tools probe-desktop
frame-tools run-wallpaper /path/to/wallpaper --monitor eDP-1
```

`--monitor` takes a connector name (`eDP-1`, `HDMI-A-1`); an unknown name is an
error that lists the connected ones. A default monitor saved in the settings
that is not connected (an undocked laptop, or settings written on Windows) is not
an error: `run-wallpaper` warns and covers the connected monitors. Ctrl+C, `SIGTERM` and `SIGHUP` stop a
worker cleanly with exit status 0. `--ready-event <name>` is signalled once the
first frame of a scene, Live2D, video, GIF, image or stream wallpaper is up, so
the manager can retire the previous worker without showing an empty desktop. A
stream that shows no frame within 8 seconds is signalled anyway, with a warning;
so is a video or image once at least one monitor shows a picture. A video, GIF or
image file that shows no picture at all (damaged, audio only, or a format
`libmpv` cannot decode) is an error: the worker exits with status 1 without
signalling the event.

Animated WebP is shown through the web view, because `libmpv` cannot decode it.
It therefore needs WebKitGTK and uses more memory than other media, ignores
`--speed` and `--fps`, and keeps a copy of the file under
`$XDG_CACHE_HOME/frame-rust/animated-webp/` that is not removed automatically.

`--span` shows one copy of the wallpaper per monitor and logs a warning; one
picture stretched over all monitors is not implemented on Linux.

If the compositor exits or crashes, the worker exits with status 1 and
`lost connection to the compositor`.

Workers write warnings and errors to stderr, with the fatal error last.
`FRAME_LOG` (or `RUST_LOG`) changes the level, for example `FRAME_LOG=debug`.

`run-stream` needs `yt-dlp` on `PATH` (Ubuntu: `sudo apt install yt-dlp`) or
`FRAME_YTDLP_PATH`. YouTube changes often, so a distribution's `yt-dlp` may be
too old; `pipx install yt-dlp` gives the current release.

Known limits of stream wallpapers on Linux:

- Stream addresses, playlist entries and segments are restricted to HTTPS as
  written, but redirects are not: an HTTPS server that redirects to plain HTTP,
  including a loopback address, is followed.
- TLS certificates are verified against the system CA bundle
  (`ca-certificates`). Without a bundle a stream does not start; a refused
  certificate is reported on stderr.
- With a proxy variable set (`http_proxy` or `https_proxy`), a playlist can also
  make the player send a tunnel (`CONNECT`) request to a host it names. FFmpeg
  itself only reads `http_proxy`.
- A stream that resolves but does not play is resolved again after 5 to 60
  seconds, and the worker exits with an error after six retries.
- `SIGKILL` of a worker also stops `yt-dlp` and its helper processes. A helper
  that moves itself to another process group or session is not covered.

Web wallpapers run in WebKitGTK behind the desktop. They see the cursor move, but
clicks and drags never reach them. Application wallpapers are not supported on Wayland. `test-gdi-embed` and `bench-wgpu-24h2` test
Windows-only mechanisms.

The live worker tests are ignored by default. They need the isolated headless
GNOME shell and the gitignored fixtures in `tests/fixtures/linux`:

```sh
linux/scripts/headless-gnome.sh start demo
linux/scripts/headless-gnome.sh run demo -- cargo test --locked -p frame-tools --test linux_desktop -- --ignored --test-threads=1
linux/scripts/headless-gnome.sh stop demo
```

## Audio

Visualizers and muting on other applications' audio need `libpulse0` with
`pipewire-pulse` or PulseAudio; without them the wallpaper still runs and
visualizers stay silent. Media information comes from MPRIS, without album art.
Video textures in scenes, including embedded MP4, need `libmpv2`.
`frame-tools probe-audio [--seconds N]` checks capture.

## Packaging

```sh
linux/packaging/build-deb.sh          # dist/frame-rust_<version>_amd64.deb
linux/packaging/build-appimage.sh     # AppDir, plus an AppImage if appimagetool is installed
```

`--profile dev` builds a quick unoptimized package for testing. The `.deb`
installs both programs in `/usr/lib/frame-rust/` with links in `/usr/bin`, the
GNOME Shell extension, desktop entries, icons and AppStream metadata. It has no
maintainer scripts: after installing, log out and back in. The extension is then
installed but off; press **Enable** in the app's notice, or run
`gnome-extensions enable frame-rust@zamiul-rashid.github.io`. Its library
dependencies come from the machine that builds it (`dpkg-shlibdeps`), so build
on the oldest release you want to support. In particular, packages built on
Ubuntu 26.04 do not install on 24.04, because they require its newer `libc6`.
`libpulse0` and `yt-dlp` are only recommended dependencies.

The AppImage does not bundle WebKitGTK/GTK, GPU drivers, the Vulkan loader,
EGL, libmpv or yt-dlp, and it cannot install the GNOME extension.

The Linux CI job builds against WebKitGTK and GTK. `wry` needs WebKitGTK 4.1
2.38 or newer, and the `gtk` crate GTK 3.22 or newer (Ubuntu 24.04 has both).

## Desktop wallpapers on Hyprland (experimental)

The Wayland host selects the background-layer backend when the compositor
advertises `zwlr_layer_shell_v1`. Otherwise, it uses the GNOME Shell extension
on GNOME. Hyprland does not require the GNOME extension. Other layer-shell
compositors are not yet verified.

Install the Wayland dependencies above and your GPU's Vulkan driver. For video
wallpapers, install the system libmpv and EGL implementation:

```sh
sudo pacman -S --needed mpv libglvnd
cargo build --locked -p frame-tools
```

Run inside your Hyprland session. Use `hyprctl monitors` to find the output name.
Omit `--monitor` to run on all outputs; the examples use `eDP-1`, so replace it
with your connector name.

```sh
target/debug/frame-tools run-color --monitor eDP-1 --seconds 10
target/debug/frame-tools run-scene /path/to/scene --monitor eDP-1 --seconds 10
target/debug/frame-tools run-live2d /path/to/model3.json --monitor eDP-1 --seconds 10
target/debug/frame-tools run-video /path/to/video.mp4 --monitor eDP-1 --seconds 10 --mute
```

The scene example in the headless section also works as a minimal desktop smoke
fixture. Stop any other wallpaper daemon if its background obscures frame-rust.
Press Ctrl+C to stop the worker. No screen space is reserved, and the layer
surface does not accept keyboard or pointer input.

To check layer-shell configuration and repeated startup without mapping a
wallpaper, run inside a session:

```sh
cargo test --locked -p frame-desktop-host layer_shell_host_configures_target_and_restarts -- --ignored --nocapture
```

For actual rendering, run the four commands above and verify the wallpaper
appears on the selected output, application windows remain above it, input
works normally, and the wallpaper disappears on exit. Repeat without
`--monitor` and check monitor hotplug and scale changes on a multi-output setup.

If the host cannot connect, check `WAYLAND_DISPLAY` and `XDG_RUNTIME_DIR`. If it
reports an unsupported compositor, check that it advertises layer-shell.
For Vulkan initialization failures check the installed GPU driver. For video
failures check that `libmpv.so.2` can be loaded and EGL is available.

### Native verification

Tested on Arch Linux x86_64 (Hyprland), with Intel Iris Xe graphics and
one 1920×1080 output at 60 Hz and 125% scale:

- Layer-shell configuration and repeated startup.
- Animated color wallpaper and a static synthetic scene through Vulkan.
- A synthetic 640×360, 30 FPS video through libmpv/EGL with VA-API decoding.
  The video remains behind application windows without blocking input.
- Three consecutive color wallpaper runs, Ctrl+C shutdown, and a clear
  nonzero exit status for an unknown monitor.

Live2D, animated scene content, physical multi-monitor hotplug, mixed scales
and live scale changes have not been verified on Hyprland.

## Limitations

- On GNOME, scene, Live2D, video, image, stream and web wallpapers run
  through the desktop host above, with the auto-pause rules in
  [docs/linux/GNOME.md](linux/GNOME.md). Span mode and application wallpapers
  are unsupported, and clicks on the wallpaper are ignored.
- On layer-shell compositors, global cursor tracking is unavailable and
  auto-pause sees only the focused window. Hyprland support is experimental; see
  the verification coverage above.
- Linux text rendering uses scene fonts or common system fallback fonts.
  Text metrics may differ from Windows fonts.
- No X11 integration.
