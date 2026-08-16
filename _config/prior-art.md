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
