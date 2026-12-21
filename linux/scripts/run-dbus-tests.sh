#!/usr/bin/env bash
# Runs the `#[ignore]`d D-Bus tests of `frame-desktop-host` against `dbus-mock-extension.py`.
# Must run inside a private session bus, which this script checks:
#
#   env -u WAYLAND_DISPLAY -u DISPLAY dbus-run-session -- linux/scripts/run-dbus-tests.sh
#
# The private bus also stands in for the system bus, with `dbus-mock-system.py` as logind,
# UPower and power-profiles-daemon.
#
# Cases: no service, window state, system services absent / changing, mock Version=1 (cursor reports arrive, drop joins the thread quickly), mock
# that refuses Register(), mock with Version=2. Each should print `test ... ok`.
set -uo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cd "$HERE/../.."
echo "private bus: ${DBUS_SESSION_BUS_ADDRESS:-<none>}"
case "${DBUS_SESSION_BUS_ADDRESS:-}" in
    unix:path=/tmp/dbus-*|unix:abstract=*) ;;
    *) echo "refusing: not a dbus-run-session bus" >&2; exit 2 ;;
esac
export DBUS_SYSTEM_BUS_ADDRESS="$DBUS_SESSION_BUS_ADDRESS"
T=(cargo test -p frame-desktop-host --lib)
run() { "${T[@]}" "$1" -- --ignored --nocapture 2>&1 | grep -E 'test |result|drop took|panicked'; }
mock() { python3 "$HERE/dbus-mock-extension.py" "$@" & MOCK=$!; sleep 1; }
stop() { kill "$MOCK" 2>/dev/null; wait "$MOCK" 2>/dev/null; }

echo "== no service"; run missing_extension_is_reported_on_a_private_bus
mock 1;               echo "== mock v1"; run receives_cursor_reports_from_the_service
                      echo "== extension without window state"; run old_extension_connects_without_window_state; stop
mock 1 state;         echo "== window state"; run window_state_is_read_and_followed; stop
mock 1 state 1;       echo "== older state version"; run other_state_version_connects_without_window_state; stop
mock 1 state 3;       echo "== newer state version"; run other_state_version_connects_without_window_state; stop
mock 1 failregister;  echo "== mock Register fails"; run register_failure_is_reported; stop
mock 2;               echo "== mock v2"; run wrong_protocol_version_is_rejected; stop
mock 1 mute;          echo "== mute extension"; run a_silent_extension_is_an_error_not_a_hang; stop
for t in shutdown_does_not_wait_for_a_stuck_registration an_unanswered_call_is_retried \
         an_extension_vanishing_mid_call_is_picked_up_again \
         quick_owner_changes_end_with_the_state_restored; do
    mock 1 flaky;     echo "== flaky extension: $t"; run "$t"; stop
done

echo "== no system services"; run absent_services_are_neutral
python3 "$HERE/dbus-mock-system.py" & MOCK=$!; sleep 1
echo "== mock logind/UPower"; run follows_lock_and_power_changes_of_the_mock; stop
python3 "$HERE/dbus-mock-system.py" & MOCK=$!; sleep 1
echo "== XDG_SESSION_ID names an SSH session"
XDG_SESSION_ID=tty run follows_lock_and_power_changes_of_the_mock; stop
FRAME_MOCK_STUCK=1 python3 "$HERE/dbus-mock-system.py" & MOCK=$!; sleep 1
echo "== UPower never answers"; run a_stuck_service_does_not_delay_the_lock; stop
true # the last `wait` on a killed mock would otherwise set the exit status
