# AGENTS.md — Linux port of frame-rust

Rules for anyone (human or AI agent) working on Linux support for `frame-rust`.
This file lives on the fork's `linux` branch. Read it fully before you change any code.

- Upstream: [`aliumutidiz/frame-rust`](https://github.com/aliumutidiz/frame-rust) (owner: aliumutidiz)
- Fork: [`Zamiul-rashid/frame-rust`](https://github.com/Zamiul-rashid/frame-rust)
- Coordination: the upstream Linux-support issue (owner, Seraph919, Zamiul-rashid)

---

## 1. Goal and scope

Make `frame-rust` run on Linux without changing how it works on Windows.

| Target | Status |
| --- | --- |
| **Ubuntu 26.04 LTS (ships GNOME 50), GNOME 46+ on Wayland** | Primary target (Zamiul-rashid) |
| KDE Plasma / Sway / Hyprland via `wlr-layer-shell` | Second backend behind the same trait (proposed in the issue by Seraph919; coordinate there) |
| X11, GNOME on X11, Plasma wallpaper plugin | Out of scope for now; structure must allow adding them later |

Order of work (each step is its own spec, plan and upstream PR):

1. Core crates and headless `frame-tools` build and pass tests on Linux; add a Linux CI job.
2. `frame-desktop-host` Linux backend: Wayland windows and monitors, a shell-backend trait,
   the GNOME backend (Shell extension) and a slot for the layer-shell backend.
3. `frame-video` on Linux (`libmpv.so.2`).
4. `frame-audio` on Linux (PipeWire capture, MPRIS media info).
5. Fullscreen / battery / lock-screen auto-pause on Linux.
6. `frame-ui` on Linux.
7. Web wallpapers on Linux (`wry` / WebKitGTK in its own toplevel).

Out of scope: **application wallpapers** (`run-app`). Wayland does not let one client reparent
another client's window, so the Win32 reparenting design has no Linux equivalent.

---

## 2. Crate map and platform coupling

| Crate | Role | Windows coupling today |
| --- | --- | --- |
| `frame-pkg` | `.pkg` / `.tex` / `.mdl` decoding | none |
| `frame-scene` | project/scene models, config, library, Steam paths | `steam.rs` registry lookup, already `#[cfg(windows)]` |
| `frame-script` | SceneScript (QuickJS via `rquickjs`) | none directly; depends on `frame-audio` |
| `frame-render` | wgpu renderer, WE GLSL→WGSL, particles, Live2D | `video_tex.rs` (Media Foundation / D3D11); DX12 defaults in `context.rs` |
| `frame-audio` | loopback FFT, media info, scene sounds | `wasapi.rs`, `media.rs` (Win32/WinRT); `rodio`→`cpal` needs ALSA headers on Linux |
| `frame-video` | dynamically loaded `libmpv` | DLL names, D3D11 render backends |
| `frame-web` | WebView2 hosts via `wry` | hosts assume HWND parents |
| `frame-desktop-host` | desktop embedding, monitors, pause, input, tray | all Win32 (~4.9k lines) |
| `frame-tools` | worker CLI (`run-scene`, `run-wallpaper`, diagnostics) | consumes the `frame-desktop-host` API |
| `frame-ui` | manager app, tray, updater | Win32 + WebView2 |
| `xtask` | `cargo xtask ci` | none |

---

## 3. Where you may edit — the zone rules

The Windows code works and is maintained by the owner. Linux support is **additive**.
Every file belongs to one of three zones.

### Green — add or edit freely

- New Linux modules: `crates/<crate>/src/linux/**` (and `src/linux.rs` if a single file is enough).
- New platform-neutral files that only Linux work introduces (for example a shell-backend
  trait file inside `src/linux/`).
- GNOME Shell extension sources and Linux packaging files: `linux/**` (for example `linux/gnome-shell-extension/**`).
- Linux docs: `docs/linux/**`, plus specs and plans under `docs/superpowers/**`.
- A **new** Linux job in `.github/workflows/ci.yml`. Do not edit the existing Windows job.

### Amber — minimal, mechanical edits only

Allowed only to make the crate build on Linux or to plug in the Linux module. Each amber edit
must be one of the patterns in section 4, and the PR description must list every amber file
with a one-line reason.

- `crates/*/src/lib.rs`: add `#[cfg(...)]` to `mod` / `pub use` lines; add `mod linux;` and its re-exports.
- `crates/*/Cargo.toml`: move `windows` and other Win-only deps under
  `[target."cfg(windows)".dependencies]`; add Linux deps under `[target."cfg(target_os = \"linux\")".dependencies]`.
- Mixed files that hold both platform-neutral types and Win32 code (currently
  `desktop-host/src/{monitor,pause,input,error,lib}.rs`, `audio/src/media.rs`,
  `web/src/{host,media_host,protocol}.rs`): item-level `#[cfg(windows)]` on the Win32 `use` lines,
  functions, types, impls and `impl From<RECT>`-style conversions, with no body edits.
  Shared types stay where they are.
- `desktop-host/src/error.rs` and `web/src/error.rs`: besides gating the Win32 variants, a new public
  `Unsupported(&'static str)` variant that exists on all OSes (its text names Linux, and no
  Windows code constructs it).
- **Verbatim moves** of platform-neutral public types out of an otherwise all-Win32 file into
  that crate's `lib.rs` (the owner asked for shared types to live in `lib.rs`). Move it
  character-for-character: same name, fields, docs and derives, with the old path still re-exported.
  Currently: `DesktopHostConfig` and `HostFrameEvents` (from `host.rs`), `SurfaceCompositionHint` (from `embed.rs`),
  `TrayCommand` (from `tray.rs`), `EmbeddedWindowInspection` (from `window.rs`) and `AppWallpaperConfig` with its `impl` (from `app_embed.rs`).
- `render/src/context.rs`: the backend `match` moves into a `resolve_backends` function with a `cfg(not(windows))` sibling that returns Vulkan (`Default` is unchanged), plus its tests.
- `render/src/text.rs`: sibling `cfg(windows)` / `cfg(not(windows))` font-directory and fallback functions (Linux tries DejaVu Sans, Liberation Sans, Noto Sans) (pending owner sign-off).
- `video/src/mpv_ffi.rs`: Linux library names in the candidate search list.
- `frame-tools` and `frame-ui` entry points: crate-level gating only, when a whole crate
  or subcommand cannot exist on Linux yet. The one exception is `ui/src/main.rs`, a bin target that
  cannot be cfg'd out: its Windows `main` and helpers get item-level `#[cfg(windows)]` and a Linux
  `main` that prints an unsupported message (pending owner sign-off).

### Red — do not touch in Linux PRs

- Windows implementation bodies: `desktop-host/src/{embed,window,host,raii,tray,app_embed}.rs`,
  `audio/src/wasapi.rs`, the internals of `render/src/video_tex.rs`, the WebView2 logic in
  `web/src/*` hosts (their item-level gating is the amber exception above), and all of
  `crates/ui/src/*` beyond the gating described above.
- Rendering and format logic: `scene_renderer.rs`, `we_shader.rs`, `particles.rs`, `puppet.rs`,
  `live2d.rs`, `timeline.rs`, all of `frame-pkg` and the `frame-scene` parsers.
- Release machinery: `installer/`, `scripts/build-release.ps1`, `.github/workflows/release.yml`,
  workspace version numbers, `README.md` benchmarks.
- Existing `docs/PROGRESS.md` entries (you may **append** a Linux entry under Completed / Next Up).

If a red-zone change is genuinely needed (for example a real cross-platform bug in the renderer):
**stop**. Raise it in the issue or as a separate, focused upstream PR, and do not bundle it into Linux work.

Ruled exceptions so far (pending owner sign-off), each a standalone commit and its own upstream PR: the `#[allow(clippy::...)]` lint allows in `render/src/{particles,puppet}.rs` and `video/src/mpv_ffi.rs`, and the `frame-pkg` drive-letter path check (`validate_safe_relative_path`).

Further ruled amber exceptions from the Wayland/GNOME and video work (each pending owner sign-off, and each to be a standalone commit or PR section with a one-line reason):
- `desktop-host/src/error.rs`: the new variants `GnomeExtensionMissing` and `Wayland(String)` exist on all OSes (no Windows code constructs them).
- `video/src/player.rs`: additive `attach_to_window` (all OSes, forwards Win32 handles to the unchanged `attach_to_hwnd`), `resize` (no-op on Windows), a Linux `attach_to_hwnd` stub, and the Linux-only `render` field; the Windows `attach_to_hwnd` body is untouched (only a `#[cfg(windows)]` attribute above it).
- `video/src/mpv_ffi.rs`: Linux-gated render-API symbols, parameter structs and handle helpers; `error_string` became `pub(crate)`.
- `video/src/error.rs`: new variants `Unsupported` and `Render` on all OSes and a Linux sibling of the `LibraryNotFound` message (the Windows text is byte-identical); `video/Cargo.toml`: `raw-window-handle` in the all-platform dependencies, Linux-only `khronos-egl`.
- `web/src/linux.rs` (a real Linux `MediaWallpaperView` on `frame-video`), `web/src/error.rs` (`Media` variant) and `web/Cargo.toml` (Linux-only `frame-video` dependency).
- `frame-tools/src/main.rs`: four call-site edits and nothing else: three `VideoPlayer::attach_to_hwnd(.., win.hwnd_isize(), ..)` calls became `attach_to_window(.., win, w, h, ..)` and `run-video` calls `player.resize(..)` for updated windows (Windows `resize` is a no-op).
- Green-zone widening in section 3 above: `linux/**` (packaging and the extension) instead of only `linux/gnome-shell-extension/**`.

Never rename, reformat, reorder, or "clean up" existing code. No drive-by refactors.

---

## 4. Patterns for platform code

**What the owner said** (upstream issue):
- `frame-pkg`, `frame-scene`, `frame-script` and `frame-render` are mostly cross-platform; gate
  `video_tex.rs` with `#[cfg(windows)]` and a simple Linux stub.
- For `desktop-host`, `audio` and `video`: keep shared public types/traits in `lib.rs`, split OS
  backends behind `#[cfg(target_os = "windows")]` / `#[cfg(target_os = "linux")]` modules, and keep
  `frame-tools` clean without scattering `cfg` blocks.
- `// SAFETY:` on every `unsafe` block; keep `cargo xtask ci` passing; add a Linux CI job once the core crates build.
- Start with layer-shell or GNOME as you prefer; GNOME goes behind the same trait.

**How this fork applies it.** These four patterns are our conventions, not owner rules;
change them if the owner asks.

**P1. Same public names on every OS.** A platform crate exports the same type and function names
on Linux that `frame-tools` already uses (`DesktopHost`, `WallpaperWindow`, `MonitorInfo`,
`WasapiLoopbackCapture`, ...) with the same signatures. `frame-tools` compiles unchanged except for
the call sites listed under the ruled exceptions in section 3.

```rust
// crates/desktop-host/src/lib.rs
#[cfg(windows)]
pub mod host;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub use linux::{DesktopHost, WallpaperWindow /* , ... */};
```

**P2. Unsupported means a clean error, not a panic.** If a feature has no Linux implementation
yet, the Linux item returns `Err(...::Unsupported(...))` or a neutral value (silent spectrum,
`Active` pause state, `None` cursor). Never use `todo!()` or `unimplemented!()` in shipped paths.

**P3. Sibling fallback functions.** This is the author's existing pattern, from `scene/src/steam.rs`:

```rust
#[cfg(windows)]
fn discover_registry_steam_roots() -> Vec<PathBuf> { /* Win32 */ }

#[cfg(not(windows))]
fn discover_registry_steam_roots() -> Vec<PathBuf> { Vec::new() }
```

**P4. Runtime backend choice inside Linux only.** GNOME and layer-shell sit behind one
Linux-internal trait that is selected at startup from what the compositor offers. Windows never sees it.

---

## 5. Code style — match the owner's

- **Module header:** every file starts with a `//!` doc saying what it does and naming concrete
  APIs or protocols (for example "Wayland `wl_output` enumeration mapped onto `MonitorInfo`").
- **Docs on every public item** (`///`), with code-formatted identifiers and concrete values.
  Use `#[must_use]` on pure getters and constructors, and `const fn` where possible.
- **Errors:** a hand-written `enum XxxError` with `impl Display` and `impl std::error::Error`, plus
  `pub type Result<T>` in `error.rs`. No `thiserror` or `anyhow`. Use small `pub(crate)` constructor helpers.
- **Unsafe:** every `unsafe` block has a `// SAFETY:` comment (clippy `undocumented_unsafe_blocks = deny`,
  `unsafe_op_in_unsafe_fn = deny`). Unsafe fns document `# Safety`. OS resources are wrapped in
  RAII `OwnedXxx` / `XxxGuard` types with `Drop`.
- **Idioms:** edition 2024 let-chains, `let _ =` for ignored results, `std::thread::scope`,
  atomics over locks in hot paths.
- **Logging:** fully qualified `tracing::warn!` / `tracing::info!` / `tracing::debug!`.
- **Dependencies:** minimal and permissively licensed (MIT / Apache-2.0 / BSD / Zlib), with
  `default-features = false` plus explicit features. Linux deps go under a Linux target table only.
- **Tests:** inline `#[cfg(test)] mod tests` covering pure logic (mapping, parsing, selection).
  Anything that needs a live desktop goes into a `docs/MANUAL_TESTS.md`-style checklist under `docs/linux/`.
- **Every new crate keeps `[lints] workspace = true`.**

---

## 6. Hard rules

1. **Clean-room only.** No code, structure or comments copied or ported from GPL or other
   copyleft projects (`linux-wallpaperengine`, the GNOME *Hanabi* extension, *Komorebi*, etc.).
   Work from public protocol specs (Wayland, xdg-shell, wlr-layer-shell) and GNOME Shell / Mutter
   API docs. The project is `MIT OR Apache-2.0`.
2. **No Wallpaper Engine assets, Workshop content, default shaders, or proprietary binaries** in git.
3. **`cargo xtask ci` passes** on Linux, and the existing Windows CI stays green. If you cannot
   run Windows locally, rely on GitHub Actions on your fork before you mark a PR ready.
4. **Windows behaviour must not change.** A Linux PR that changes Windows output, performance,
   or defaults is wrong by definition.
5. **One slice per PR**, opened as a draft early, with the PR template checklist filled and the
   amber-file list included.

---

## 7. Branches and PR flow

```
upstream/main ──┬──────────────────────────────► (owner's main)
                │        ▲ draft PR per slice
                │        │
                ├─ linux-core-build ─┘
                ├─ linux-gnome-backend
                │
origin/linux ───┴── integration branch: everything Linux, plus this AGENTS.md and specs
```

- **`linux`** (on the fork) is the long-lived integration branch. All Linux work lands here first.
  Keep it current: `git fetch upstream && git merge upstream/main` (merge, no rebase, so collaborators aren't disrupted).
- **Upstream PRs** come from short-lived `linux-<slice>` branches cut from `upstream/main`
  (a dash, not a slash: git cannot hold `linux` and `linux/...` at the same time).
  They contain only the code for that slice.
- **This file and `docs/superpowers/**` stay on the fork.** Upstream `.gitignore` ignores
  `/AGENTS.md` because the owner keeps a local one. Commit ours with `git add -f AGENTS.md`
  on `linux` only, and never include it in an upstream PR.
- **Commit messages** use the owner's prefixes, with no scopes: `feat:`, `fix:`, `docs:`, `ci:`, `chore:`.
  The summary names the concrete changes, e.g.
  `feat: add Linux Wayland monitor enumeration and GNOME shell backend`.
- Never push to `main` on the fork; never force-push `linux`.

---

## 8. Linux development setup (Ubuntu 26.04)

```bash
sudo apt install build-essential pkg-config libasound2-dev libwayland-dev \
                 libvulkan1 mesa-vulkan-drivers vulkan-tools
# runtime, video slice:   sudo apt install libmpv2
cargo xtask ci
```

- GPU path is wgpu **Vulkan**. There is no DX12 on Linux.
- GNOME/Mutter does **not** implement `wlr-layer-shell`. The GNOME backend is a small GNOME Shell
  extension plus an ordinary Wayland toplevel, which is why the shell-backend trait exists (P4).
- After installing or updating the GNOME Shell extension on Wayland you must log out and back in.

---

## 9. Definition of done for a Linux slice

- [ ] Only green/amber files changed; amber files listed with reasons in the PR
- [ ] `cargo xtask ci` passes on Linux; Windows CI passes on the fork
- [ ] New public items documented; every `unsafe` block has `// SAFETY:`
- [ ] Pure logic has unit tests; live-desktop checks recorded in `docs/linux/MANUAL_TESTS.md`
- [ ] Linux entry appended to `docs/PROGRESS.md`
- [ ] No GPL-derived code, no WE assets

---

## 10. Testing without Wallpaper Engine

Workshop scenes need a Wallpaper Engine (WE) licence and the WE assets directory. Many
contributors do not own it, and WE assets must never enter git (§6). If you do not own WE:

- Test with the free fixtures described in `docs/linux/MANUAL_TESTS.md`
  (`tests/fixtures/linux/…`, all gitignored): Pexels/Pixabay videos, Wallhaven/Unsplash images,
  Live2D official sample models, and the hand-written `scene-nowe` scene (quad + particle
  layers, no `.tex` files).
- Never use wallpaper rips from MoeWalls, MotionBGs or similar sites as fixtures.
- Ask someone who owns WE to run any Workshop-scene check, or mark that check **"not run"** in
  the PR description. Do not claim a Workshop scene passed if you could not run it.
