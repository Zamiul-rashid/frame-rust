#!/usr/bin/env bash
# Isolated headless GNOME Shell for frame-rust tests.
#
# Starts a private `gnome-shell --headless` on its own session bus, runtime dir and Wayland display so
# the real extension (and, optionally, a test-only helper extension) can be exercised without
# touching a live desktop session. Nothing is installed into ~/.local, no dconf is written and the
# running shell is never replaced.
#
#   headless-gnome.sh start NAME [--monitor WxH]... [--no-extension] [--no-helper]
#                     [--enable UUID]... [--enable-first UUID]...   # also enable installed
#                                          # extensions, after (or before) frame-rust's
#   headless-gnome.sh env    NAME        # print VAR=value lines for the isolated session
#   headless-gnome.sh run    NAME -- CMD...   # run CMD with the isolated bus, display and runtime dir
#   headless-gnome.sh helper NAME METHOD [ARG...]   # call a test-helper method (gdbus syntax for ARGs)
#   headless-gnome.sh stop   NAME
#
# NAME picks the state directory ($ROOT/headless-NAME) and the Wayland display `frame-NAME-0`. Use a
# different NAME for every concurrent run.
#
# ROOT is private to the invoking user: $FRAME_HEADLESS_ROOT if set, else "$XDG_RUNTIME_DIR/frame-headless"
# (a 0700 directory the user owns); with neither set the script refuses to run, so that `start`,
# `run` and `stop` always agree on the directory. ROOT must be an absolute path. The script creates
# ROOT with mode 700 and
# refuses to run if ROOT is a symlink or is not owned by the current user with mode 700, because the
# extensions and session-mode files in it are executed by the test shell.
#
# `DBUS_SYSTEM_BUS_ADDRESS` of the shell, of everything the private session bus activates and of
# `run` commands is a second private dbus-daemon (`$RUNTIME/system-bus`), never the real system
# bus: locking the test shell would otherwise write `LockedHint` on the live logind session.
# That bus has no services; `dbus-mock-system.py` can stand in for logind and UPower on it.
#
# Safety: every command that can open a Wayland or session-bus connection must go through `run`
# (or set WAYLAND_DISPLAY, XDG_RUNTIME_DIR and DBUS_SESSION_BUS_ADDRESS itself). `stop` only kills the
# recorded session PID (after checking that its command line names this display) and then the
# processes whose environment carries this run's private XDG_RUNTIME_DIR.

set -euo pipefail

if [[ -n "${FRAME_HEADLESS_ROOT:-}" ]]; then
    ROOT="$FRAME_HEADLESS_ROOT"
elif [[ -n "${XDG_RUNTIME_DIR:-}" ]]; then
    ROOT="$XDG_RUNTIME_DIR/frame-headless"
else
    echo "headless-gnome: set FRAME_HEADLESS_ROOT (or XDG_RUNTIME_DIR) so that every command finds the same session directory" >&2
    exit 1
