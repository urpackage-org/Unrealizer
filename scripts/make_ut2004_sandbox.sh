#!/usr/bin/env bash
# Make a UT2004 test copy that can never write into the real install:
# folders are real and game files are symlinks. Real copies: everything in
# System/ but the .u packages (the client writes beside its real executable),
# ini/log files and every U2* file.
# Usage: make_ut2004_sandbox.sh <ut2004 install> <dest>
set -euo pipefail
src="${1:?ut2004 install}"; dst="${2:?destination}"
src=$(realpath "$src")
dst=$(realpath -m "$dst")
[ -e "$dst" ] && { echo "exists: $dst" >&2; exit 1; }
mkdir -p "$dst"
cd "$src"
find . -type d -not -path "./U2*" -print0 | while IFS= read -r -d '' d; do mkdir -p "$dst/$d"; done
find . -type f -not -path "./U2*" -print0 | while IFS= read -r -d '' f; do
  b=$(basename "$f")
  if [[ "$f" == ./System/* && "$b" != *.u ]]; then
    cp "$f" "$dst/$f"
    continue
  fi
  case "$b" in
    U2*|u2*|*.ini|*.INI|*.log) cp "$f" "$dst/$f" ;;
    *) ln -s "$src/${f#./}" "$dst/$f" ;;
  esac
done
echo "sandbox ready: $dst"
