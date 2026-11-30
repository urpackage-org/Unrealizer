# Stage 03 increment — 2026-09-17

Static-mesh glTF export and a real UE2 skeleton check.

## Commands run

```
cargo test --workspace
cargo test --test ue2_static_mesh --test ue2_real_character
cargo run -p unrealizer-cli -- export test-assets/HumanFemaleA.ukx -o stages/03-geometry/output/HumanFemaleA.gltf
cargo run -p unrealizer-cli -- export test-assets/CH_Krall_Cine.upk -o stages/03-geometry/output/KrallCine.gltf
cargo run -p unrealizer-cli -- export test-assets/ue1/UPak.u -o stages/03-geometry/output/UPak.gltf
```

## Results

- Synthetic UT2004 v128 StaticMesh → glTF: 4 vertices, 6 indices, no skins/JOINTS.
- `HumanFemaleA.ukx`: 2263 vertices, 7818 indices, **31 bones**, 89 animations.
- `CH_Krall_Cine.upk` skeletal: `seek past end of buffer` (export 0x8218D44 vs file 0x93F8C).
- `UPak.u`: no `SkeletalMesh` export (LodMesh only, including `marine`).

## Limits

- No real UT2004 StaticMesh `.usx` (v>=112) on disk.
- Cooked UE4 StaticMesh writer not started; editor path is glTF/FBX import.
- UE1 UT99 player skeletal still needs a `USkeletalMesh` package, not LodMesh.

> **Canon review note (2026-11-29):** Superseded: real UT2004 StaticMesh samples (EffectMeshes.usx, GeneralStatic.usx, v126) were added later on 2026-09-17 and export to glTF/FBX. The 31-bone HumanFemaleA result is the first export MercFemaleB; the tracer MercFemaleA is 39 bones.
