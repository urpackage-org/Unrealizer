# UE4/UE5 package layout (verified 2026-10-20)

Exact `FPackageFileSummary`, `FObjectImport` and `FObjectExport` layouts for
LegacyFileVersion -7 (UE4.27) through -9 (UE5.4+). Source: CUE4Parse
`FPackageFileSummary.cs`, `ObjectResource.cs`, `ObjectVersion.cs` (master,
fetched 2026-10-20). Verified by a scratch decoder on the two real UE 5.7 editor
samples in `test-assets/ue5/` (from NAS `projects/UNREAL/UC2004_UE5`): the
summary ends exactly at `NameOffset`, the export table ends exactly at
`DependsOffset`, and the decoder parsed all 886 `.uasset` files in
`UC2004_UE5` and `Tron2_UE5`.

All integers little-endian. `bool` = 4-byte int32 (0/1). `FName` = i32 name
index + i32 number. `FString` = i32 length (incl. NUL; negative = UTF-16) + bytes.
`ue4` = FileVersionUE4, `ue5` = FileVersionUE5 (0 for UE4 packages).
`editor` = `PackageFlags & 0x8000_0000 (PKG_FilterEditorOnly) == 0`.

## Version gates

| Name | Value |
|---|---|
| UE4 ENGINE_VERSION_OBJECT | 336 |
| UE4 LOAD_FOR_EDITOR_GAME | 365 |
| UE4 ADD_STRING_ASSET_REFERENCES_MAP | 384 |
| UE4 PACKAGE_SUMMARY_HAS_COMPATIBLE_ENGINE_VERSION | 444 |
| UE4 SERIALIZE_TEXT_IN_PACKAGES | 459 |
| UE4 COOKED_ASSETS_IN_EDITOR_SUPPORT | 485 |
| UE4 NAME_HASHES_SERIALIZED | 504 |
| UE4 PRELOAD_DEPENDENCIES_IN_COOKED_EXPORTS | 507 |
| UE4 TemplateIndex_IN_COOKED_EXPORTS | 508 |
| UE4 ADDED_SEARCHABLE_NAMES | 510 |
| UE4 64BIT_EXPORTMAP_SERIALSIZES | 511 |
| UE4 ADDED_PACKAGE_SUMMARY_LOCALIZATION_ID | 516 |
| UE4 ADDED_PACKAGE_OWNER | 518 |
| UE4 NON_OUTER_PACKAGE_IMPORT | 520 |
| UE4 AUTOMATIC_VERSION (4.27 / all UE5) | 522 |
| UE5 NAMES_REFERENCED_FROM_EXPORT_DATA | 1001 |
| UE5 PAYLOAD_TOC | 1002 |
| UE5 OPTIONAL_RESOURCES | 1003 |
| UE5 REMOVE_OBJECT_EXPORT_PACKAGE_GUID | 1005 |
| UE5 TRACK_OBJECT_EXPORT_IS_INHERITED | 1006 |
| UE5 ADD_SOFTOBJECTPATH_LIST | 1008 |
| UE5 DATA_RESOURCES | 1009 |
| UE5 SCRIPT_SERIALIZATION_OFFSET | 1010 |
| UE5 METADATA_SERIALIZATION_OFFSET | 1014 |
| UE5 VERSE_CELLS | 1015 |
| UE5 PACKAGE_SAVED_HASH | 1016 |
| UE5 IMPORT_TYPE_HIERARCHIES (5.7 samples) | 1018 |

## FPackageFileSummary (in order)

```
u32  Tag 0x9E2A83C1
i32  LegacyFileVersion            -7 (UE4.27) / -8 (UE5.0-5.3) / -9 (UE5.4+)
i32  LegacyUE3Version             if Legacy != -4 (always 864 in practice)
i32  FileVersionUE4
i32  FileVersionUE5               if Legacy <= -8
i32  FileVersionLicenseeUE
[20] SavedHash (FIoHash) + i32 TotalHeaderSize     if ue5 >= 1016
i32  CustomVersionCount; then Count × (FGuid 16 + i32)   ("Optimized", Legacy <= -6)
i32  TotalHeaderSize              if ue5 < 1016
FStr PackageName                  e.g. "/Game/UC2004/.../female_common_Skeleton"
u32  PackageFlags
i32  NameCount, NameOffset
i32  SoftObjectPathsCount, Offset if ue5 >= 1008
FStr LocalizationId               if editor && ue4 >= 516
i32  GatherableTextDataCount, Offset   if ue4 >= 459
i32  ExportCount, ExportOffset
i32  ImportCount, ImportOffset
i32  CellExportCount, Offset, CellImportCount, Offset   if ue5 >= 1015
i32  MetaDataOffset               if ue5 >= 1014
i32  DependsOffset
i32  SoftPackageReferencesCount, Offset   (ue4 >= 384)
i32  SearchableNamesOffset        (ue4 >= 510)
i32  ThumbnailTableOffset
i32  ImportTypeHierarchiesCount, Offset   if ue5 >= 1018
FGuid Guid                        if ue5 < 1016
FGuid PersistentGuid              if editor && ue4 >= 518
i32  GenerationCount; Count × (i32 ExportCount, i32 NameCount)
FEngineVersion SavedByEngineVersion       u16 major, u16 minor, u16 patch, u32 changelist, FStr branch
FEngineVersion CompatibleWithEngineVersion (ue4 >= 444)
u32  CompressionFlags; i32 CompressedChunkCount (0)
u32  PackageSource
i32  AdditionalPackagesToCook count (TArray<FString>, 0)
i32  AssetRegistryDataOffset
i64  BulkDataStartOffset
i32  WorldTileInfoDataOffset
i32  ChunkIDs count (TArray<i32>)
i32  PreloadDependencyCount (-1 in editor), PreloadDependencyOffset
i32  NamesReferencedFromExportDataCount   if ue5 >= 1001
i64  PayloadTocOffset                     if ue5 >= 1002
i32  DataResourceOffset                   if ue5 >= 1009
```

