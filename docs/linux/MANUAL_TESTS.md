# Linux manual test list

Checks that need a real GNOME Wayland session, real hardware or downloaded media. This is the
Linux counterpart of [`docs/MANUAL_TESTS.md`](../MANUAL_TESTS.md). Copy the tables into your
report and mark each row Pass, Fail or Not run.

## Record for each run

- Commit tested
- `lsb_release -d`, `gnome-shell --version`, `echo $XDG_SESSION_TYPE` (expect `wayland`)
- GPU and driver (`vulkaninfo --summary`)
- Monitors: count, resolutions, scale, orientation; real or virtual
- `dpkg -s libmpv2 | grep Version`

## Build prerequisites

```sh
sudo apt install build-essential pkg-config libasound2-dev libwayland-dev libvulkan1 \
  mesa-vulkan-drivers vulkan-tools fonts-dejavu-core libwebkit2gtk-4.1-dev libgtk-3-dev dbus
```

Runtime for video: `sudo apt install libmpv2`.

## Test files

Use files you may use: your own, public domain, or generated. `tests/fixtures/` is gitignored;
never commit media or Wallpaper Engine assets. A web and a scene example are in
[Making wallpapers](MAKE_WALLPAPERS.md).

## Automated checks first

```sh
env -u WAYLAND_DISPLAY -u DISPLAY cargo xtask ci
env -u WAYLAND_DISPLAY -u DISPLAY dbus-run-session -- bash linux/scripts/run-dbus-tests.sh
linux/packaging/build-deb.sh
```

Tests that need a compositor run in a private headless GNOME Shell. See the header of
`linux/scripts/headless-gnome.sh`. Do not run them against your own desktop session.

## Install and first start

| Check | Expected |
| --- | --- |
| Install the `.deb` on a clean system | Installs with its dependencies |
| Log out and in, open the app | Notice that the extension is turned off, with **Enable** |
| Press **Enable** | Notice disappears; `gnome-extensions info` shows the extension active |
| Initial Setup | Three steps; choices are kept after **Finish** |

## Wallpapers and library

| Check | Expected |
| --- | --- |
| Video, GIF, animated WebP, picture, web, scene, Live2D, stream | Each shows behind windows and desktop icons |
| Browse Folder: preview, tick, **Add … to library** | Only ticked items are added; nothing is copied |
| Import file, archive, folder; Link Library Folder; rescan | As in the [user guide](USER_GUIDE.md#add-wallpapers) |
| Drag and drop from the Files app | One file imports; a folder or several files open the picker |
| Each Discover source: search, page, download (Wallsflow: browse only) | Works or shows a clear error |
| Wallpaper properties, alignment, speed, volume | Change the running wallpaper |

## Displays (use real monitors when you can)

| Check | Expected |
| --- | --- |
| Different wallpaper on each display | Each keeps its own |
| Default display = All Displays, then **All Displays** / **Clone** | Every display shows it |
| Default display = one display, then **All Displays** / **Clone** | Every display shows it, also after quitting and reopening |
| Vertical and mixed-scale displays | Full coverage, correct size |
| Unplug and plug a display; change layout in **Arrange displays…** | Wallpapers follow, for each wallpaper type, also while paused |

## Behaviour

| Check | Expected |
| --- | --- |
| Maximize, fullscreen, minimize, Show Desktop | Pauses only for maximized or fullscreen, on that display |
| Lock and unlock; suspend and resume | Pauses and comes back |
| Power saver on battery; pause on battery | Follows the settings |
| Application rules | Pause, keep running, mute |
| Hybrid laptop, video wallpaper, VA-API driver installed | `hwdec` is `vaapi`; `nvidia-smi` does not list `frame-tools` |
| Hybrid laptop without the VA-API driver | `hwdec` is `no`, one warning names the package; NVIDIA unused |
| Hybrid laptop, scene or Live2D wallpaper, low power | `frame-tools` holds no `/dev/nvidia*` handle |
| Video, web and stream on several displays, sound on; maximize a window on the audible one | One audible display; the sound moves to a display that still plays |
| NVIDIA-only system, or high performance mode | `hwdec` is `nvdec` or `nvdec-copy` |
| Sound; same wallpaper on two displays; mute when another app plays | One sound source; no self-mute |
| Rotation with and without a playlist | Changes at the chosen interval |
| Ctrl+Alt+P, M, N (GNOME 48+) | Confirmation from GNOME, then they work |
| Tray menu; close window; quit | Wallpaper keeps running after close; quit stops it |
| Start at login, reboot | App starts in the tray with the saved wallpaper |
| Upgrade the `.deb`, log out and in | Settings kept; extension still on |
| `sudo apt remove frame-rust` | Programs and extension gone; user folders stay |

## What has been run so far

| Area | State |
| --- | --- |
| Ubuntu 26.04, GNOME 50 | Main tested system. Install, uninstall, start at login, tray, pause shortcut and wallpaper types passed in a virtual machine. |
| Ubuntu 26.10, GNOME 51 | Passed in a virtual machine with software rendering. |
| GNOME 46 | Partial checks only; see [known limits](GNOME.md#known-limits). |
| GNOME 47, 48, 49 | Not run |
| Several real monitors, real hotplug | Not run (virtual displays only) |
| Drag and drop from a file manager | Not run |
| NVIDIA-only systems | Not run |
