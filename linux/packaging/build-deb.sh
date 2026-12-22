#!/usr/bin/env bash
# Builds frame-rust_<version>_amd64.deb with dpkg-deb.
#
#   linux/packaging/build-deb.sh [--profile NAME] [--out DIR]
#
# --profile dev gives a quick unoptimized package for testing (default: release).
# See common.sh for the environment variables. DEB_MAINTAINER overrides the Maintainer field.
# The package has no maintainer scripts: it changes no user setting, and the GNOME Shell
# extension stays disabled until the user enables it.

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

command -v dpkg-deb >/dev/null || die "dpkg-deb not found"
[[ "$(uname -m)" == x86_64 ]] || die "only amd64 packages are supported"

VERSION="$(workspace_version)"
[[ -n "$VERSION" ]] || die "cannot read the workspace version"
MAINTAINER="${DEB_MAINTAINER:-frame-rust contributors <noreply@frame-rust.invalid>}"

build_binaries
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
ROOT="$WORK/root"
mkdir -m 755 "$ROOT"
install_tree "$ROOT/usr"

{
    echo "frame-rust ($VERSION) unstable; urgency=medium"
    echo
    echo "  * Release notes: https://github.com/aliumutidiz/frame-rust/releases"
    echo
    echo " -- $MAINTAINER  $(date -u -R -d "@${SOURCE_DATE_EPOCH:-$(date +%s)}")"
} | gzip -9n >"$ROOT/usr/share/doc/frame-rust/changelog.gz"

# Libraries the programs link against, as far as dpkg-shlibdeps can tell.
depends=""
if command -v dpkg-shlibdeps >/dev/null; then
    mkdir -p "$WORK/shlibs/debian"
    printf 'Source: frame-rust\n\nPackage: frame-rust\nArchitecture: amd64\n' >"$WORK/shlibs/debian/control"
    elf=()
    for bin in "$ROOT"/usr/lib/frame-rust/*; do
        [[ "$(head -c4 "$bin" | tail -c3)" == ELF ]] && elf+=("$bin")
    done
    if ((${#elf[@]})); then
        depends="$(cd "$WORK/shlibs" && dpkg-shlibdeps -O "${elf[@]}" | sed -n 's/^shlibs:Depends=//p')"
    fi
else
    echo "packaging: dpkg-shlibdeps not found; listing only the fixed dependencies" >&2
fi
# Libraries loaded at run time (dlopen) and helper programs, which dpkg-shlibdeps cannot see.
# Web wallpapers refuse to run without the WebKit sandbox helpers (bubblewrap, xdg-dbus-proxy).
for dep in libc6 libmpv2 libwebkit2gtk-4.1-0 libasound2t64 libvulkan1 \
    "mesa-vulkan-drivers | vulkan-icd" libegl1 libwayland-client0 libwayland-egl1 ca-certificates \
    bubblewrap xdg-dbus-proxy xdg-utils; do
    [[ ", $depends" == *", ${dep} "* || ", $depends," == *", ${dep},"* ]] && continue
    depends="${depends:+$depends, }$dep"
done

mkdir -m 755 "$ROOT/DEBIAN"
(cd "$ROOT" && find usr -type f -print0 | LC_ALL=C sort -z | xargs -0 md5sum) >"$ROOT/DEBIAN/md5sums"
cat >"$ROOT/DEBIAN/control" <<CONTROL
Package: frame-rust
Version: $VERSION
Architecture: amd64
Maintainer: $MAINTAINER
Installed-Size: $(du -sk --exclude=DEBIAN "$ROOT" | cut -f1)
Depends: $depends
Recommends: va-driver-all, mesa-va-drivers, yt-dlp, ffmpeg, gnome-shell-extension-appindicator, libgtk-layer-shell0, libpulse0, gstreamer1.0-plugins-good, gstreamer1.0-plugins-bad, gstreamer1.0-libav
Section: utils
Priority: optional
Homepage: https://github.com/aliumutidiz/frame-rust
Description: animated desktop wallpapers for Wayland (experimental)
 Plays scene, video, GIF, image, Live2D, stream and web wallpapers behind the desktop icons.
 Includes the GNOME Shell extension that GNOME sessions need. Enable it with
 "gnome-extensions enable $EXT_UUID" after logging in again.
CONTROL
chmod 644 "$ROOT/DEBIAN/control" "$ROOT/DEBIAN/md5sums"

mkdir -p "$OUT_DIR"
DEB="$OUT_DIR/frame-rust_${VERSION}_amd64.deb"
dpkg-deb --root-owner-group --build "$ROOT" "$DEB" >/dev/null
echo "$DEB"
