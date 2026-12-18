#!/usr/bin/env bash
#
# The Phase 3 browser acceptance, run against a real browser.
#
# WHAT IT PROVES
#
#   1. A real browser process is started and driven over the DevTools
#      Protocol.
#   2. The accessibility tree is the browser's own.
#   3. Clicking by reference really presses the element — the page's
#      JavaScript runs, which a scraper can never do.
#   4. Typing by reference really types into the field.
#   5. A reference that is not on the page is an error.
#
# USAGE
#
#     scripts/verify-phase3-browser.sh
#
# Needs: Chromium or Edge. Set ORION_BROWSER_PATH to point at one.

set -uo pipefail

ORION_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ORION_ROOT"

export LD_LIBRARY_PATH=""

# shellcheck source=scripts/rust-env.sh
source "$ORION_ROOT/scripts/rust-env.sh"
# shellcheck source=scripts/sysroot-env.sh
source "$ORION_ROOT/scripts/sysroot-env.sh"

echo "=== building the acceptance test ==="
( cd src-tauri && cargo build --tests -j 1 ) || exit 1

export LD_LIBRARY_PATH=""

if ! command -v chromium >/dev/null 2>&1 \
   && ! command -v google-chrome >/dev/null 2>&1 \
   && ! command -v chromium-browser >/dev/null 2>&1; then
  echo "RESULT: FAILED — no Chromium or Edge on this machine"
  exit 1
fi

# Chromium's own process sandbox is on by default. This container has no
# user namespaces, so Chromium refuses to start with it, and the
# escape hatch is explicit rather than automatic: turning a sandbox off
# without saying so would make "sandboxed browser" a claim rather than a
# fact. The profile isolation — Orion's own profile, never the user's —
# does not depend on this flag.
export ORION_BROWSER_NO_SANDBOX="${ORION_BROWSER_NO_SANDBOX:-1}"

echo
echo "=== driving a real browser ==="
ORION_LIVE_BROWSER=1 \
  cargo test --manifest-path src-tauri/Cargo.toml --test phase3_browser -j 1 -- --nocapture
STATUS=$?

echo
if [ "$STATUS" -eq 0 ]; then
  echo "RESULT: the browser is a browser."
else
  echo "RESULT: FAILED"
fi
exit "$STATUS"
