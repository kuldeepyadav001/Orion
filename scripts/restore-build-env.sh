#!/usr/bin/env bash
#
# Restore the build environment after a container reset.
#
# WHY THIS EXISTS
#
# The sandbox container is recreated between sessions, but the Rust
# toolchain, the cargo registry and the Debian sysroot live outside
# $HOME (see scripts/rust-env.sh) — so a reset takes them with it, while
# the repository itself survives. Without this script the first `cargo`
# invocation of every session fails with "command not found", and the
# failure looks like a broken repository rather than a missing toolchain.
#
# What it installs:
#
#   1. the pinned Rust toolchain (rust-toolchain.toml: 1.100.1) with
#      rustfmt and clippy, into $ORION_BUILD_ROOT/cargo;
#   2. the Debian sysroot the Tauri crate links against, into
#      $ORION_BUILD_ROOT/sysroot, via scripts/setup-sysroot.sh;
#   3. the runtime pieces the *live* Phase 3 harnesses need: Xvfb,
#      D-Bus, AT-SPI, Zenity (an AT-SPI-capable desktop app to aim at),
#      pyatspi (the reference probe) and Chromium (the real browser).
#
# USAGE
#     ./scripts/restore-build-env.sh
#
# It is idempotent: anything already present is left alone.

set -euo pipefail

export ORION_BUILD_ROOT="${ORION_BUILD_ROOT:-/usr/local/orion-build}"
export CARGO_HOME="${CARGO_HOME:-$ORION_BUILD_ROOT/cargo}"
export RUSTUP_HOME="${RUSTUP_HOME:-$CARGO_HOME/.rustup}"

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

echo "== 1/3 system packages =="
if command -v apt-get >/dev/null 2>&1; then
  sudo apt-get update -qq
  # NOTE: `at-spi2-atk` does not exist in Debian 13 (trixie) — the ATK
  # bridge moved into `at-spi2-core` — so asking for it fails the whole
  # transaction and leaves nothing installed. `at-spi2-core` is the
  # package that actually provides the accessibility bus and registry.
  sudo DEBIAN_FRONTEND=noninteractive apt-get install -y -qq \
    xvfb dbus dbus-x11 at-spi2-core python3-pyatspi \
    zenity chromium chromium-common ca-certificates
else
  echo "   (no apt-get; skipping)"
fi

echo "== 2/3 rust toolchain =="
if [ ! -x "$CARGO_HOME/bin/cargo" ]; then
  mkdir -p "$CARGO_HOME"
  curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs \
    | sh -s -- -y --no-modify-path --profile minimal \
        --default-toolchain "$(sed -n 's/^channel = "\(.*\)"/\1/p' "$ROOT/rust-toolchain.toml" | head -1)"
else
  echo "   (already installed)"
fi

# The pinned toolchain and its components.
"$CARGO_HOME/bin/rustup" toolchain install "$(sed -n 's/^channel = "\(.*\)"/\1/p' "$ROOT/rust-toolchain.toml" | head -1)" \
  --profile minimal --component rustfmt --component clippy
"$CARGO_HOME/bin/rustup" default "$(sed -n 's/^channel = "\(.*\)"/\1/p' "$ROOT/rust-toolchain.toml" | head -1)"

echo "== 3/3 debian sysroot =="
if [ ! -d "$ORION_BUILD_ROOT/sysroot/root/usr/lib/x86_64-linux-gnu/pkgconfig" ]; then
  ORION_BUILD_ROOT="$ORION_BUILD_ROOT" "$ROOT/scripts/setup-sysroot.sh"
else
  echo "   (already present)"
fi

# The webview's helper processes — the network process, the web process,
# the GPU process — are looked up at a path baked into the WebKit
# library, not one the environment can move. The library asks for
# `/usr/lib/x86_64-linux-gnu/webkit2gtk-4.1/`, and the helpers live in
# the sysroot. Without them the application starts and then dies with
# "Unable to spawn a new child process".
HELPERS_SRC="$ORION_BUILD_ROOT/sysroot/root/usr/lib/x86_64-linux-gnu/webkit2gtk-4.1"
HELPERS_DST="/usr/lib/x86_64-linux-gnu/webkit2gtk-4.1"
if [ -d "$HELPERS_SRC" ] && [ ! -x "$HELPERS_DST/WebKitNetworkProcess" ]; then
  echo "== installing the webview helper processes =="
  if sudo -n true 2>/dev/null; then
    sudo -n mkdir -p "$HELPERS_DST"
    sudo -n cp -a "$HELPERS_SRC/." "$HELPERS_DST/"
  else
    echo "   WARNING: could not install them (sudo unavailable);"
    echo "            scripts/verify-phase3-app.sh will report this."
  fi
fi

echo
echo "Build environment restored."
echo "  source scripts/rust-env.sh"
echo "  source scripts/sysroot-env.sh"

# The git remote goes in the same breath. `.git/config` is a credential
# path, so the workspace snapshot drops it; without this the repository
# comes back from a reset with no memory of where to push to.
echo
"$ROOT/scripts/restore-git-remote.sh" || true
