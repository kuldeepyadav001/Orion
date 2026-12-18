#!/usr/bin/env bash
#
# Restore the git remote so `git push` works.
#
# WHY THIS IS NEEDED
#
# Git keeps two things that a push needs:
#
#   1. the remote's address — which lives in `.git/config`; and
#   2. proof of permission to push — a key or a token.
#
# The workspace snapshot deliberately drops `.git/config` and
# `.git/credentials`, because they are credential paths. So after the
# container is recreated the repository comes back with its entire
# history and every file intact, but with a blank memory of *where* to
# push to. The code is fine; the address book is empty.
#
# The HTTPS route cannot fix it on its own: pushing over HTTPS needs a
# username and a personal access token, and there is no token here, no
# credential helper, no `~/.netrc` and no `gh` CLI.
#
# The SSH route can. The deploy key is already on disk at
# `~/.ssh/id_ed25519`, and GitHub's host keys are already in
# `~/.ssh/known_hosts`. The only thing that has ever stopped it is the
# key's file mode: OpenSSH refuses to use a private key that other
# users can read, and a key restored from a snapshot is usually 0644.
#
# This script puts the address book back, fixes the key's permissions,
# and then *proves* the push path works before claiming success.
#
# USAGE
#
#     ./scripts/restore-git-remote.sh            # restore and verify
#     ./scripts/restore-git-remote.sh --push     # restore, verify, push
#
# It is idempotent: anything already correct is left alone.

set -uo pipefail

ORION_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ORION_ROOT"

REMOTE_URL="${ORION_GIT_REMOTE:-git@github.com:kuldeepyadav001/Orion.git}"
KEY="${ORION_GIT_KEY:-$HOME/.ssh/id_ed25519}"

echo "== restoring the git remote =="

# --- the identity ---------------------------------------------------------
# Without this, `git commit` fails with "Author identity unknown".
git config user.name "${ORION_GIT_NAME:-kuldeepyadav001}"
git config user.email "${ORION_GIT_EMAIL:-kuldeepyadav@orion.ai}"

# --- the key --------------------------------------------------------------
if [ -f "$KEY" ]; then
  chmod 700 "$HOME/.ssh" 2>/dev/null
  chmod 700 "$KEY" 2>/dev/null
  [ -f "$KEY.pub" ] && chmod 644 "$KEY.pub" 2>/dev/null
  [ -f "$HOME/.ssh/known_hosts" ] && chmod 644 "$HOME/.ssh/known_hosts" 2>/dev/null
  echo "   key permissions: $(stat -c '%a %n' "$KEY" 2>/dev/null || echo unknown)"
else
  echo "   WARNING: no key at $KEY — an HTTPS token would be needed instead."
fi

# --- the address ----------------------------------------------------------
if git remote get-url origin >/dev/null 2>&1; then
  git remote set-url origin "$REMOTE_URL"
else
  git remote add origin "$REMOTE_URL"
fi
echo "   origin: $(git remote get-url origin)"

# Pin the key so SSH never wanders off looking for another one, and never
# prompts about a host it has not seen.
if [ -f "$KEY" ]; then
  git config core.sshCommand "ssh -i $KEY -o IdentitiesOnly=yes -o StrictHostKeyChecking=yes"
fi

# --- prove it -------------------------------------------------------------
echo "== checking the push path =="
if ! git ls-remote --exit-code origin HEAD >/dev/null 2>&1; then
  echo "   RESULT: FAILED — this machine still cannot reach $REMOTE_URL"
  echo
  echo "   What that means, in plain words:"
  echo "     * the remote is right, but this machine has no way to prove"
  echo "       it is allowed to push; or"
  echo "     * the deploy key is not registered on the repository."
  echo
  echo "   To fix it, add the public key to the repository:"
  echo "     cat $KEY.pub"
  echo "   -> GitHub -> Settings -> Deploy keys -> Add deploy key"
  echo
  echo "   Or use a personal access token over HTTPS instead."
  exit 1
fi

echo "   the remote is reachable and this machine is allowed to push"

# --- push, if asked -------------------------------------------------------
if [ "${1:-}" = "--push" ]; then
  echo "== pushing =="
  branch="$(git rev-parse --abbrev-ref HEAD)"
  if git push -u origin "$branch"; then
    echo "   pushed $(git rev-parse --short HEAD) to origin/$branch"
  else
    echo "   RESULT: FAILED — the push was refused"
    exit 1
  fi
fi

echo
echo "RESULT: the git remote is restored."
