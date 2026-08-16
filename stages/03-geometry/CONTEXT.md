# Stage 03: Geometry

Static meshes and skeletal meshes: deserialization, vertex format conversion, LODs, collision, export.

## Inputs

| Source | File | Why |
|--------|------|-----|
| Stage 01-02 output | Core binary, package, texture modules | Foundation and texture support |
| _config | `prior-art.md` section: mesh handling | UEViewer mesh format reference |
| references | `vertex-format-spec.md` | Per-engine vertex buffer layouts |
| shared | `conversion-rules.md` section: Mesh rules, Skeletal mesh rules | Conversion heuristics |

## Process

1. Deserialize UE2 StaticMesh (vertices, indices, UVs, collision hulls, LODs)
2. Deserialize UE3 StaticMesh (enhanced format, material sections, lightmap UVs)
3. Deserialize UE4/5 StaticMesh (FStaticMeshSourceModel, sections, Nanite data)
4. Deserialize UE1 Mesh/LodMesh (packed int16 positions, single bone weights)
5. Deserialize UE2 SkeletalMesh (multi-influence, sockets)
6. Deserialize UE3-5 SkeletalMesh (morph targets, cloth, physics asset refs)
7. Deserialize Skeleton (bone hierarchy, ref poses, sockets, virtual bones)
8. Handle vertex format conversion between all engine versions
9. Implement collision geometry generation (convex hull decomposition)
10. Populate IrStaticMesh and IrSkeletalMesh
11. Export to glTF 2.0 and FBX

## Outputs

| Artifact | Location | Format |
|----------|----------|--------|
| Mesh IRs | `crates/unrealizer-core/src/ir/static_mesh.rs`, `skeletal_mesh.rs` | Rust source |
| Per-engine mesh deserializers | `crates/unrealizer-core/src/assets/ue*/` | Rust source |
| Mesh converter | `crates/unrealizer-core/src/convert/mesh.rs`, `skeleton.rs` | Rust source |
| glTF/FBX export | `crates/unrealizer-core/src/export/gltf.rs`, `fbx.rs` | Rust source |

## Audit

- Extract a UT2004 static mesh, export to glTF, verify in 3D viewer
- Extract a UE1 skeletal mesh (UT99 player model), verify bone hierarchy matches
- Convert UE2 static mesh to UE4, load in editor, verify vertex count and material slots
