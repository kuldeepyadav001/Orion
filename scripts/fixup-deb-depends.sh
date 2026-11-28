#!/usr/bin/env bash
# Rewrite the Debian dependency metadata of a Tauri-produced .deb.
#
# WHY THIS IS NEEDED
# ------------------
# tauri-bundler hardcodes the following Depends entries for Linux:
#
#     libayatana-appindicator3-1, libwebkit2gtk-4.1-0, libgtk-3-0
#
# Debian 13 (trixie) renamed the time_t transition packages:
#
#     libgtk-3-0   -> libgtk-3-0t64
#     libasound2   -> libasound2t64
#
# The old names survive only as a `Provides:` virtual. dpkg does **not**
# honour `Provides:` when it resolves dependencies (only apt does), so a
# freshly built package fails to install:
#
#     $ dpkg -i Orion_0.1.0_amd64.deb
#     dpkg: error processing package orion (--install):
#      dependency problems - leaving unconfigured
#     orion depends on libgtk-3-0; however:
#      Package libgtk-3-0 is not installed.
#
# The package would then sit in the "unpacked but not configured" state on
# every Debian 13 machine. This script rewrites Depends to the
# release-independent alternatives:
#
#     libgtk-3-0t64 | libgtk-3-0
#     libasound2t64 | libasound2
#
# dpkg resolves `A | B` by installing whichever of the two exists, so the
# same package installs cleanly on bookworm and trixie alike.
#
# ALSA is listed explicitly because the Orion executable links
# libasound.so.2 directly and neither libgtk-3-0 nor libwebkit2gtk-4.1-0
# guarantees it.
#
# USAGE
# -----
#   scripts/fixup-deb-depends.sh <path-to.deb> [more.deb ...]
#
set -euo pipefail

if [ "$#" -lt 1 ]; then
  echo "usage: $0 <path-to.deb> [more.deb ...]" >&2
  exit 2
fi

# The dependency set the bundled executable actually needs, expressed so
# that it resolves on every supported Debian release.
ORION_DEPENDS="libayatana-appindicator3-1, libwebkit2gtk-4.1-0, libgtk-3-0t64 | libgtk-3-0, libasound2t64 | libasound2"

fixup_deb() {
  local deb="$1"
  if [ ! -f "$deb" ]; then
    echo "    ! not found: $deb" >&2
    return 1
  fi

  local tmp
  tmp="$(mktemp -d)"
  # shellcheck disable=SC2064
  trap "rm -rf '$tmp'" RETURN

  if ! dpkg-deb -R "$deb" "$tmp/pkg" >/dev/null 2>&1; then
    echo "    ! cannot read control data of $deb" >&2
    return 1
  fi

  local control="$tmp/pkg/DEBIAN/control"
  if [ ! -f "$control" ]; then
    echo "    ! no DEBIAN/control in $deb" >&2
    return 1
  fi

  local before
  before="$(grep -E '^Depends:' "$control" || true)"
  if [ -z "$before" ]; then
    # No dependency metadata at all - add ours.
    printf 'Depends: %s\n' "$ORION_DEPENDS" >>"$control"
  else
    # Replace the whole field: the hardcoded list is exactly the problem.
    python3 - "$control" "$ORION_DEPENDS" <<'PY'
import sys
path, depends = sys.argv[1], sys.argv[2]
with open(path, encoding="utf-8") as fh:
    lines = fh.read().splitlines()
out = []
for line in lines:
    if line.startswith("Depends:"):
        out.append("Depends: " + depends)
    else:
        out.append(line)
with open(path, "w", encoding="utf-8") as fh:
    fh.write("\n".join(out) + "\n")
PY
  fi

  # Rebuild in place. --root-owner-group keeps the ownership dpkg-deb -x
  # showed for every installed file (0/0) instead of the building user.
  local rebuilt="$tmp/rebuilt.deb"
  dpkg-deb --build --root-owner-group "$tmp/pkg" "$rebuilt" >/dev/null
  mv -f "$rebuilt" "$deb"
  chmod 0644 "$deb"

  echo "    Depends: $ORION_DEPENDS"
  echo "    Updated: $deb"
}

status=0
for deb in "$@"; do
  fixup_deb "$deb" || status=1
done
exit "$status"
