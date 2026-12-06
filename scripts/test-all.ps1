# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Jared Fisher and Unrealizer contributors
# Run Unrealizer's automated checks on Windows. See docs/testing.md.
#   scripts\test-all.ps1            quick tier (what CI runs)
#   scripts\test-all.ps1 local      + games, sweeps, recipes, glTF validator, Blender
$ErrorActionPreference = "Stop"
Set-Location (Split-Path -Parent $PSScriptRoot)
$py = if ($env:PYTHON) { $env:PYTHON } elseif (Get-Command py -ErrorAction SilentlyContinue) { "py" } else { "python" }
& $py scripts/test_all.py @args
exit $LASTEXITCODE
