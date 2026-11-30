# Conversion Rules

Cross-version conversion heuristics and decision rules.

## General principles

1. Forward conversions (older to newer) add default values for missing features
2. Backward conversions (newer to older) strip unsupported features and log them
3. Every conversion decision is recorded in the fidelity report
4. Prefer lossless when possible; clearly document lossy conversions

## Texture rules

| Conversion | Rule |
|-----------|------|
| P8 to any | Decode palette, convert to RGBA8, then re-encode for target |
| Any to P8 | Quantize to 256 colors using median-cut algorithm |
| DXT to BC7 | Decode DXT, re-encode to BC7 (quality improvement) |
| BC7 to DXT1 | Decode BC7, re-encode to DXT1 (lossy: alpha lost if present) |
| Any to UE1 | Max 256x256, must be power-of-two, P8 or DXT1 |
| Mipmap regen | Lanczos filter for downscaling when source mips unavailable |

## Mesh rules

| Conversion | Rule |
|-----------|------|
| UE2+ to UE1 | Not possible (UE1 has no static mesh support) |
| Any to Nanite | Generate Nanite data from LOD0; keep traditional LODs as fallback |
| Nanite to traditional | Extract highest-detail clusters; rebuild as traditional mesh |
| UV channels | Preserve all available; fill lightmap UV (channel 1) if missing |
| Vertex colors | Preserve if target supports; drop with warning if not |

## Skeletal mesh rules

| Conversion | Rule |
|-----------|------|
| 1 weight to 4 | Set the single bone weight to 1.0, others to 0 |
| 4+ weights to 1 | Keep only the highest-weighted bone |
| Morph targets | Preserve for UE3+; drop with warning for UE1/2 |
| Virtual bones | UE4+ only; drop with warning for older engines |

## Material rules

| Conversion | Rule |
|-----------|------|
| UE1 to PBR | Base color = diffuse texture, roughness = 0.8, metallic = 0.0 |
| UE1 masked to PBR | Same + opacity mask from texture alpha |
| UE2 mesh slot to PBR | Diffuse name + `EPolyFlags` blend mode; roughness 0.8 / metallic 0.0 listed as defaulted. Combiner/Shader tree not evaluated. |
| UE2 combiner to PBR | Evaluate combiner tree, map to base color + blend mode — not started |
| UE3 graph to PBR | Walk expression graph, extract connected textures, approximate PBR params |
| PBR to UE1 | Bake base color to diffuse texture; drop metallic/roughness/normal |
| PBR to UE2 | Base color as diffuse; normal map dropped; roughness dropped |

## Sound rules

| Conversion | Rule |
|-----------|------|
| Any codec to any | Always decode to PCM in IR, re-encode for target |
| Tracker (.umx) to UE3+ | Render to WAV using openmpt, then encode as target codec |
| Tracker to UE1/2 | Preserve tracker data as-is |
| Sample rate mismatch | Resample to target engine's preferred rate if needed |

## Animation rules

| Conversion | Rule |
|-----------|------|
| Any compression to any | Decompress to raw keyframes in IR, re-compress for target |
| ACL to raw | Full decompression; no data loss |
| Raw to ACL | Compress using ACL default settings; lossy but high quality |
| Root motion | Preserve flag; data is in the bone track for the root bone |
| Notify events | Preserve names and times; target-specific notify types may not exist |

> **Canon review note (2026-11-29):** Most rows are planned rules, not implemented or verified behavior. Implemented today: UE1/UE2 slot to PBR (roughness 0.8, metallic 0.0, EPolyFlags blend), RGBA8 decode, Lanczos3 mip regen; Nanite, ACL, openmpt render and BC7 re-encode are post-v1.
