#!/usr/bin/env bash
# Copy a small curated set of real packages from ~/Projects/Unreal into
# test-assets/ue{1,2,3}. The full library stays in the Unreal folder.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
src="${UNREAL_LIBRARY:-$HOME/Projects/Unreal}"
dest="$root/test-assets"

copy() {
  local from="$1" to="$2"
  if [[ ! -f "$from" ]]; then
    printf 'missing: %s\n' "$from" >&2
    return 1
  fi
  mkdir -p "$(dirname "$to")"
  cp -a "$from" "$to"
  chmod 644 "$to"
  printf 'copied %s\n' "${to#"$root/"}"
}

copy "$src/Unreal Tournament/Textures/AlfaFX.utx" "$dest/ue1/AlfaFX.utx"
copy "$src/Unreal Tournament 2004/StaticMeshes/EffectMeshes.usx" "$dest/ue2/EffectMeshes.usx"
copy "$src/Unreal Tournament 2004/StaticMeshes/GeneralStatic.usx" "$dest/ue2/GeneralStatic.usx"
copy "$src/Unreal Tournament 2004/Textures/ServerIcons.utx" "$dest/ue2/ServerIcons.utx"
copy "$src/Unreal Tournament 2004/Sounds/PlayerFootSteps.uax" "$dest/ue2/PlayerFootSteps.uax"
copy "$src/Unreal Tournament 2004/Animations/Cannons.ukx" "$dest/ue2/Cannons.ukx"
copy "$src/Unreal Tournament 3/UTGame/CookedPC/Textures/EnvyEditorResources.upk" "$dest/ue3/EnvyEditorResources.upk"
copy "$src/Unreal Tournament 3/UTGame/CookedPC/Environments/UN_SimpleMeshes.upk" "$dest/ue3/UN_SimpleMeshes.upk"
copy "$src/Unreal Tournament 3/UTGame/CookedPC/UT3G/Animations/CH_AnimHuman_Hero.upk" "$dest/ue3/CH_AnimHuman_Hero.upk"
printf 'done. full library remains in %s\n' "$src"
