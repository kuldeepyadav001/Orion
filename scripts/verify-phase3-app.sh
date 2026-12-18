#!/usr/bin/env bash
#
# The Phase 3 application-layer acceptance.
#
# WHAT IT PROVES
#
#   1. The application's own command list drives a real browser: a page
#      is navigated, a button is pressed by reference, and text is typed
#      into a field — each through the IPC boundary, the capability
#      broker, the confirmation ticket the user answers, and the
#      executor.
#   2. The application's own command list drives a real desktop: a
#      control the platform's accessibility API named is pressed by its
#      reference, with no coordinates anywhere.
#   3. The real application binary starts, loads the real frontend and
#      stays up.
#
# WHY IT IS A SEPARATE SCRIPT
#
# The unit and integration suites run without a display and without a
# browser, so they cannot say anything about the machine. This script
# provides the machine: an X server with its own accessibility bus, a
# desktop application to aim at, and Chromium.
#
# USAGE
#
#     scripts/verify-phase3-app.sh
#
# Needs: Xvfb, dbus, at-spi-bus-launcher, at-spi2-registryd, zenity,
# chromium, node (for the frontend dev server).

set -uo pipefail

ORION_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ORION_ROOT"

# shellcheck source=scripts/rust-env.sh
source "$ORION_ROOT/scripts/rust-env.sh"
# shellcheck source=scripts/sysroot-env.sh
source "$ORION_ROOT/scripts/sysroot-env.sh"

WORK="${ORION_PHASE3_APP_WORK:-/tmp/orion-phase3-app}"
mkdir -p "$WORK"

XVFB_PIDS=()
DBUS_PIDS=()
APP_PIDS=()

cleanup() {
  for p in "${APP_PIDS[@]}" "${DBUS_PIDS[@]}" "${XVFB_PIDS[@]}"; do
    kill "$p" 2>/dev/null
  done
  # The dev server is started in its own process group, because `npm
  # run dev` starts node as a child: killing npm alone leaves node
  # holding the port. Only the group this script started is killed —
  # a dev server that was already running belongs to whoever started
  # it.
  if [ -n "${VITE_PGID:-}" ]; then
    kill -- "-$VITE_PGID" 2>/dev/null
  fi
  sleep 1
  for p in "${APP_PIDS[@]}" "${DBUS_PIDS[@]}" "${XVFB_PIDS[@]}"; do
    kill -9 "$p" 2>/dev/null
  done
  if [ -n "${VITE_PGID:-}" ]; then
    kill -9 -- "-$VITE_PGID" 2>/dev/null
  fi
  # No `wait` here: a background job that ignores SIGTERM would
  # otherwise hold the script open forever.
  sleep 1
}
trap cleanup EXIT

# start_desktop <display-number> <session-tag>
#
# Starts an X server, a D-Bus session, and an accessibility bus, and
# leaves them running.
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

echo "=== building ==="
( cd src-tauri && cargo build --locked --no-default-features --features tauri-glue -j 1 ) || exit 1
( cd src-tauri && cargo build --locked --tests -j 1 ) || exit 1

# The build sysroot's library path leaks into the host's dbus-launch and
# breaks it ("LIBDBUS_PRIVATE_1.16.6 not found"). The build is done by
# now, so it can go.
export LD_LIBRARY_PATH=""

# The application is linked against the webview libraries in the sysroot,
# so it needs that path back — but only for the application itself, and
# only the libraries it was actually linked against.
SYSROOT_LIBS="/usr/local/orion-build/sysroot/root/usr/lib/x86_64-linux-gnu"

# --- the desktop -----------------------------------------------------------
echo
echo "=== a real desktop ==="
start_desktop 97 app || exit 1

zenity --entry --title="Orion Phase 3 Probe" --entry-text="hello" \
       --ok-label="Accept" --cancel-label="Dismiss" >"$WORK/zenity.out" 2>&1 &
APP_PIDS+=($!)
sleep 5

ORION_LIVE_BROWSER=1 \
ORION_LIVE_DESKTOP=1 \
ORION_LIVE_EXPECT_WINDOW="Orion Phase 3 Probe" \
  cargo test --manifest-path src-tauri/Cargo.toml --test phase3_app_commands -j 1 -- --nocapture
