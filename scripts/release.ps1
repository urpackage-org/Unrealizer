# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Jared Fisher and Unrealizer contributors
# Windows entry point for scripts/release.py. Example: .\scripts\release.ps1 run 0.3.6
$py = if (Get-Command py -ErrorAction SilentlyContinue) { 'py' } else { 'python' }
$pyArgs = if ($py -eq 'py') { @('-3') } else { @() }
& $py @pyArgs "$PSScriptRoot\release.py" @args
exit $LASTEXITCODE