Real values (`female_common_Skeleton.uasset`): Legacy -9, ue4 522, ue5 1018,
licensee 0, 4 custom versions, TotalHeaderSize 3022, flags 0 (editor),
75 names @478, 1 soft object path @2366, 2 imports @2439, 1 export @2519,
depends @2631, saved by 5.7.4-51494982 `++UE5+Release-5.7`, PreloadDependency
(-1, 3022), NamesReferenced 69, PayloadToc 13362, file 13410 bytes.
`female_common.uasset` (SkeletalMesh): 16 custom versions, 190 names @709,
9 imports, 3 exports (InterchangeAssetImportData, SkeletalMesh,
SkeletalMeshDescriptionBulkData), TotalHeaderSize 7526.

## Name table entry (ue4 >= 504)

`FString name` + `u16 NonCasePreservingHash` + `u16 CasePreservingHash`.

## FObjectImport

```
FName ClassPackage, FName ClassName, i32 OuterIndex, FName ObjectName
FName PackageName      if ue4 >= 520 && editor
bool  bImportOptional  if ue5 >= 1003
```
Real UE 5.7 editor entry = 40 bytes; UE4.27 editor = 36; UE4.27 cooked = 28.

## FObjectExport

```
i32 ClassIndex, i32 SuperIndex
i32 TemplateIndex                         if ue4 >= 508
i32 OuterIndex
FName ObjectName
u32 ObjectFlags
i64 SerialSize, i64 SerialOffset          if ue4 >= 511 (else i32, i32)
bool bForcedExport, bNotForClient, bNotForServer
FGuid PackageGuid                         if ue5 < 1005 (includes all UE4)
bool bIsInheritedInstance                 if ue5 >= 1006
u32 PackageFlags
bool bNotAlwaysLoadedForEditorGame        if ue4 >= 365
bool bIsAsset                             if ue4 >= 485
bool bGeneratePublicHash                  if ue5 >= 1003
i32 FirstExportDependency, 4 × i32 dependency counts   if ue4 >= 507
i64 ScriptSerializationStartOffset, EndOffset          if ue5 >= 1010 (versioned packages)
```
Real UE 5.7 entry = 112 bytes; UE4.27 = 104.

## USkeleton export payload (verified 2026-11-29)

Decoded and re-encoded byte for byte from the Skeleton export of
`female_common_Skeleton.uasset` (payload SerialSize 10336 bytes; the whole
file is 13410; code `assets/ue5/skeleton.rs`). Only tag flags 0x01, 0x02 and
0x10 are handled; 0x04, 0x08 and 0x20 come from UE source, are not in the
sample, and are rejected as unsupported. The cooked layout (no ExportName) is
checked only by our own round-trip, not against a real cooked UE5 file.

```
u8   class serialization-control flags          if ue5 >= 1011 (0 here)
     tagged properties, complete-type-name form if ue5 >= 1012:
       FName Name ("None" ends the list)
       FPropertyTypeName: depth-first nodes of FName + i32 param count,
         e.g. ArrayProperty(StructProperty(BoneNode(/Script/Engine)))
       i32 Size, u8 Flags (0x01 ArrayIndex i32, 0x02 PropertyGuid, 0x04
         extensions, 0x08 binary/native, 0x10 BoolTrue, 0x20 skipped)
       value (Size bytes)
     BoneTree: i32 count, then per bone a tagged struct holding
       TranslationRetargetingMode ByteProperty(EBoneTranslationRetargetingMode
       (/Script/Engine)), value = FName "EBoneTranslationRetargetingMode::
       Animation" (8 bytes), then None. 65 bytes per bone.
     PreviewSkeletalMesh SoftObjectProperty, Size 4 = index into the
       package's SoftObjectPaths list
bool32 bHasGuid (0)
FReferenceSkeleton:
  i32 count; per bone FName Name, i32 ParentIndex, FString ExportName (editor)
  i32 count; per bone FTransform = FQuat xyzw, FVector translation, FVector
    scale, as f64 when ue5 >= 1004 (LARGE_WORLD_COORDINATES), else f32
  i32 count; per bone FName -> i32 index (RawNameToIndexMap, bone order)
i32  AnimRetargetSources map count (0)
FGuid Guid
[10] trailer, all zero (strip flags, ExistingMarkerNames, smart-name data;
     split not pinned down)
```

Sample values: 54 bones, root `Lilith_Body` (parent -1, scale 2.0), then
`nf_b_top` (parent 0), `nf_b_hips` (parent 1). Every bone uses
`EBoneTranslationRetargetingMode::Animation`.

## Open

- No AnimSequence exists in either NAS UE5 project (export census: 114 Skeleton,
  114 SkeletalMesh, 0 AnimSequence). Phase D's AnimSequence rung needs a reference
  from a UE 5.x editor save.
- CUE4Parse reads `PackageName` in imports for UE 5.8 games even when cooked;
  that is a game-version rule we do not model yet.
