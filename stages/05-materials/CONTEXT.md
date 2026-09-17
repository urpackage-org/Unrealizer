# Stage 05: Materials

Material deserialization and cross-paradigm translation: fixed-function, combiners, node graphs, PBR, Substrate.

## Inputs

| Source | File | Why |
|--------|------|-----|
| Stage 02 output | Texture pipeline | Materials reference textures |
| _config | `prior-art.md` section: material handling | UEViewer/CUE4Parse material parsing |
| references | `material-paradigm-map.md` | Translation rules between material systems |
| shared | `conversion-rules.md` section: Material rules | Conversion heuristics |

## Process

1. Deserialize UE1 materials: Texture properties, TexModifiers (pan, rotate, scale), FinalBlend
2. Deserialize UE2 materials: Combiners (multiply, add, alpha blend), Shaders, TexCoordSources
3. Deserialize UE3 MaterialExpression graph (DAG of expression nodes, connections, outputs)
4. Deserialize UE4/5 Material and MaterialInstance (PBR parameters, expression graph)
5. Populate IrMaterial with PBR canonical form
6. Preserve source-specific expression data in IR for round-trip fidelity
7. Implement forward translation: fixed-function/combiner to PBR approximation
8. Implement backward translation: PBR to baked diffuse textures + simple blending
9. Export material descriptions as human-readable format + referenced textures

## Outputs

| Artifact | Location | Format |
|----------|----------|--------|
| Material IR | `crates/unrealizer-core/src/ir/material.rs` | Rust source |
| Per-engine material deserializers | `crates/unrealizer-core/src/assets/ue*/material.rs` | Rust source |
| Material converter | `crates/unrealizer-core/src/convert/material.rs` | Rust source |

## Audit

- Parse a UE1 masked texture material, verify blend mode and texture reference — **pass** for v1: `Male1Skins` texture → `IrMaterial` Opaque with the texture as base color (`translate_legacy_to_pbr`).
- Parse a UE3 material graph, verify node connections match UEViewer's display — **not started** (expression DAG).
- Convert UE1 material to UE4 PBR, verify base_color texture is correct and roughness defaulted — **pass** for IR defaults (roughness 0.8, metallic 0). Cooked Material `.uasset` payload remains a placeholder.
- Character closure slots (Phase B) — `load_ue2_closure` builds PBR `IrMaterial` from `EPolyFlags` + diffuse name. MercFemaleA: Opaque, `base_color_map` `MercFemaleABodyA`/`MercFemaleAHeadA`, `report.defaulted` lists roughness 0.8 and metallic 0.0.
