# Character E2E Phase C: `convert --to gltf` one folder (2026-10-20)

Branch `feat/phase-c-gltf-folder`. Interim proof is a headless Blender import
(owner decision 2026-10-20). The spec's UE 5.8 Interchange import is still
open: the UE 5.8 install is offloaded to the NAS.

## What ran

```
cargo test --workspace                                   # 208 passed, 0 failed (204 before + 4 new)
unrealizer convert test-assets/HumanFemaleA.ukx --to gltf --asset MercFemaleA \
  --skins "<UT2004>/Textures/PlayerSkins.utx" -o <out>/MercFemaleA
blender -b --factory-startup --python scripts/blender-gltf-proof.py -- \
  <out>/MercFemaleA/MercFemaleA.gltf <out>/proof
```

`<UT2004>` is the live Steam install, read only. Blender 5.2.2 LTS.

## Convert output

`2490 vertices, 39 bones, 89 animation(s), 2 material(s), 2 image(s) resolved, 0 unresolved`

| File | sha256 (first 16) |
|---|---|
| input `HumanFemaleA.ukx` | `3869ca66c23de2aa` |
| input `PlayerSkins.utx` | `297f27a9255645af` |
| `MercFemaleA.gltf` | `ee71900fcf6435a1` |
| `MercFemaleA.bin` | `ef99d3abe74248ff` |
| `textures/MercFemaleABodyA.png` (1024²) | `4c4ae17a5397fea4` |
| `textures/MercFemaleAHeadA.png` (1024²) | `8349046dd694d751` |

`closure.json` manifest: SkeletalMesh `MercFemaleA`, MeshAnimation, Textures
`MercFemaleABodyA` / `MercFemaleAHeadA`, all `resolved`. Materials
`slot_0_MercFemaleABodyA` / `slot_1_MercFemaleAHeadA`, OPAQUE, roughness 0.8,
metallic 0.0, `baseColorTexture` → `textures/<name>.png`.

## Blender import

- One skinned mesh: 2421 vertices (the importer merges split glTF verts),
  3299 polygons, 39 vertex groups, Armature modifier.
- Armature `MercFemaleA`, 39 bones. 89 actions.
- Both material slots carry their 1024² base-color image.
- `Idle_Rest` drives the mesh: max vertex displacement 0.029 m between the
  first and middle frames.
- Render (Cycles CPU, mid `Idle_Rest`): `2026-10-20-character-gltf-phase-c-blender.png`,
  local only (`/stages/*/output/*.png` is git-ignored); rerun the script to regenerate.
  Checked by eye: full body, textured body and head, idle pose.

## Limits

- Not yet imported in UE 5.8 Interchange (the spec's proof). Blender stands in.
- Image URIs are not percent-encoded; fine for UE texture names, which have no spaces.
- `--to gltf` handles UE2 closures only; other generations error clearly.
- The manifest's MeshAnimation entry names the first sequence (`Weapon_Switch`),
  not the `MeshAnimation` object; pre-existing Phase A behavior.
