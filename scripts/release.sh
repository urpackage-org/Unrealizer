#!/usr/bin/env bash
# Linux/macOS entry point for scripts/release.py. Example: scripts/release.sh run 0.3.6
exec python3 "$(dirname "$0")/release.py" "$@"
