# Stage 03: Geometry

[December 15 UC2 Xbox BSP verification](output/2026-12-15-uc2-xbox-bsp.md) covers 72 cooked map files and 58 PC controls. External mesh dependencies remain separate.

Static meshes and skeletal meshes: deserialization, vertex format conversion, LODs, collision, export.

## Inputs

| Source | File | Why |
|--------|------|-----|
| Stage 01-02 output | Core binary, package, texture modules | Foundation and texture support |
| _config | `prior-art.md` section: mesh handling | UEViewer mesh format reference |
| references | `vertex-format-spec.md` | Per-engine vertex buffer layouts |
| shared | `conversion-rules.md` section: Mesh rules, Skeletal mesh rules | Conversion heuristics |

## Process

Status: project follows this stage sequentially. Completed items are marked ✅.

1. ✅ Deserialize UE2 StaticMesh -> IR (vertices, indices, UV streams, sections; kDOP collision deferred like UEViewer). `assets/ue2/static_mesh.rs`, v>=112; pre-112 and UE2X/Bioshock/Vanguard paths return `Unsupported`.
2. ⏳ Deserialize UE3 StaticMesh (heavy per-game kDOP/render-data branching — next static-mesh task, needs a real UE3 static asset to validate)
3. ⏳ Deserialize UE4/5 StaticMesh (FStaticMeshSourceModel, sections, Nanite data)
4. ✅ Deserialize UE1 Mesh/LodMesh + vertex mesh (`.3d`) — see `assets/ue1/{mesh.rs,vertex_mesh.rs}`
5. ✅ Deserialize UE2 SkeletalMesh (multi-influence, sockets)
6. ✅ Deserialize UE3 SkeletalMesh (GPU-skin LOD geometry + ACF animation)
7. ✅ Deserialize Skeleton (bone hierarchy, ref poses, apply X-mirror at reader boundary)
8. ✅ Handle vertex format conversion between all engine versions (canonical float32 IR)
9. ⏳ Implement collision geometry generation (convex hull decomposition) — UE2/UE3 raw kDOP preserved on-disk but not yet converted to IR colliders
10. ✅ Populate IrSkeletalMesh (static meshes reuse it influence-less; standalone `IrStaticMesh` deferred)
11. ✅ Export to glTF 2.0 (characters, `.3d`) and FBX 7.4 binary/ASCII (static meshes; skinned characters with skeleton, bind pose and every skin weight)

### CLI
- `export` — UE1–UE5 characters to glTF (`unrealizer export <pkg> -o out.gltf`)
- `export-mesh3d` — UE1 `*_d.3d` vertex meshes to glTF
- `export-mesh` — UE1 Mesh/LodMesh, UE2/UE3 StaticMesh, and UE4/UE5 static or skeletal mesh to FBX or glTF (`unrealizer export-mesh <pkg> -o out.fbx|out.gltf`)
- `convert --to fbx` — UE1–UE3 skinned character (package, Unreal II `.gem`, ActorX `.psk`) to one folder: `<Name>.fbx` + `textures/` + `closure.json`. No 4-bone cap; skeletal animations as takes in `<Name>.fbx` plus one `<Name>_Anims/<Seq>.fbx` per animation (Unreal imports one frame rate per file); proven in Blender 5.3 and UE 5.9 (`docs/findings.md`)
- `convert --to fbx` — standalone UE2–UE5 StaticMesh and UE4/UE5 SkeletalMesh to `<Name>.fbx`, using binary FBX 7.4 at Unreal scale (centimetres).

### Follow-ups (documented, not yet done)
- UE3/UE4/UE5 StaticMesh readers (game/version-specific; need sample assets)
- Collision hull (kDOP) -> IR colliders
- FBX texture links and vertex (morph) animations (FBX holds mesh, skeleton, full skin, bind pose and skeletal animations; use glTF for vertex animations)

## Outputs

| Artifact | Location | Format |
|----------|----------|--------|
| Mesh IRs | `crates/unrealizer-core/src/ir/static_mesh.rs`, `skeletal_mesh.rs` | Rust source |
| Per-engine mesh deserializers | `crates/unrealizer-core/src/assets/ue*/` | Rust source |
| Mesh converter | `crates/unrealizer-core/src/convert/mesh.rs`, `skeleton.rs` | Rust source |
| glTF/FBX export | `crates/unrealizer-core/src/export/gltf.rs`, `fbx.rs` | Rust source |

## Audit

- ✅ Extract a UE2 static mesh, export to FBX — real UT2004 `EffectMeshes.usx` / `GeneralStatic.usx` (v126) plus synthetic v128. `PD_Hell.un2` is Unreal II v110 / pre-112.
- ✅ Extract a UT2004 static mesh, export to glTF — `export-mesh test-assets/ue2/EffectMeshes.usx -o out.gltf` (43 vertices, 144 indices).
- ✅ Extract a real skeletal mesh, verify bone hierarchy — `HumanFemaleA.ukx` (UE2 v125): unnamed first mesh `MercFemaleB` is 31 bones; named `MercFemaleA` is **39 bones** / 89 anims / 2490 verts (Phase A closure). UE1 `UPak.u` has `LodMesh` not `USkeletalMesh`; UT99 player skeletal still needs a different package. UE3 `CH_Krall_Cine.upk` skeletal parse still seeks past end of the export.
- ✅ Named UE2 character closure — `load_ue2_closure` selects `MercFemaleA`, records two material slots, and decodes `MercFemaleABodyA` / `MercFemaleAHeadA` from `PlayerSkins.utx` when that file is present.
- ⏳ Convert UE2 static mesh to UE4, load in editor, verify vertex count and material slots — interchange is glTF/FBX; cooked StaticMesh writer is not started.