STATUS=$?

# --- the real application --------------------------------------------------
echo
echo "=== the real application ==="

# The frontend dev server: the application loads its webview from here.
# A second one cannot bind the same port, so an existing server is
# reused rather than fought with.
if curl -sSf -o /dev/null --max-time 4 http://localhost:1420/ 2>/dev/null; then
  echo "    reusing the frontend dev server already on port 1420"
else
  # Its own process group, so the whole tree can be killed later.
  setsid npm run dev >"$WORK/vite.log" 2>&1 &
  VITE_PGID=$!
  sleep 8
fi

if ! curl -sSf -o /dev/null http://localhost:1420/; then
  echo "RESULT: FAILED — the frontend dev server did not come up"
  tail -20 "$WORK/vite.log"
  exit 1
fi
echo "    the frontend dev server is serving the real frontend"

# The application's webview is WebKitGTK, which needs software
# rendering on an X server with no GPU.
export WEBKIT_DISABLE_COMPOSITING_MODE=1
export WEBKIT_DISABLE_DMABUF_RENDERER=1
export GDK_BACKEND=x11

# The webview's helper processes (the network process, the web process,
# the GPU process) are looked up at a path baked into the library, not
# at one the environment can move: the library asks for
# `/usr/lib/x86_64-linux-gnu/webkit2gtk-4.1/`. The helpers themselves
# live in the sysroot the app was linked against, so they are installed
# where the library will look for them.
HELPERS_SRC="/usr/local/orion-build/sysroot/root/usr/lib/x86_64-linux-gnu/webkit2gtk-4.1"
HELPERS_DST="/usr/lib/x86_64-linux-gnu/webkit2gtk-4.1"
if [ ! -x "$HELPERS_DST/WebKitNetworkProcess" ]; then
  if sudo -n true 2>/dev/null; then
    sudo -n mkdir -p "$HELPERS_DST"
    sudo -n cp -a "$HELPERS_SRC/." "$HELPERS_DST/"
    echo "    installed the webview helper processes into $HELPERS_DST"
  else
    echo "RESULT: FAILED — the webview helper processes are missing and sudo is unavailable"
    exit 1
  fi
fi

export WEBKIT_EXEC_PATH="$HELPERS_DST"
export WEBKIT_HELPERS_DIR="$HELPERS_DST"
export WEBKIT_INJECTED_BUNDLE_PATH="$HELPERS_DST/injected-bundle"

LD_LIBRARY_PATH="$SYSROOT_LIBS" \
  ./src-tauri/target/debug/orion >"$WORK/orion.log" 2>&1 &
ORION_PID=$!
APP_PIDS+=($ORION_PID)
sleep 12

if ! kill -0 "$ORION_PID" 2>/dev/null; then
  echo "RESULT: FAILED — the application exited"
  tail -40 "$WORK/orion.log"
  exit 1
fi
echo "    the application is running"

# Starting is not the same as loading. The webview's contents are
# exposed through the platform's own accessibility API, so the tree can
# be read and checked for the text that only the real frontend has.
#
# The tree is polled rather than read once: the webview fetches the
# page, renders it, and only then exposes it, and on a loaded machine
# that takes longer than the application's own start-up.
TREE_OK=0
for _ in $(seq 1 30); do
  if /usr/bin/python3 "$ORION_ROOT/scripts/read-app-tree.py" "Orion" "Send message" \
       >"$WORK/app-tree.txt" 2>"$WORK/app-tree.err"; then
    TREE_OK=1
    break
  fi
  sleep 2
done

if [ "$TREE_OK" -eq 1 ]; then
  echo "    the application loaded the real frontend"
  head -12 "$WORK/app-tree.txt" | sed 's/^/      /'
else
  echo "RESULT: FAILED — the application did not load the frontend"
  cat "$WORK/app-tree.err"
  tail -40 "$WORK/orion.log"
  kill "$ORION_PID" 2>/dev/null
  exit 1
fi

kill "$ORION_PID" 2>/dev/null

echo
if [ "$STATUS" -eq 0 ]; then
  echo "RESULT: the application acts on the real machine, through the real commands."
else
  echo "RESULT: FAILED"
fi
exit "$STATUS"
