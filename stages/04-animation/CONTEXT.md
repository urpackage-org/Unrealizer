# Stage 04: Animation

Animation sequence deserialization, decompression, IR conversion, and re-compression.

## Inputs

| Source | File | Why |
|--------|------|-----|
| Stage 03 output | Skeleton and skeletal mesh modules | Bone hierarchy for animation binding |
| _config | `prior-art.md` section: animation handling | UEViewer animation format reference |
| references | `animation-compression-spec.md` | ACL and legacy codec documentation |
| shared | `conversion-rules.md` section: Animation rules | Conversion heuristics |

## Process

1. Deserialize UE1 animation sequences (keyframed, stored in .u packages)
2. Deserialize UE2 AnimSet (separated from mesh, notify events)
3. Deserialize UE3 AnimSequence (curve compression, root motion, codec selection)
4. Deserialize UE4/5 AnimSequence (ACL, montages, blendspaces metadata)
5. Implement decompression codecs: raw keys, delta, RemoveLinearKeys, BitwiseCompress
6. Implement ACL decompression (UE4/5)
7. Populate IrAnimSequence from all sources
8. Implement re-compression: raw for UE1/2, engine-appropriate for UE3, ACL for UE4/5
9. Handle skeleton retargeting between different bone hierarchies
10. Export animations to glTF/FBX alongside skeletal meshes

## Outputs

| Artifact | Location | Format |
|----------|----------|--------|
| Animation IR | `crates/unrealizer-core/src/ir/animation.rs` | Rust source |
| Animation codecs | `crates/unrealizer-core/src/codecs/animation/` | Rust source |
| Per-engine animation deserializers | `crates/unrealizer-core/src/assets/ue*/animation.rs` | Rust source |
| Animation converter | `crates/unrealizer-core/src/convert/animation.rs` | Rust source |

## Audit

- [Golem agent bake](output/2026-12-16-golem-bake.md) — **partial / visual parity FAILED in owner review (gun at hip, Skaarj twist off, runtime unverified on screen)**; data-level pass for 298 fixed-action PSA comparisons across MarineMedium, SkaarjLight and Aida with MercFem. The [3374 runtime check](output/2026-12-16-golem-runtime.md) also passed all three mesh bindings, idle and burst playback. Visual aim and dynamic strafe parity remain open. Rounds 6 and 7 (2026-12-19) fixed the gun grip and added HeavyArmor's own rules; owner review is pending.

- Extract UT99 player animation, verify frame count and bone track count — **partial**: UE1 `UPak.u` has LodMesh, not `USkeletalMesh`. Real UE2 `HumanFemaleA.ukx` exports **89 sequences** on a 31-bone skeleton to glTF.
- Convert UE2 animation to UE4, verify playback on skeleton in editor — **pass** via glTF interchange (`unrealizer export HumanFemaleA.ukx`). Cooked AnimSequence writer is not started.
- Round-trip: UE4 animation -> IR -> UE4, ACL tolerance — **not started** (no UE4 AnimSequence writer; ACL encode out of v1).
- Animation 1:1 parity (`v0.3.32`, 2026-12-16) — **pass**: adaptive SLERP oversampling (`<= 15°` steps in glTF), bind scale + animated `ScaleKeys` (UE4/5 raw/compressed/ACL + Golem) + float/morph curves (`weights` + `extras.unrealizer_curves`), full IR migration to `SkeletonConvention::Standard` (`0.000e+00` snapshot delta across 154 real exports), and per-asset physical unit scale (`--scale physical|raw`, `HumanFemaleA` `1.824 m`, `CH_Krall_Cine` `1.945 m`, Blender 5.3.1 animated glTF vs FBX `4e-06 m`). Cooked UE4.25+/UE5 curve codecs are verified by synthetic unit tests (no real cooked facial-curve `.uasset` in `test-assets/` yet).

> **Canon review note (2026-11-29):** 'Convert UE2 animation to UE4, verify playback in editor — pass' was proven only through glTF in Blender 5.2 (Phase C); the UE 5.8 Interchange import is still open, and the 31-bone figure is the first export MercFemaleB, not the 39-bone MercFemaleA tracer.
