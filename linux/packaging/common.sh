# Shared by build-deb.sh and build-appimage.sh: build the two programs and lay them out under a
# `usr/` tree. Source it; do not run it.
#
# Environment:
#   CARGO_TARGET_DIR   cargo target directory (default: <repo>/target)
#   FRAME_UI_BIN       prebuilt manager binary; skips building frame-ui (testing only)
#   FRAME_TOOLS_BIN    prebuilt worker binary; skips building frame-tools
#   SOURCE_DATE_EPOCH  timestamp recorded in the package (default: now)

PACKAGING_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_DIR="$(cd "$PACKAGING_DIR/../.." && pwd)"
TARGET_DIR="${CARGO_TARGET_DIR:-$REPO_DIR/target}"
EXT_UUID="frame-rust@zamiul-rashid.github.io"
APP_ID="io.github.frame_rust.Manager"
PROFILE=release
umask 022

die() { echo "packaging: $*" >&2; exit 1; }

workspace_version() {
    sed -n '/^\[workspace\.package\]/,/^\[/s/^version *= *"\([^"]*\)".*/\1/p' "$REPO_DIR/Cargo.toml"
}

# Sets UI_BIN and TOOLS_BIN, building whatever was not supplied.
build_binaries() {
    local packages=() out="$TARGET_DIR/$PROFILE" flags=()
    [[ "$PROFILE" == release ]] && flags=(--release)
    [[ "$PROFILE" == dev ]] && out="$TARGET_DIR/debug"
    [[ "$PROFILE" != release && "$PROFILE" != dev ]] && flags=(--profile "$PROFILE")
    [[ -n "${FRAME_TOOLS_BIN:-}" ]] || packages+=(-p frame-tools)
    [[ -n "${FRAME_UI_BIN:-}" ]] || packages+=(-p frame-ui)
    if ((${#packages[@]})); then
        (cd "$REPO_DIR" && cargo build --locked "${flags[@]}" "${packages[@]}")
    fi
    TOOLS_BIN="${FRAME_TOOLS_BIN:-$out/frame-tools}"
    UI_BIN="${FRAME_UI_BIN:-$out/frame-ui}"
    [[ -f "$TOOLS_BIN" ]] || die "worker binary not found: $TOOLS_BIN"
    [[ -f "$UI_BIN" ]] || die "manager binary not found: $UI_BIN"
}

# Writes hicolor icons under $1/share/icons from the 256x256 logo. Smaller sizes need
# ImageMagick or ffmpeg; without either, only the 256x256 icon is installed.
install_icons() {
    local logo="$REPO_DIR/crates/ui/assets/logo.png" size dir
    dir="$1/share/icons/hicolor/256x256/apps"
    install -Dm644 "$logo" "$dir/$APP_ID.png"
    for size in 32 48 64 128; do
        dir="$1/share/icons/hicolor/${size}x${size}/apps"
        mkdir -p "$dir"
        if command -v magick >/dev/null; then
            magick "$logo" -resize "${size}x${size}" "$dir/$APP_ID.png"
        elif command -v convert >/dev/null; then
            convert "$logo" -resize "${size}x${size}" "$dir/$APP_ID.png"
        elif command -v ffmpeg >/dev/null; then
            ffmpeg -loglevel error -y -i "$logo" -vf "scale=$size:$size:flags=lanczos" \
                -frames:v 1 "$dir/$APP_ID.png"
        else
            echo "packaging: no image resizer found; skipping the ${size}px icon" >&2
            rmdir -p --ignore-fail-on-non-empty "$dir"
            continue
        fi
        chmod 644 "$dir/$APP_ID.png"
    done
}

# Lays out the program files under $1 (a `usr` directory). Both programs live in the same
# directory so the manager finds its worker next to its own (symlink-resolved) executable.
install_tree() {
    local usr="$1" version date lib ext
    version="$(workspace_version)"
    date="$(date -u -d "@${SOURCE_DATE_EPOCH:-$(date +%s)}" +%Y-%m-%d)"
    lib="$usr/lib/frame-rust"
    ext="$usr/share/gnome-shell/extensions/$EXT_UUID"

    install -Dm755 "$UI_BIN" "$lib/frame-rust"
    install -Dm755 "$TOOLS_BIN" "$lib/frame-tools"
    if command -v strip >/dev/null; then
        local bin
        for bin in "$lib/frame-rust" "$lib/frame-tools"; do
            [[ "$(head -c4 "$bin" | tail -c3)" == ELF ]] && strip --strip-unneeded "$bin"
        done
    fi
    mkdir -p "$usr/bin"
    ln -s ../lib/frame-rust/frame-rust "$usr/bin/frame-rust"
    ln -s ../lib/frame-rust/frame-tools "$usr/bin/frame-tools"

    local file
    for file in "$REPO_DIR/linux/gnome-shell-extension/$EXT_UUID"/*; do
        install -Dm644 "$file" "$ext/$(basename "$file")"
    done
    install -Dm644 "$PACKAGING_DIR/$APP_ID.desktop" "$usr/share/applications/$APP_ID.desktop"
    install -Dm644 "$REPO_DIR/linux/io.github.frame_rust.Wallpaper.desktop" \
        "$usr/share/applications/io.github.frame_rust.Wallpaper.desktop"
    mkdir -p "$usr/share/metainfo"
    sed -e "s/@VERSION@/$version/" -e "s/@DATE@/$date/" \
        "$PACKAGING_DIR/$APP_ID.metainfo.xml" >"$usr/share/metainfo/$APP_ID.metainfo.xml"
    install_icons "$usr"

    local doc="$usr/share/doc/frame-rust"
    mkdir -p "$doc"
    {
        cat <<COPYRIGHT
Upstream-Name: frame-rust
Source: https://github.com/aliumutidiz/frame-rust
License: MIT OR Apache-2.0

The Apache License, Version 2.0 is in /usr/share/common-licenses/Apache-2.0.
THIRD_PARTY_NOTICES.txt.gz describes third-party components; on Linux libmpv is not
bundled, it comes from the distribution's own package.

The MIT license follows.

COPYRIGHT
        cat "$REPO_DIR/LICENSE-MIT"
    } >"$doc/copyright"
    gzip -9n <"$REPO_DIR/THIRD_PARTY_NOTICES.txt" >"$doc/THIRD_PARTY_NOTICES.txt.gz"
    find "$usr" -type d -exec chmod 755 {} +
    find "$doc" "$usr/share/metainfo" -type f -exec chmod 644 {} +
}
