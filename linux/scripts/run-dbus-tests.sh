#!/usr/bin/env bash
# Runs the `#[ignore]`d D-Bus tests of `frame-desktop-host` against `dbus-mock-extension.py`.
# Must run inside a private session bus, which this script checks:
#
#   env -u WAYLAND_DISPLAY -u DISPLAY dbus-run-session -- linux/scripts/run-dbus-tests.sh
#
# Cases: no service, mock Version=1 (cursor reports arrive, drop joins the thread quickly), mock
# that refuses Register(), mock with Version=2. Each should print `test ... ok`.
set -uo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cd "$HERE/../.."
echo "private bus: ${DBUS_SESSION_BUS_ADDRESS:-<none>}"
case "${DBUS_SESSION_BUS_ADDRESS:-}" in
    unix:path=/tmp/dbus-*|unix:abstract=*) ;;
    *) echo "refusing: not a dbus-run-session bus" >&2; exit 2 ;;
esac
T=(cargo test -p frame-desktop-host --lib)
run() { "${T[@]}" "$1" -- --ignored --nocapture 2>&1 | grep -E 'test |result|drop took|panicked'; }
mock() { python3 "$HERE/dbus-mock-extension.py" "$@" & MOCK=$!; sleep 1; }
stop() { kill "$MOCK" 2>/dev/null; wait "$MOCK" 2>/dev/null; }

echo "== no service"; run missing_extension_is_reported_on_a_private_bus
mock 1;               echo "== mock v1"; run receives_cursor_reports_from_the_service; stop
mock 1 failregister;  echo "== mock Register fails"; run register_failure_is_reported; stop
mock 2;               echo "== mock v2"; run wrong_protocol_version_is_rejected; stop
