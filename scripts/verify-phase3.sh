#!/usr/bin/env bash
#
# The Phase 3 acceptance, run against two real desktops.
#
# WHAT IT PROVES
#
#   1. A real window gives a real tree — the application's own window
#      title, its own elements, its own geometry.
#   2. Two different desktops give two different snapshots.
#   3. An element can be acted on *by reference*, through the platform's
#      own accessibility API — not by coordinates.
#   4. A reference to something that is not there is an error, not a
#      click somewhere else.
#
# WHY TWO DESKTOPS AND NOT TWO WINDOWS
#
# "Two different desktops produce different snapshots" is the claim that
# the old implementation failed: it returned the same hardcoded
# three-window tree on every Linux and macOS machine, so every snapshot
# was byte-identical. Opening a second window on one desktop shows that
# the snapshot follows the desktop's state; starting a *second, entirely
# separate* desktop shows that it follows the desktop itself. Both are
# checked here.
#
# Each desktop is a separate X server with its own D-Bus session and its
# own accessibility bus, so they are genuinely independent.
#
# USAGE
#
#     scripts/verify-phase3.sh
#
# Needs: Xvfb, dbus, at-spi-bus-launcher, at-spi2-registryd, zenity.

set -uo pipefail

ORION_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ORION_ROOT"

# shellcheck source=scripts/rust-env.sh
source "$ORION_ROOT/scripts/rust-env.sh"
# shellcheck source=scripts/sysroot-env.sh
source "$ORION_ROOT/scripts/sysroot-env.sh"

WORK="${ORION_PHASE3_WORK:-/tmp/orion-phase3}"
mkdir -p "$WORK"

XVFB_PIDS=()
DBUS_PIDS=()
APP_PIDS=()

cleanup() {
  for p in "${APP_PIDS[@]}" "${DBUS_PIDS[@]}" "${XVFB_PIDS[@]}"; do
    kill "$p" 2>/dev/null
  done
  # No `wait` here: a background job that ignores SIGTERM would
  # otherwise hold the script open forever.
  sleep 1
}
trap cleanup EXIT

# start_desktop <display-number> <session-tag>
#
# Starts an X server, a D-Bus session, and an accessibility bus, and
# leaves them running. The environment it creates is printed as shell
# assignments so the caller can use it.
start_desktop() {
  local display=":$1"
  local tag="$2"
  local runtime="$WORK/runtime-$tag"
  mkdir -p "$runtime"
  chmod 700 "$runtime"

  Xvfb "$display" -screen 0 1920x1080x24 -nolisten tcp >"$WORK/xvfb-$tag.log" 2>&1 &
  XVFB_PIDS+=($!)
  sleep 2

  # Each desktop gets its own session bus, so they do not share an
  # accessibility bus either.
  local bus_out
  bus_out="$(dbus-launch --sh-syntax)" || {
    echo "could not start a session bus" >&2
    return 1
  }
  # shellcheck disable=SC1090
  eval "$bus_out"
  export DBUS_SESSION_BUS_ADDRESS
  export DBUS_SESSION_BUS_PID="${DBUS_SESSION_BUS_PID:-}"
  DBUS_PIDS+=("${DBUS_SESSION_BUS_PID:-}")

  export XDG_RUNTIME_DIR="$runtime"
  /usr/libexec/at-spi-bus-launcher --launch-immediately >"$WORK/atspi-bus-$tag.log" 2>&1 &
  sleep 1
  /usr/libexec/at-spi2-registryd >"$WORK/atspi-reg-$tag.log" 2>&1 &
  sleep 1

  export DISPLAY="$display"
}

echo "=== building the acceptance test ==="
( cd src-tauri && cargo build --tests -j 1 ) || exit 1

# The build sysroot's library path leaks into the host's dbus-launch and
# breaks it ("LIBDBUS_PRIVATE_1.16.6 not found"). The build is done by
# now, so it can go.
export LD_LIBRARY_PATH=""

# --- desktop one -----------------------------------------------------------
echo
echo "=== desktop one ==="
start_desktop 99 one

zenity --entry --title="Orion Phase 3 Probe" --entry-text="hello" \
       --ok-label="Accept" --cancel-label="Dismiss" >"$WORK/zenity-one.out" 2>&1 &
APP_PIDS+=($!)
sleep 5

ORION_LIVE_DESKTOP=1 \
ORION_LIVE_EXPECT_WINDOW="Orion Phase 3 Probe" \
ORION_LIVE_EXPECT_VALUE="hello" \
ORION_LIVE_SNAPSHOT_OUT="$WORK/snapshot-one.txt" \
  cargo test --manifest-path src-tauri/Cargo.toml --test phase3_accessibility -j 1 -- --nocapture
STATUS=$?

# --- desktop two -----------------------------------------------------------
echo
echo "=== desktop two (a different desktop entirely) ==="
start_desktop 98 two

zenity --entry --title="Second Desktop" --entry-text="different" \
       --ok-label="Okay" --cancel-label="Cancel" >"$WORK/zenity-two.out" 2>&1 &
APP_PIDS+=($!)
sleep 5

ORION_LIVE_DESKTOP=1 \
ORION_LIVE_EXPECT_WINDOW="Second Desktop" \
ORION_LIVE_EXPECT_VALUE="different" \
ORION_LIVE_SNAPSHOT_OUT="$WORK/snapshot-two.txt" \
  cargo test --manifest-path src-tauri/Cargo.toml --test phase3_accessibility -j 1 -- --nocapture
STATUS=$((STATUS + $?))

# --- the two desktops must differ ------------------------------------------
echo
echo "=== the two desktops must not produce the same snapshot ==="
if [ ! -s "$WORK/snapshot-one.txt" ] || [ ! -s "$WORK/snapshot-two.txt" ]; then
  echo "RESULT: FAILED — a snapshot was not written"
  exit 1
fi
if cmp -s "$WORK/snapshot-one.txt" "$WORK/snapshot-two.txt"; then
  echo "RESULT: FAILED — the two desktops produced identical snapshots"
  diff "$WORK/snapshot-one.txt" "$WORK/snapshot-two.txt" | head -20
  exit 1
fi
echo "    desktop one: $(wc -l <"$WORK/snapshot-one.txt") lines"
echo "    desktop two: $(wc -l <"$WORK/snapshot-two.txt") lines"
echo "    they differ. Good."

echo
if [ "$STATUS" -eq 0 ]; then
  echo "RESULT: the platform can really be seen, and really acted on."
else
  echo "RESULT: FAILED"
fi
exit "$STATUS"
