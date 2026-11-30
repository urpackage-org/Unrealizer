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

- Extract UT99 player animation, verify frame count and bone track count — **partial**: UE1 `UPak.u` has LodMesh, not `USkeletalMesh`. Real UE2 `HumanFemaleA.ukx` exports **89 sequences** on a 31-bone skeleton to glTF.
- Convert UE2 animation to UE4, verify playback on skeleton in editor — **pass** via glTF interchange (`unrealizer export HumanFemaleA.ukx`). Cooked AnimSequence writer is not started.
- Round-trip: UE4 animation -> IR -> UE4, ACL tolerance — **not started** (no UE4 AnimSequence writer; ACL encode out of v1).

> **Canon review note (2026-11-29):** 'Convert UE2 animation to UE4, verify playback in editor — pass' was proven only through glTF in Blender 5.2 (Phase C); the UE 5.8 Interchange import is still open, and the 31-bone figure is the first export MercFemaleB, not the 39-bone MercFemaleA tracer.
