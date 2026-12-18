#!/usr/bin/env bash
#
# Type-check the Windows accessibility backend for Windows.
#
# WHY THIS IS A SEPARATE SCRIPT
#
# The whole Orion crate cannot be cross-checked for Windows here:
# `rusqlite` compiles SQLite from C, and there is no Windows C
# toolchain. But the Windows backend can be.
#
# The harness below carries the *same* module file, with the same module
# paths, and compiles it for `x86_64-pc-windows-msvc`. The module is
# not copied — it is included from its real location — so the check
# cannot drift from the code that ships.
#
# WHAT IT PROVES
#
# That the Windows backend compiles against the real `windows` crate
# bindings: the UI Automation interfaces, the SAFEARRAY handling, the
# COM apartment, the lifetimes.
#
# WHAT IT DOES NOT PROVE
#
# That it works. There is no Windows machine here. A UIA call has not
# been executed. See `docs/PHASE-3-VERIFICATION.md`.
#
# USAGE
#
#     scripts/check-windows-backend.sh
#
# Needs: `rustup target add x86_64-pc-windows-msvc`.

set -uo pipefail

ORION_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
export LD_LIBRARY_PATH=""

# shellcheck source=scripts/rust-env.sh
source "$ORION_ROOT/scripts/rust-env.sh"

# rustup lives beside the toolchain it manages.
CARGO_BIN="${CARGO_HOME:-${ORION_BUILD_ROOT:-/usr/local/orion-build}/cargo}/bin"
if [ -x "$CARGO_BIN/rustup" ]; then
  export PATH="$CARGO_BIN:$PATH"
fi

HARNESS="${ORION_WINDOWS_HARNESS:-/tmp/orion-windows-check}"

if ! rustup target list --installed 2>/dev/null | grep -q x86_64-pc-windows-msvc; then
  echo "adding the x86_64-pc-windows-msvc target"
  rustup target add x86_64-pc-windows-msvc || exit 1
fi

rm -rf "$HARNESS"
mkdir -p "$HARNESS/src/automation"

cat > "$HARNESS/Cargo.toml" <<EOF
[package]
name = "orion-windows-check"
version = "0.0.0"
edition = "2021"
publish = false

[dependencies]
thiserror = "2"
windows = { version = "0.60", features = [
    "Win32_Foundation",
    "Win32_System_Com",
    "Win32_System_Ole",
    "Win32_UI_Accessibility",
    "Win32_UI_WindowsAndMessaging",
] }
EOF

cat > "$HARNESS/src/error.rs" <<'EOF'
//! A stand-in for Orion's error type, so the module under test compiles
//! without the rest of the crate.

#[derive(Debug, thiserror::Error)]
pub enum OrionError {
    #[error("{0}")]
    Config(String),
    #[error("{0}")]
    Engine(String),
}

pub type Result<T> = std::result::Result<T, OrionError>;
EOF

cat > "$HARNESS/src/lib.rs" <<EOF
//! The harness. It carries the real module, at its real path, with the
//! module paths it expects.

pub mod error;

pub mod automation {
    pub mod ax {
        #[derive(Debug, Clone, Default)]
        pub struct OsElement {
            pub ref_id: String,
            pub role: String,
            pub name: String,
            pub class_name: Option<String>,
            pub rect: Option<[i32; 4]>,
            pub enabled: bool,
            pub focused: bool,
            pub children: Vec<OsElement>,
        }
    }

    #[path = "$ORION_ROOT/src-tauri/src/automation/accessibility/mod.rs"]
    pub mod accessibility;
}
EOF

echo "=== checking the Windows backend for x86_64-pc-windows-msvc ==="
( cd "$HARNESS" && cargo check --target x86_64-pc-windows-msvc )
STATUS=$?

if [ "$STATUS" -eq 0 ]; then
  echo
  echo "RESULT: the Windows backend compiles for Windows."
  echo "It has still never been run — there is no Windows machine here."
fi
exit "$STATUS"
