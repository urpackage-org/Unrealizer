# Prior Art References

Cross-references to UEViewer and FModel/CUE4Parse for format knowledge.

## UEViewer (gildor2/UEViewer)

C++, MIT license. The definitive reference for UE1-3 formats.

| What to look up | Where in UEViewer |
|-----------------|-------------------|
| Package header parsing | `Unreal/UnPackage.cpp` - `FPackageFileSummary::Serialize` |
| Compact index codec | `Unreal/UnCore.h` - `FCompactIndex` |
| Game detection/identification | `Unreal/GameDatabase.cpp` |
| Per-game format quirks | `Unreal/GameSpecific/` (one file per game) |
| UE1 texture formats | `Unreal/UnTexture.cpp` (version-gated) |
| UE2 static mesh | `Unreal/UnMesh2.cpp` |
| UE3 texture/mesh | `Unreal/UnTexture3.cpp`, `Unreal/UnMesh3.cpp` |
| UE4 texture/mesh | `Unreal/UnTexture4.cpp`, `Unreal/UnMesh4.cpp` |
| Skeletal mesh (all versions) | `Unreal/UnMeshBiohazard.cpp` and version-gated code |
| glTF export | `Exporters/ExportGLTF.cpp` |
| PSK/PSA export | `Exporters/ExportPsk.cpp` |
| Decompression | `Unreal/UnPackage.cpp` - chunk decompression |

## SurrealEngine (dpjudas/SurrealEngine)

C++, zlib license. A UE1 reimplementation that loads and renders real UT99
maps, so its loaders are exact for UE1 levels and meshes. Read it for format
facts only; the project asks that LLM-written changes not be sent upstream.

| What to look up | Where in SurrealEngine |
|-----------------|------------------------|
| UE1 `UMesh` / `ULodMesh` (packed verts, wedges, special verts) | `SurrealEngine/Packages/Engine/Resources/Mesh/UMesh.cpp`, `ULodMesh.cpp` |
| UE1 `UModel` (BSP points, vectors, nodes, surfs, verts, zones) | `SurrealEngine/Packages/Engine/Resources/Level/UModel.cpp` |
| UE1 `ULevel` (actor list, model, reach specs) | `.../Level/ULevelBase.cpp`, `ULevel.cpp` |
| BSP surface UV mapping (pBase, vTextureU/V, PanU/V) | `SurrealEngine/Render/VisibleNode.cpp`, `RenderSubsystem.cpp` |

## FModel / CUE4Parse

C#, GPL-3.0. The definitive reference for UE4/5 formats.

| What to look up | Where in CUE4Parse |
|-----------------|-------------------|
| PAK reader | `CUE4Parse/UE4/Pak/` |
| IoStore reader | `CUE4Parse/UE4/IO/` |
| Asset registry | `CUE4Parse/UE4/AssetRegistry/` |
| Property serialization | `CUE4Parse/UE4/Objects/Core/Serialization/` |
| Custom versions | `CUE4Parse/UE4/Versions/` |
| Texture handling | `CUE4Parse/UE4/Assets/Exports/Texture/` |
| Static mesh | `CUE4Parse/UE4/Assets/Exports/StaticMesh/` |
| Skeletal mesh | `CUE4Parse/UE4/Assets/Exports/SkeletalMesh/` |
| Material | `CUE4Parse/UE4/Assets/Exports/Material/` |
| Oodle decompression | `CUE4Parse/Compression/Oodle.cs` (dynamic linking) |
| AES decryption | `CUE4Parse/Encryption/Aes/` |

> **Canon review note (2026-11-30):** CUE4Parse is Apache-2.0; FModel, the GUI built on it, is GPL-3.0 (`docs/ue4-ue5.md` has this right). The UEViewer paths here may predate its source reorganisation (package and mesh code moved into subfolders such as `Unreal/UnrealPackage/` and `Unreal/UnrealMesh/`), and `UnMeshBiohazard.cpp` could not be confirmed as a general skeletal-mesh source. Check paths against a current UEViewer checkout before citing them.
