#!/usr/bin/env bash
#
# The full verification gate.
#
# Runs everything CI runs, in the order that fails fastest, and prints a
# single verdict at the end. Exits non-zero if any gate fails.
#
# Usage:
#   ./scripts/verify-all.sh

set -uo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

source scripts/rust-env.sh
source scripts/sysroot-env.sh

FAILED=()

step() {
  local name="$1"; shift
  printf '\n\033[1m=== %s ===\033[0m\n' "$name"
  if "$@"; then
    printf '\033[32m  PASS\033[0m: %s\n' "$name"
  else
    printf '\033[31m  FAIL\033[0m: %s\n' "$name"
    FAILED+=("$name")
  fi
}

fmt() { (cd src-tauri && cargo fmt --all -- --check); }
clippy() { (cd src-tauri && cargo clippy --locked --all-targets -- -D warnings); }
rust_tests() { (cd src-tauri && cargo test --locked --all); }
js_tests() { node scripts/test-suite.mjs; }
lint() { npm run lint; }
ipc() { node scripts/check-ipc.mjs; }
frontend() { npm run build; }
# `cargo-audit` is not a project dependency, so it lives outside the tree.
# The install directory is added to PATH if it is there; if the tool is not
# installed at all, the gate says so instead of failing with a confusing
# "no such command".
audit() {
  if [ -x /usr/local/orion-build/audit-tools/bin/cargo-audit ]; then
    PATH="/usr/local/orion-build/audit-tools/bin:$PATH"
    export PATH
  fi
  if ! command -v cargo-audit >/dev/null 2>&1; then
    echo "cargo-audit is not installed; run: cargo install cargo-audit --locked --root /usr/local/orion-build/audit-tools"
    return 2
  fi
  (cd src-tauri && cargo audit)
}
locked() { (cd src-tauri && cargo metadata --locked --format-version 1 >/dev/null); }

# The Phase 3 live gates need a display server, an accessibility bus, a
# browser and a webview. Where those are missing, the gate says so and
# passes — it does not silently look like it ran.
phase3_desktop() { ./scripts/verify-phase3.sh; }
phase3_browser() { ./scripts/verify-phase3-browser.sh; }
phase3_app()     { ./scripts/verify-phase3-app.sh; }

have() { command -v "$1" >/dev/null 2>&1; }

live_gate() {
  local name="$1"; shift
  local missing=()
  for tool in "$@"; do
    have "$tool" || missing+=("$tool")
  done
  if [ ${#missing[@]} -gt 0 ]; then
    echo "skipped: ${missing[*]} not installed"
    return 0
  fi
  printf '\n\033[1m=== %s ===\033[0m\n' "$name"
  if "$@"; then
    printf '\033[32m  PASS\033[0m: %s\n' "$name"
  else
    printf '\033[31m  FAIL\033[0m: %s\n' "$name"
    FAILED+=("$name")
  fi
}

step "rustfmt"            fmt
step "clippy (-D warnings)" clippy
step "Rust tests"         rust_tests
step "JS suite"           js_tests
step "oxlint"             lint
step "IPC contract"       ipc
step "frontend build"     frontend
step "cargo audit"        audit
step "locked metadata"    locked

live_gate "Phase 3: two real desktops" phase3_desktop Xvfb dbus-launch zenity
live_gate "Phase 3: a real browser"    phase3_browser chromium chromium-browser google-chrome
live_gate "Phase 3: the application"   phase3_app Xvfb dbus-launch zenity npm

printf '\n============================================================\n'
if [ ${#FAILED[@]} -eq 0 ]; then
  printf '\033[32mALL GATES PASSED\033[0m\n'
  exit 0
fi
printf '\033[31mFAILED GATES: %s\033[0m\n' "${FAILED[*]}"
exit 1
