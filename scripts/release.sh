#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Jared Fisher and Unrealizer contributors
# Linux/macOS entry point for scripts/release.py. Example: scripts/release.sh run 0.3.6
exec python3 "$(dirname "$0")/release.py" "$@"
