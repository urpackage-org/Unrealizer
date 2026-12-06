#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Jared Fisher and Unrealizer contributors
# Convert one texture to the UE4/UE5 hub and emit a companion PNG for UnrealEd.
# Usage: scripts/texture-audit.sh <package> [object] [outdir]
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
pkg="${1:?Usage: scripts/texture-audit.sh <package> [object] [outdir]}"
object="${2:-}"
outdir="${3:-$root/stages/02-textures/output}"
mkdir -p "$outdir"
stem="$(basename "${pkg%.*}")"
if [[ -n "$object" ]]; then
  stem="$object"
fi
uasset="$outdir/${stem}.uasset"
png="$outdir/${stem}.png"
cli=(cargo run --manifest-path "$root/Cargo.toml" -q -p unrealizer-cli --)
if [[ -n "$object" ]]; then
  "${cli[@]}" convert "$pkg" --asset "$object" --to ue45 -o "$uasset"
  "${cli[@]}" export-texture "$pkg" "$object" -o "$png"
else
  "${cli[@]}" convert "$pkg" --to ue45 -o "$uasset"
  "${cli[@]}" export-texture "$pkg" -o "$png"
fi
printf '%s\n' "wrote $uasset" "wrote $png (import this PNG in UnrealEd; the .uasset is cooked)"
