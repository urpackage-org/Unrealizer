# One-character E2E (then replicate)

**Date:** 2026-09-17  
**Status:** Phase A–B complete; C Blender-proven (UE 5.8 Interchange pending); D1–D2 done (real UE 5.7 samples, exact UE4/5 package layout); D3a Skeleton payload byte-exact — D3b Skeleton .uasset next, then E  
**Tracer:** UT2004 `HumanFemaleA.ukx` mesh `MercFemaleA`

## Goal

Prove one character closure through IR and into the UE5 editor (interchange first, native `.uasset` second). Replicate the same playbook on the next character (UT99 Male1).

## Tracer 1

`test-assets/HumanFemaleA.ukx` — UE2 v125. Named skeletal mesh `MercFemaleA` (first export is `MercFemaleB`; named load is required), shared `MeshAnimation` `BipedFemaleA`. Slot textures `MercFemaleABodyA` / `MercFemaleAHeadA` live in `PlayerSkins.utx` in the live UT2004 install (105 MB, not copied; read only). `DemoPlayerSkins.utx` uses different names (`MercFem1_Body`) and does not resolve these slots.

## Character closure

Mesh, skeleton, skin weights, animation sequences, material slots, skin textures. Optional audio. **Not** UnrealScript/Blueprint pawn logic.

## Phases

| Phase | Work | Proof |
|---|---|---|
| **A** ✅ | Named closure loader: mesh + anims + slot textures | MercFemaleA: 39 bones, 89 anims, 2490 verts, 2 slots; skins from `PlayerSkins.utx` |
| **B** ✅ | Materials from poly flags + diffuse → PBR defaults | MercFemaleA slots Opaque; roughness 0.8 / metallic 0.0 listed on `report.defaulted` |
| C 🟡 | `convert --to gltf` one folder | UE 5.8 Interchange: mesh + idle. Interim: Blender 5.2 import, `Idle_Rest` deforms (2026-10-20) |
| D 🟡 | UE5 Skeleton / SkeletalMesh / AnimSequence writers | D1–D2 ✅ exact UE4/5 package reader + writer on real 5.7 samples; D3+ parser round-trip |
| E | Playbook for the next character | UT99 Male1 |

## Non-goals for tracer 1

Scripting, maps, physics asset, encrypted PAK, Nanite, GUI.
