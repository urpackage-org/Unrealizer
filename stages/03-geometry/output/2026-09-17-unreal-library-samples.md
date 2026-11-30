# Test-asset library from ~/Projects/Unreal — 2026-09-17

Copied a small subset of every asset *type* we have locally. The game installs
stay the source of truth.

## Commands

```
scripts/sync-test-assets.sh
cargo test --workspace
cargo run -p unrealizer-cli -- export-mesh test-assets/ue2/EffectMeshes.usx -o /tmp/EffectMeshes.gltf
cargo run -p unrealizer-cli -- export-mesh test-assets/ue2/GeneralStatic.usx -o /tmp/GeneralStatic.gltf
cargo run -p unrealizer-cli -- export-texture test-assets/ue2/ServerIcons.utx --all -o /tmp/ServerIcons.png
cargo run -p unrealizer-cli -- list test-assets/ue3/EnvyEditorResources.upk
cargo run -p unrealizer-cli -- export-texture test-assets/ue3/EnvyEditorResources.upk BlueDefense -o /tmp/BlueDefense.png
```

## Results

- `EffectMeshes.usx` (UT2004 v126): 43 vertices, 144 indices, glTF.
- `GeneralStatic.usx`: 48 vertices, 138 indices, glTF.
- `ServerIcons.utx`: 12 textures exported (16×16).
- `EnvyEditorResources.upk`: 5× Texture2D listed; decode `table index 32 out of range at offset 1091`.

## Still only in ~/Projects/Unreal (not copied)

UT3 `CH_All.upk` (351 KB character materials), full `.usx`/`.upk` trees, Engine `.uasset` (need `.uexp`/IoStore).

> **Canon review note (2026-11-29):** The BlueDefense decode failure ('table index 32 out of range') was fixed by the UE3 generic table work; BlueDefense now exports as 32x32 DXT5, 6 mips (2026-09-17 v1 close). ~/Projects/Unreal was removed 2026-10-14.