fi
if [[ "$ROOT" != /* ]]; then
    echo "headless-gnome: the root directory must be an absolute path (got '$ROOT')" >&2
    exit 1
fi
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
LINUX_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
EXT_UUID="frame-rust@zamiul-rashid.github.io"
EXT_SRC="$LINUX_DIR/gnome-shell-extension/$EXT_UUID"
HELPER_UUID="frame-rust-test-helper@local"
HELPER_SRC="$SCRIPT_DIR/test-helper-extension/$HELPER_UUID"

die() { echo "headless-gnome: $*" >&2; exit 1; }

# Creates ROOT (mode 700) when missing and refuses anything that is not a private directory of ours.
secure_root() {
    [[ -L "$ROOT" ]] && die "$ROOT is a symlink; refusing to use it"
    if [[ ! -e "$ROOT" ]]; then
        [[ -d "$(dirname "$ROOT")" ]] || die "parent of $ROOT does not exist"
        mkdir -m 700 "$ROOT" || die "cannot create $ROOT"
    fi
    [[ -d "$ROOT" ]] || die "$ROOT is not a directory"
    [[ "$(stat -c '%u:%a' "$ROOT")" == "$(id -u):700" ]] ||
        die "$ROOT must be owned by uid $(id -u) with mode 700 (found $(stat -c '%u:%a' "$ROOT"))"
}

need_name() {
    [[ -n "${1:-}" ]] || die "missing NAME"
    [[ "$1" =~ ^[A-Za-z0-9_]+$ ]] || die "NAME must match [A-Za-z0-9_]+"
    # The Wayland socket path (inside the runtime dir) must stay under the 108-byte sun_path limit.
    ((${#1} <= 24)) || die "NAME must be at most 24 characters"
}

paths() {
    NAME="$1"
    secure_root
    DIR="$ROOT/headless-$NAME"
    ENVDIR="$DIR/env"
    DISPLAY_NAME="frame-$NAME-0"
    RUNTIME="$ENVDIR/runtime"
    PIDFILE="$DIR/session.pid"
}

# Processes of this run: environment has our private runtime dir.
session_pids() {
    local p
    for p in $(pgrep -u "$(id -u)" 2>/dev/null || true); do
        if { tr '\0' '\n' <"/proc/$p/environ"; } 2>/dev/null | grep -qx "XDG_RUNTIME_DIR=$RUNTIME"; then
            echo "$p"
        fi
    done
}

bus_address() {
    local p addr
    for p in $(session_pids); do
        addr="$({ tr '\0' '\n' <"/proc/$p/environ"; } 2>/dev/null | sed -n 's/^DBUS_SESSION_BUS_ADDRESS=//p' | head -1)"
        if [[ -n "$addr" ]]; then
            echo "$addr"
            return 0
        fi
    done
    return 1
}

# Runs CMD with only the isolated connection variables pointing at this run.
in_session() {
    local addr
    addr="$(bus_address)" || die "no running session for $NAME (start it first)"
    # The client gets a throw-away HOME and an in-memory GSettings backend, never the live ones.
    # `WAYLAND_SOCKET` wins over `WAYLAND_DISPLAY` in libwayland, so an inherited one would reach the
    # live compositor: always unset it.
    env -u DISPLAY -u WAYLAND_SOCKET WAYLAND_DISPLAY="$DISPLAY_NAME" XDG_RUNTIME_DIR="$RUNTIME" \
        XDG_CURRENT_DESKTOP=GNOME \
        DBUS_SESSION_BUS_ADDRESS="$addr" DBUS_SYSTEM_BUS_ADDRESS="unix:path=$RUNTIME/system-bus" HOME="$ENVDIR/home" XDG_CONFIG_HOME="$ENVDIR/config" \
        XDG_CACHE_HOME="$ENVDIR/cache" XDG_DATA_HOME="$ENVDIR/userdata" GSETTINGS_BACKEND=memory "$@"
}

cmd_start() {
    need_name "${1:-}"
    paths "$1"
    shift
    local monitors=() with_ext=1 with_helper=1 first=() extra=()
    while (($#)); do
        case "$1" in
            --monitor) monitors+=("${2:?--monitor needs WxH}"); shift 2 ;;
            --no-extension) with_ext=0; shift ;;
            --no-helper) with_helper=0; shift ;;
            --enable) extra+=("\"${2:?--enable needs a UUID}\""); shift 2 ;;
            --enable-first) first+=("\"${2:?--enable-first needs a UUID}\""); shift 2 ;;
            *) die "unknown option $1" ;;
        esac
    done
    ((${#monitors[@]})) || monitors=("1920x1080")
    if [[ -f "$PIDFILE" ]] && kill -0 "$(cat "$PIDFILE")" 2>/dev/null; then
        die "$NAME is already running (pid $(cat "$PIDFILE"))"
    fi
    command -v gnome-shell >/dev/null || die "gnome-shell not found"
    [[ -d "$EXT_SRC" ]] || die "extension source missing: $EXT_SRC"

    # Only ever delete the env directory of this run, inside the verified private root.
    [[ ! -L "$DIR" && ! -L "$ENVDIR" ]] || die "$DIR or $ENVDIR is a symlink; refusing"
    [[ "$ENVDIR" == "$ROOT"/headless-*/env ]] || die "unexpected env directory $ENVDIR"
    rm -rf -- "$ENVDIR"
    mkdir -p -m 700 "$DIR"
    mkdir -p "$ENVDIR"/{home,config,userdata,cache,runtime} \
        "$ENVDIR/data/gnome-shell/modes" "$ENVDIR/data/gnome-shell/extensions" "$DIR/shots" "$DIR/logs"
    chmod 700 "$RUNTIME"
    mkdir -p "$ENVDIR/home/Desktop"

    local enabled=("${first[@]}")
    if ((with_ext)); then
        ln -s "$EXT_SRC" "$ENVDIR/data/gnome-shell/extensions/$EXT_UUID"
        enabled+=("\"$EXT_UUID\"")
    fi
    if ((with_helper)); then
        ln -s "$HELPER_SRC" "$ENVDIR/data/gnome-shell/extensions/$HELPER_UUID"
        enabled+=("\"$HELPER_UUID\"")
    fi
    enabled+=("${extra[@]}")
    local list
    list="$(IFS=,; echo "${enabled[*]:-}")"
    # Session modes are read only from the system data dirs, hence XDG_DATA_DIRS below.
    printf '{"parentMode": "user", "enabledExtensions": [%s]}\n' "$list" \
        >"$ENVDIR/data/gnome-shell/modes/frame-headless-$NAME.json"

    local vm=()
    local m
    for m in "${monitors[@]}"; do vm+=(--virtual-monitor "$m"); done

    # `env -i`: nothing from the live session leaks in. A stale gnome-shell-disable-extensions
    # file would make the shell skip extensions.
    rm -f "$RUNTIME/gnome-shell-disable-extensions"
    (
        cd "$DIR"
        setsid env -i PATH=/usr/bin:/bin HOME="$ENVDIR/home" XDG_CONFIG_HOME="$ENVDIR/config" \
            XDG_DATA_HOME="$ENVDIR/userdata" XDG_DATA_DIRS="$ENVDIR/data:/usr/share" \
            XDG_CACHE_HOME="$ENVDIR/cache" XDG_RUNTIME_DIR="$RUNTIME" GSETTINGS_BACKEND=memory \
            DBUS_SYSTEM_BUS_ADDRESS="unix:path=$RUNTIME/system-bus" \
            dbus-run-session -- sh -c \
            'dbus-daemon --session --fork --address="$DBUS_SYSTEM_BUS_ADDRESS" && exec gnome-shell "$@"' \
            gnome-shell --headless "${vm[@]}" \
            --wayland-display="$DISPLAY_NAME" --mode="frame-headless-$NAME" \
            >"$DIR/logs/shell.log" 2>&1 &
        echo $! >"$PIDFILE"
    )

    local i
    for i in $(seq 1 60); do
        if bus_address >/dev/null 2>&1 && in_session gdbus call --session --dest org.freedesktop.DBus \
            --object-path /org/freedesktop/DBus --method org.freedesktop.DBus.NameHasOwner \
            local.FrameRustTestHelper 2>/dev/null | grep -q true; then
            break
        fi
        if ((!with_helper)) && bus_address >/dev/null 2>&1 && ((i > 12)); then break; fi
        sleep 1
    done
    if ((with_helper)); then
        # The headless shell starts in the overview.
        in_session gdbus call --session --dest local.FrameRustTestHelper \
            --object-path /local/FrameRustTestHelper --method local.FrameRustTestHelper.HideOverview >/dev/null
    fi
    echo "started $NAME (session pid $(cat "$PIDFILE"))"
    cmd_env "$NAME"
}

