#!/usr/bin/env bash
# Query the Nexus Unreal canon. Same client as uc2-pc; hits are not
# automatically authoritative — verify against prior-art.md and sample bytes.
set -euo pipefail
canon_backend="${UNREALIZER_CANON_BACKEND:-${UC2_CANON_BACKEND:-${HOME}/Projects/nexus/backend}}"
canon_python="${UNREALIZER_CANON_PYTHON:-${UC2_CANON_PYTHON:-${canon_backend}/venv/bin/python}}"
canon_client="${canon_backend}/scripts/ask_unreal_canon.py"
if [[ $# -eq 0 ]]; then
  printf '%s\n' 'Usage: scripts/ask_canon.sh "UE4 UTexture2D cooked FTexturePlatformData layout"' >&2
  exit 2
fi
if [[ ! -x "$canon_python" || ! -f "$canon_client" ]]; then
  printf '%s\n' 'Unreal canon client unavailable. Set UNREALIZER_CANON_BACKEND or UC2_CANON_BACKEND; continue from _config/prior-art.md and sample bytes.' >&2
  exit 1
fi
exec "$canon_python" "$canon_client" "$@"
