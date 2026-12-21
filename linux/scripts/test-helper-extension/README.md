# frame-rust test helper extension (test only, never shipped)

A GNOME Shell extension that only `headless-gnome.sh` loads into its **isolated headless shell**.
It exists so tests can drive and inspect the shell from outside:

| D-Bus method (`local.FrameRustTestHelper` on `/local/FrameRustTestHelper`) | Purpose |
|---|---|
| `Screenshot(s path)` | `Shell.Screenshot` of the whole stage to a PNG |
| `TabList() -> s` | JSON: every window (title, type, `skip_taskbar`, rect), the Alt-Tab list and the running-app count |
| `SetLayout(s spec)` | `all`, `only:<connector>` or `scale:<factor>` through `org.gnome.Mutter.DisplayConfig` (monitor hotplug and fractional scale) |
| `SetExtensionEnabled(s uuid, b on)` | enable or disable an extension in the running shell |
| `PersistEnabled(as uuids)` | write `enabled-extensions` (needed so extensions survive the lock screen) |
| `Click(i x, i y)`, `Move(i x, i y)` | virtual pointer |
| `Window(s title, s action, i monitor)` | `maximize`, `unmaximize`, `fullscreen`, `unfullscreen`, `minimize`, `activate` or `move` a client window |
| `ShowDesktop()` | press Super+D (toggles "show desktop") |
| `Lock()`, `Unlock()`, `ShowOverview()`, `HideOverview()` | session state |

It sets `global.context.unsafe_mode = true` so `org.gnome.Shell.Eval` works for ad-hoc inspection.
That is acceptable **only** here, on a private session bus in a throw-away shell.

**This directory must never be packaged, installed into a real session, or copied into
`linux/gnome-shell-extension/`.** The shipped extension has no unsafe mode, no eval and no
screenshot code. `metadata.json` uses the `@local` uuid suffix so it cannot be mistaken for a
release artifact.