cmd_env() {
    need_name "${1:-}"
    paths "$1"
    local addr
    addr="$(bus_address)" || die "no running session for $NAME"
    echo "WAYLAND_DISPLAY=$DISPLAY_NAME"
    echo "XDG_RUNTIME_DIR=$RUNTIME"
    echo "DBUS_SESSION_BUS_ADDRESS=$addr"
    echo "SHOTS_DIR=$DIR/shots"
    echo "SHELL_LOG=$DIR/logs/shell.log"
}

cmd_run() {
    need_name "${1:-}"
    paths "$1"
    shift
    [[ "${1:-}" == "--" ]] && shift
    (($#)) || die "run needs a command"
    in_session "$@"
}

cmd_helper() {
    need_name "${1:-}"
    paths "$1"
    local method="${2:?helper METHOD}"
    shift 2
    in_session gdbus call --session --dest local.FrameRustTestHelper \
        --object-path /local/FrameRustTestHelper --method "local.FrameRustTestHelper.$method" "$@"
}

cmd_stop() {
    need_name "${1:-}"
    paths "$1"
    if [[ -f "$PIDFILE" ]]; then
        local pid
        pid="$(cat "$PIDFILE")"
        if [[ -d "/proc/$pid" ]] && tr '\0' ' ' <"/proc/$pid/cmdline" | grep -q -- "--wayland-display=$DISPLAY_NAME"; then
            kill "$pid" 2>/dev/null || true
        elif [[ -d "/proc/$pid" ]]; then
            echo "pid $pid does not belong to $DISPLAY_NAME, not touching it" >&2
        fi
        sleep 2
    fi
    local sig p
    for sig in TERM KILL; do
        for p in $(session_pids); do kill "-$sig" "$p" 2>/dev/null || true; done
        sleep 2
    done
    rm -f "$PIDFILE" "$RUNTIME/system-bus" "$RUNTIME/gnome-shell-disable-extensions" "$RUNTIME/$DISPLAY_NAME" "$RUNTIME/$DISPLAY_NAME.lock"
    echo "stopped $NAME (remaining processes: $(session_pids | wc -l))"
}

case "${1:-}" in
    start) shift; cmd_start "$@" ;;
    env) shift; cmd_env "$@" ;;
    run) shift; cmd_run "$@" ;;
    helper) shift; cmd_helper "$@" ;;
    stop) shift; cmd_stop "$@" ;;
    *) sed -n '2,24p' "$0"; exit 2 ;;
esac
