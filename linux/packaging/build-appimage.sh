#!/usr/bin/env bash
# Builds an AppDir and, when appimagetool is installed, an AppImage from it.
#
#   linux/packaging/build-appimage.sh [--profile NAME] [--out DIR]
#
# appimagetool is never downloaded: install it yourself or point APPIMAGETOOL at it.
#
# NOT bundled, so the host system must provide them:
#   - WebKitGTK 4.1 and GTK 3 (libwebkit2gtk-4.1-0): WebKit runs helper processes from a path
#     fixed at its build time, so it does not survive relocation into an image.
#   - GPU drivers, the Vulkan loader and EGL (they must match the host's kernel and hardware).
#   - libmpv.so.2, PipeWire/ALSA and the Wayland client libraries.
#   - yt-dlp (optional, for stream wallpapers).
# An AppImage also cannot install the GNOME Shell extension. GNOME users copy
# AppDir/usr/share/gnome-shell/extensions/<uuid> to ~/.local/share/gnome-shell/extensions/.

set -euo pipefail
# shellcheck source=common.sh
source "$(dirname "${BASH_SOURCE[0]}")/common.sh"

OUT_DIR="$REPO_DIR/dist"
while (($#)); do
    case "$1" in
        --profile) PROFILE="${2:?--profile needs a name}"; shift 2 ;;
        --out) OUT_DIR="${2:?--out needs a directory}"; shift 2 ;;
        *) die "unknown option $1" ;;
    esac
done

VERSION="$(workspace_version)"
build_binaries
APPDIR="$OUT_DIR/frame-rust.AppDir"
# Only ever removes the directory this script creates.
rm -rf -- "$APPDIR"
mkdir -p "$APPDIR"
install_tree "$APPDIR/usr"
ln -s usr/bin/frame-rust "$APPDIR/AppRun"
ln -s "usr/share/applications/$APP_ID.desktop" "$APPDIR/$APP_ID.desktop"
ln -s "usr/share/icons/hicolor/256x256/apps/$APP_ID.png" "$APPDIR/$APP_ID.png"
ln -s "$APP_ID.png" "$APPDIR/.DirIcon"

TOOL="${APPIMAGETOOL:-$(command -v appimagetool || true)}"
if [[ -z "$TOOL" ]]; then
    cat >&2 <<MSG
packaging: AppDir ready at $APPDIR, but appimagetool is not installed.
Install appimagetool from https://github.com/AppImage/appimagetool (or set APPIMAGETOOL to it),
then run this script again.
MSG
    exit 1
fi
ARCH=x86_64 "$TOOL" "$APPDIR" "$OUT_DIR/frame-rust-$VERSION-x86_64.AppImage"
