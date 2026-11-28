#!/usr/bin/env bash
#
# Build the Linux desktop bundles for Orion (Milestone 6).
#
# Outputs:
#   src-tauri/target/<profile>/bundle/deb/Orion_<version>_amd64.deb
#   src-tauri/target/<profile>/bundle/appimage/Orion_<version>_amd64.AppImage
#
# Usage: ./scripts/build-linux-bundle.sh [--debug]
#
# WHY THIS IS A SEPARATE SCRIPT
# ------------------------------
# Two things about the Linux packaging cannot be expressed in
# tauri.conf.json and have to be done here:
#
# 1. The Debian dependency metadata. tauri-bundler hardcodes
#    `libgtk-3-0`, which Debian 13 renamed to `libgtk-3-0t64`. The old
#    name survives only as a `Provides:` virtual, and dpkg does not
#    honour `Provides:` when it resolves dependencies, so `dpkg -i` fails
#    with "orion depends on libgtk-3-0; however: Package libgtk-3-0 is
#    not installed". scripts/fixup-deb-depends.sh rewrites the field to
#    alternatives that resolve on every supported release.
#
# 2. The AppImage bundling environment. The AppImage has to contain the
#    *host's* GTK, but the Rust build needs the cross-compilation sysroot.
#    The sysroot sets PKG_CONFIG_SYSROOT_DIR, and pkg-config then
#    rewrites every prefix with the sysroot root, so linuxdeploy's GTK
#    plugin looks for the GTK modules in the sysroot and dies with
#    "Failed to run plugin: gtk". The bundling step therefore runs with a
#    host-only pkg-config environment.
#
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

PROFILE="release"
BUNDLE_ARGS=()
if [ "${1:-}" = "--debug" ]; then
  PROFILE="debug"
  BUNDLE_ARGS=(--debug)
fi

# shellcheck disable=SC1091
[ -f "$ROOT/scripts/rust-env.sh" ] && . "$ROOT/scripts/rust-env.sh" || true
# shellcheck disable=SC1091
[ -f "$ROOT/scripts/sysroot-env.sh" ] && . "$ROOT/scripts/sysroot-env.sh" || true

export TAURI_LINUX_AYATANA_APPINDICATOR=1
export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-2}"

echo "============================================="
echo "   Orion Linux Bundle (M6) — $PROFILE       "
echo "============================================="

# 0. Host tooling the Linux bundlers need.
#    - libfuse2   : linuxdeploy is an AppImage and cannot start without it
#    - patchelf   : rewrites the RPATH of the bundled ELF files
#    - libgtk-3-dev / libayatana-appindicator3-dev : pkg-config files the
#      linuxdeploy GTK plugin and the Tauri tray detection need
echo "==> [0/4] Checking host bundling tools..."
MISSING=""
for tool in patchelf; do
  command -v "$tool" > /dev/null 2>&1 || MISSING="$MISSING $tool"
done
[ -e /usr/lib/x86_64-linux-gnu/libfuse.so.2 ] || MISSING="$MISSING libfuse.so.2"
if [ -n "$MISSING" ]; then
  echo "    Missing host tools:$MISSING" >&2
  echo "    Install them with:" >&2
  echo "      sudo apt-get install -y patchelf libfuse2t64 libgtk-3-dev libayatana-appindicator3-dev" >&2
  exit 1
fi
echo "    Host tools present."

# 1. Compile.
echo "==> [1/4] Compiling the application..."
npx @tauri-apps/cli build "${BUNDLE_ARGS[@]}" --bundles deb

# 2. Fix the Debian dependency metadata.
echo "==> [2/4] Rewriting Debian dependency metadata..."
DEB_FILE="$(find "$ROOT/src-tauri/target/$PROFILE/bundle/deb" -name '*.deb' | head -1)"
if [ -n "$DEB_FILE" ]; then
  ./scripts/fixup-deb-depends.sh "$DEB_FILE"
else
  echo "    No .deb produced." >&2
  exit 1
fi

# 3. Bundle the AppImage with a host-only pkg-config environment.
#    The Rust build needs the sysroot; the AppImage has to contain the
#    host's GTK, so the two environments cannot be the same.
echo "==> [3/4] Bundling the AppImage (host GTK environment)..."
HOST_PKGCONFIG="/usr/lib/x86_64-linux-gnu/pkgconfig:/usr/share/pkgconfig"
env -u LD_LIBRARY_PATH -u PKG_CONFIG_SYSROOT_DIR \
  PKG_CONFIG_PATH="$HOST_PKGCONFIG" \
  npx @tauri-apps/cli bundle "${BUNDLE_ARGS[@]}" --bundles appimage

# 4. Report.
echo "==> [4/4] Linux bundles ready:"
find "$ROOT/src-tauri/target/$PROFILE/bundle" -maxdepth 2 \
  \( -name '*.deb' -o -name '*.AppImage' \) -printf '    %p (%s bytes)\n' 2>/dev/null \
  || find "$ROOT/src-tauri/target/$PROFILE/bundle" -maxdepth 2 \
     \( -name '*.deb' -o -name '*.AppImage' \) -exec ls -la {} \;
