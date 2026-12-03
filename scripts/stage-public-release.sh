#!/usr/bin/env bash
# Build a clean single-commit public repository copy with zero game files,
# internal developer notes, or local scratch artifacts.
#
# Usage: scripts/stage-public-release.sh /tmp/unrealizer-public-stage
set -euo pipefail

if [[ $# -ne 1 ]]; then
  printf 'Usage: %s <target-dir>\n' "$0" >&2
  exit 2
fi

src="$(cd "$(dirname "$0")/.." && pwd)"
dest="$1"

if [[ -e "$dest" ]]; then
  printf 'Refusing to overwrite existing target: %s\n' "$dest" >&2
  exit 1
fi

mkdir -p "$dest"

tar -C "$src" -cf - \
  --exclude='.git' \
  --exclude='target' \
  --exclude='dist' \
  --exclude='test-assets' \
  --exclude='__pycache__' \
  --exclude='*.pyc' \
  --exclude='.trail' \
  --exclude='.grok' \
  --exclude='.canon_sync' \
  --exclude='.unrealizer-scratch' \
  --exclude='.worktrees' \
  --exclude='work' \
  --exclude='_config' \
  --exclude='import' \
  --exclude='stages' \
  --exclude='shared' \
  --exclude='AGENTS.md' \
  --exclude='CLAUDE.md' \
  --exclude='CONTEXT.md' \
  --exclude='IDENTITY.md' \
  --exclude='PROGRESS.md' \
  --exclude='docs/agents' \
  --exclude='docs/superpowers' \
  --exclude='scripts/ask_canon.sh' \
  --exclude='scripts/audit_chars_weapons.py' \
  --exclude='scripts/e2e' \
  --exclude='scripts/monitor_release.py' \
  --exclude='scripts/release-prep.py' \
  --exclude='scripts/run_e2e_suite.py' \
  --exclude='scripts/showcase_build.py' \
  --exclude='scripts/showcases.json' \
  --exclude='scripts/stage-public-release.sh' \
  --exclude='scripts/sync_project_canon.py' \
  --exclude='scripts/sync-test-assets.sh' \
  --exclude='scripts/tests' \
  --exclude='scripts/wait-ci.py' \
  . | tar -C "$dest" -xf -

PUBLIC_AUTHOR_NAME="${PUBLIC_AUTHOR_NAME:-urpackage}"
PUBLIC_AUTHOR_EMAIL="${PUBLIC_AUTHOR_EMAIL:-308992349+urpackage@users.noreply.github.com}"

git -C "$dest" init -q -b main
git -C "$dest" add -A
git -C "$dest" -c user.name="$PUBLIC_AUTHOR_NAME" -c user.email="$PUBLIC_AUTHOR_EMAIL" commit -q -m "Initial public release"

printf 'Staged clean public repository at %s\n' "$dest"
