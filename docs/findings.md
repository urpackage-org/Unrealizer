# Unrealizer findings (hard-won facts)

Facts that cost a debugging session or a real-sample check to learn. Each entry
says how it was verified. Newest first inside each section.

## UE4 / UE5 packages

- **Uncooked UE4.12 skeletal meshes are the cooked 4.12 layout plus three
  editor-only fields** (2026-12-11, Infiltrator demo saves, file version 504,
  `PackageFlags` without `0x8000_0000`, only 2 custom versions so
  `FSkeletalMeshCustomVersion` is 0): each `FMeshBoneInfo` carries an
  `ExportName` FString (ver >= 370, not filter-editor-only; also true for
  `USkeleton`), each `FSkelMeshChunk` carries `RigidVertices` (61 bytes each)
  and `SoftVertices` (76 bytes: pos, 3 packed normals, 4 UVs, colour, 8 bones
  + 8 weights) when its strip flags keep editor data, and `RawPointIndices`
  (bulk) sits between `RequiredBones` and `MeshToImportVertexMap`. The render
  `FSkeletalMeshVertexBuffer` is still serialized, so skipping those three gives
  LOD0. Symptom before the fix: "table index 1818578944 out of range" (FString
  bytes read as an FName). Verified on all 5 character meshes: counts match
  between render and glTF, all weights sum to 1.
- **Uncooked texture sources are ZLIB bulk holding a PNG with red/blue
  swapped** (2026-12-11, same project): `Source` struct props give
  `SizeX/SizeY/Format/bPNGCompressed`; after `UTexture`'s strip flags comes an
  `FByteBulkData` with flags 3 (end of file + ZLIB) whose payload is a UE4
  `FCompressedChunkInfo` stream (`i64` tag, block 131072, sizes, pairs). The
  inflated PNG for `TSF_BGRA8` stores BGRA bytes as RGBA: skin came out blue
  until R/B were swapped; normal maps average (127,129,243) after the swap.
  These characters use layered materials (`*_MaterialMask01`, `*_Detail`,
  `*_Var`, `*_Shade` channel packs) with no diffuse, so only heads, hair,
  lashes and decals carry colour.

- **The summary layout is fully gated by three versions** (`LegacyFileVersion`,
  `FileVersionUE4`, `FileVersionUE5`) plus the editor bit
  (`PackageFlags & 0x8000_0000 == 0`). Guessing table strides breaks on real
  files; read every field in order. Verified
  2026-10-20: the decoder parsed all 886 `.uasset` files across two UE5 test
  projects, with the summary ending exactly at
  `NameOffset` and the export table ending exactly at `DependsOffset`.
- **UE 5.4+ (`LegacyFileVersion` -9, `ue5` >= 1016) moved fields.** `SavedHash`
  (20 bytes) and `TotalHeaderSize` come *before* the custom-version list, and
  the package `Guid` is gone. Older readers that assume the UE4 order shift
  every later field. Real UE 5.7 editor saves carry ue4 522 / ue5 1018.
- **UE5 packages still carry `FileVersionUE4` = 522.** A UE5 fixture with
  ue4 = 0 takes the oldest layout for every ue4-gated field and does not
  match real files. Fixtures now use 522.
- **Entry sizes are a quick sanity check.** `FObjectImport`: 40 bytes in a UE
  5.7 editor save, 36 in UE 4.27 editor, 28 in UE 4.27 cooked. `FObjectExport`:
  112 bytes in UE 5.7, 104 in UE 4.27.
- **Unversioned packages (ue4 = ue5 = 0, from `-unversioned` cooks, common in
  shipped games) carry no layout version.** They need the game's engine
  version from outside the file (CUE4Parse takes it as a setting). With 0
  every gate reads false and a reader silently takes the pre-4.0 layout, so
  ours now refuses them with a clear "unversioned" error (2026-11-29).
- **`PKG_UnversionedProperties` (0x2000) also changes the export table.** The
  16-byte ScriptSerialization start/end offsets (ue5 >= 1010) are present only
  when that flag is clear. The name-table hash pair exists only at
  ue4 >= 504 (NAME_HASHES_SERIALIZED).
- **CUE4Parse reads an older-UE4 `NumTextureAllocations` field** when
  `LegacyFileVersion` > -7. Our reader skips it the same way; unverified on a
  real pre-4.27 file.
- **No `AnimSequence` exists in the tested UE5 sample projects** (census 2026-10-20: 114
  Skeleton, 114 SkeletalMesh, 0 AnimSequence). An AnimSequence reference must
  come from a fresh UE 5.x editor save.
- **Cooked writer layout (2026-10-20):** we write -7 / ue4 522 / licensee 0,
  flags `0x8000_0200`, in UE's own file order: summary, names, imports (28 B
  each), exports (104 B each), depends map, then payloads. `TotalHeaderSize` =
  first payload offset; `BulkDataStartOffset` = file length;
  `FirstExportDependency` = -1 with four zero dependency counts. An earlier
  writer patched i32 summary offsets with 8-byte `usize` writes, which smashed
  the next field. Summary offsets are i32 patches; export SerialSize /
  SerialOffset are i64 at ue4 >= 511 and are patched as 8 bytes.
- **Our cooked writer is layout-valid but not yet UE-loadable** (review
  2026-11-29): exports use ObjectFlags 0x40 (RF_Transient; UE wants
  RF_Public|RF_Standalone 0x3), class imports name `CoreUObject` / the class
  itself with Outer 0 (UE wants ClassPackage `/Script/CoreUObject`, ClassName
  `Class`, Outer = a `/Script/Engine` Package import), non-struct exports set
  a SuperIndex (should be 0), and the custom-version list is empty. Fix these
  before claiming a package loads in UE.
- **A cooked `.uasset` is not editor source.** UnrealEd will not open our
  cooked texture as an editable asset; import the companion PNG instead.

- **UE 5.4+ property tags are a different format** (ue5 >= 1012,
  PROPERTY_TAG_COMPLETE_TYPE_NAME). The type is a tree of FName + child
  count nodes (`ArrayProperty(StructProperty(BoneNode(/Script/Engine)))`),
  followed by i32 Size and a u8 flag byte; ArrayIndex and PropertyGuid
  appear only when their flag bit is set. Our classic UE4 tag reader misreads
  every UE 5.4+ asset. Exports also start with a 1-byte class
  serialization-control field from ue5 >= 1011. Verified on the UE 5.7
  Skeleton sample (2026-11-29).
- **UE5 Skeleton payloads round-trip byte for byte** with
  `assets::ue5::skeleton` (UE 5.7 sample, 54 bones). Bind poses are f64
  FTransforms (rotation, translation, scale) from ue5 >= 1004; editor
  packages add an FString ExportName per bone. Exact layout in the layout
  doc's USkeleton section.

## UE3 packages

- UE3 tables need `HeadersSize`, an i32 `PackageGroup`, i32 FNames, and an
  export tail (ComponentMap, ExportFlags, NetObjectCount + Guid, one unknown
  i32). Validated on UT3 `CH_Krall_Cine.upk` (v512: 261 names, 59 exports,
  27 imports).
- Every UE3 export starts with an i32 `NetIndex` (ArVer >= 322) before the
  property list.
- UE3 `FPropertyTag`: `Size` is the whole payload (an `ArrayProperty`'s
  count included), every tag with `Size > 0` has a payload (static-array
  elements too), `BoolProperty` stores its value after `ArrayIndex` (i32
  below ArVer 673, byte after), `ByteProperty` adds an `EnumName` FName from
  ArVer 633. Struct elements of dynamic arrays are tagged lists.
- `TArray::BulkSerialize` (index buffers, GPU skin vertices) has an i32
  `ElementSize` before the count from ArVer 453. `VJointPos` is just
  orientation + position from ArVer 224.
- UT3 skeletal meshes (v512): LOD = Sections, index bulk array, `f68`
  (u16), UsedBones, `f74` (bytes), Chunks, Size, NumVertices, Edges (16 B),
  RequiredBones, FWordBulkData (header + inline), GPU skin (bUseFull
  PrecisionUVs i32, bulk array of `FGPUVert3Half/Float`; position first below
  ArVer 592; PC never uses packed positions). GPU vertex bone indices go
  through the owning chunk's bone map. Only LOD 0 is read.
- UE3 non-root bind rotations are inverted relative to UE1/2 and to UE3
  animation keys: flip W for every bone but the root (UEViewer ConvertMesh).
- UT3 animations: no native RawAnimData before ArVer 577. Single-key rotation
  tracks have no Mins/Ranges; multi-key ones always do before ArVer 761.
  Rotation and translation channels have independent key counts.
- UT3 cooked textures: top mips may be `.tfc`-stored or unused; decode the
  inline chain. Compressed bulk holds one (compressed, uncompressed) size
  pair per block after the summary.
- Material diffuse: follow `DiffuseColor.Expression` through expression
  inputs to the first `MaterialExpressionTextureSample*`; fall back to
  `ReferencedTextures` with a `_D` name. MICs: diffuse-named texture
  parameter, else `Parent`.
- Batch 2026-12-01: all 27 skeletal meshes in UT3 `CookedPC/Weapons/WP_*.upk`
  convert (`convert --asset <mesh> --to gltf`) with 0 glTF validator errors;
  25 resolve every slot texture. Sockets become bone child nodes.
- Streamed `.tfc` texture data is reported as unsupported, not guessed.
- UT3 `UStaticMesh` (ArVer 472..685, UEViewer `UStaticMesh3::Serialize`):
  props, `Bounds` (28 B), `BodySetup` (object ref), bulk `kDOPNodes`, bulk
  `kDOPTriangles` (4 x u16: three vertex indices + material = the collision
  triangles, indexing the LOD 0 vertices), `InternalVersion`, a name array
  when InternalVersion >= 17 below ArVer 593, then the LODs. LOD:
  `FUntypedBulkData` (skip), sections (9 i32 at v512: Material, f10, f14,
  bEnableShadowCasting, FirstIndex, NumFaces, MinVertex, MaxVertex, Index;
  ArVer >= 514 adds an int-pair array), position stream (VertexSize,
  NumVerts, bulk FVector), UV stream (NumTexCoords, ItemSize, NumVerts,
  bUseFullPrecisionUVs, bulk items: packed tangent + normal, a 4 B colour for
  ArVer 434..614, then float or half UVs), colour stream (ArVer >= 615),
  shadow-volume stream (below 686), NumVerts, bulk u16 indices. Sections with
  NumFaces 0 exist and must not become empty glTF primitives.
- **UT3 whole-package compression & console packages (`2026-12-01`)**:
  - Cooked UE3 packages with `PKG_StoreCompressed` (`0x02000000`, `*_SF.upk`,
    `.ut3` maps, `*_LOC_*.upk`, `Core.u`/`Engine.u`, plus PS3 `.XXX` and Xbox
    360 `.xxx`) store an uncompressed summary up to `NameOffset` (`105`) and
    `CompressedChunks` holding `FCompressedChunkHeader` streams (LZO `0x2` on PC,
    Zlib `0x1` on PS3 with 64 KB blocks, LZX `0x4` on Xbox 360 with 128 KB
    blocks). `Package::read_bytes` decompresses them and clears
    `PKG_StoreCompressed`, making 953/953 Steam UT3 PC packages readable.
  - Console big-endian UE3 headers pack `(licensee << 16) | version` as a single
    32-bit `u32` (not two `u16`s): PS3 `0x00000200` (`v512`) and Xbox 360
    `0x00000202` (`v514`).
  - Xbox 360 `XMemCompress` LZX framing uses big-endian chunk headers (2-byte
    `u16` compressed length for 32 KB blocks, or `0xFF` + big-endian `u16`
    uncompressed + `u16` compressed lengths). Big-endian Xbox 360 v514 `FObjectExport`
    omits `ComponentMap` (68 bytes vs PS3/PC v512 72 bytes); UE3 `.ut3` maps
    can hold 65–280 `ComponentMap` entries (`implausible` cap raised to `65_536`).
  - Verified (`2026-12-01`): PS3 `CH_IRONGUARD_MALE_SF.XXX` / `MALE2_SF.XXX`,
    `CORE.XXX`, `DM-DECK.XXX` and Xbox 360 `CH_IRNM_Blaine_SF.xxx`, `Core.xxx`,
    `DM-Sanctuary.xxx` open and convert skeletal characters (`1134`/`4453` verts).
    PS3 inline `Texture2D` mips decode linearly as RSX DXT (`155` PNGs from
    `CH_IRONGUARD_MALE_SF.XXX`), and Xbox 360 inline `Texture2D` mips untile
    cleanly via `XGAddress2DTiledOffset` with 16/32-bit byte swaps (`18/18` PNGs
    in `CH_IRNM_Blaine_SF.xxx` + `2/2` character textures resolved). Both consoles
    also ship `Textures.tfc` / `CharTextures.tfc` for full-res streamed mips.
  - UT3 audio (`2026-12-01`): all 17 `Sounds/INT/*.upk` wave packs export
    2,036 `.ogg` files (`0` failed); PS3 exports raw Sony `.msf` (`4D 53 46 02`,
    `28`/`98` files on `DM-DECK_LOC_INT`/`DM-DECK`), Xbox 360 exports raw `.xma`
    (`18`/`67` files on `DM-Diesel_LOC_int`/`DM-Sanctuary`).
  - UT3 static meshes (`2026-12-01`): PC `Environments/*.upk` and PS3 v512
    `DM-DECK.XXX --asset S_EV_FogSheet_01` convert cleanly; Xbox 360 v514
    `DM-Sanctuary.xxx` hits `implausible array count -1023410176` (`StaticMesh`
    LOD layout at v514 needs investigation).
- **UT2004 `.utx` edge cases (`2026-12-01`)**: trailing tiny mips (`1x1`/`2x1`)
  in DXT textures can be 0 bytes (`Albatross_architecture.utx`,
  `InterfaceContent.utx`, `MapThumbnails.utx`, `PC_UrbanTex.utx`), and some
  `Texture` exports (`X_jm-prefabs.utx`) have empty mip chains; skipping empty
  tail mips and placeholder textures allows all 5 packages to export cleanly.
- UT3 simple collision lives in the mesh's `RB_BodySetup`:
  `AggGeom` (`KAggregateGeom`) holds `ConvexElems` (tagged structs:
  `VertexData` = FVector array, `FaceTriData` = int triangles, plus cooked
  plane/edge data) and `BoxElems` (`TM` FMatrix rows X/Y/Z/origin, full
  extents `X`/`Y`/`Z`). Unrealizer exports these as `UCX_<mesh>_NN` glTF
  nodes (UE4/5 collision prefix) and `MCDCX_<mesh>_NN` ASE objects (UT2004).
  Sphere/capsule elements are not converted yet.
- UT3 normal maps: the material's `Normal` input (or a `normal`-named MIC
  parameter, or an `_N` referenced texture). Unreal normal maps are
  DirectX (Y down): glTF `normalTexture` gets green flipped, and Z rebuilt
  when the map has only X/Y (blue all 0).
- Cooked UT3 materials and textures often live in another package
  (`HU_Deco` meshes use `HU_Deco_Materials`, ...): follow the import's
  outermost package to `<Name>.upk` anywhere under `CookedPC/`.
- Batch 2026-12-01: all 1,967 static meshes in UT3
  `CookedPC/Environments/*.upk` (138 packages) convert with 0 glTF validator
  errors; 1,872 have every slot textured (2,179 of 2,278 slots; 72 slots
  have no material), 1,630 carry 3,711 collision hulls.

## Static mesh write-back

- UT2004 (`convert --asset <mesh> --to ut2004 -o <UT2004 folder>`): writes
  `<Mesh>Pkg/Models/<Mesh>.ase`, `<Mesh>Pkg/Textures/*.tga` and
  `<Mesh>Pkg/Classes/<Mesh>Pkg.uc` (`#exec TEXTURE IMPORT`, then
  `#exec STATICMESH IMPORT NAME=<Mesh> FILE=Models\<Mesh>.ase COLLISION=0`);
  `ucc make` builds `System/<Mesh>Pkg.u`. The package is not named after the
  mesh because a class and a mesh cannot share a name in one package.
- ASE axes: Max is right-handed Z-up, Unreal left-handed Z-up, so the writer
  negates Y (the importer flips it back) and keeps index order, as the glTF
  writer does for its Y/Z swap. UVs are written V-up (`1 - v`). Not yet
  checked in UnrealEd/`ucc`: verify orientation and facing on the first
  in-game import.
- UE5: the glTF folder from `--to gltf` is the hand-off. Unreal's importers
  treat `UCX_`-prefixed meshes as convex collision; not yet checked with
  UE 5.x glTF (Interchange) import.

## Telling the games apart (`unrealizer scan`, 2026-12-01)

- **UC2 packages (version 145-151, licensee 0/1) have no compact index.**
  Table FName indices, FString lengths and array counts are int32; from 150
  the import/export `PackageIndex` is int16, and export class/super values
  are int32 that fit in int16 (UE Viewer `Serialize2X`). With this, `info`
  and `list` read `K_Female.ukx`, `T_CharacterSkins.utx`, `DM-Praxis.unr`.
  Object data: see "UC2, Unreal II and UC1 object data" below.
- **UC1 names are `u16 len + chars + NUL + u32 flags`** (version 119,
  licensee 28/30). Verified on `test-assets/uc1/AdriftML.utx` and all 139
  packages in UC1's `System/XBoxGame.umd`. Textures and animation keys:
  see "UC2, Unreal II and UC1 object data" below.
- **UMOD (`.umod`, `.ut4mod`, console `.umd`)**: 20-byte trailer `magic
  0x9FE3C5A3, dir_offset, file_size, version, crc`; compact count, then per
  file compact name length + name + NUL, `u32 offset, size, flags`. The first
  stored file is often a package, so test for the trailer before the package
  tag. Bonus Pack 4 stores both `System\` and `system\`; unpack keeps the
  first spelling. Checked on `UTBonusPack4.umod` (19 files) and UC1
  `XBoxGame.umd` (139 files).
- **UT2004 is not only version 118-128**: its Steam install has 30 `.utx`
  at version 99 (UT2003 development saves, which our header code calls UE1)
  and `Sounds/Announcer.uax` at 68. Identify by install folder first. No UE1
  game wrote 70-99, so 70-99 is reported as UT2003/UT2004.
- **Unreal II (110/2481, 2609)**: tables and object data convert (maps,
  static meshes, textures, sounds). Characters are Golem `.gem` (`LGEM` magic).
- **UT99 Bonus Pack 4 `SkeletalChars.u` holds UE1 `SkeletalMesh` exports**
  (NewXan, WarMachineBoss); our UE1 path reads only LodMesh/Mesh.

## UC2, Unreal II and UC1 object data (2026-12-01)

- **UC2 property tags** start with a `UseObject` byte (version >= 148). A
  tag of `01 00000000` (UseObject set, object 0) is "None": that is how every
  struct property's inner tag list ends (`Region` = `PointRegion` holding
  `Zone`, `iLeaf`, `ZoneNumber`). Level URL strings use int32 lengths.
- **UC2 actors in a state** (`RF_HasStack`) store the `FStateFrame` code
  offset as 16 bits, not a compact index. Before this, every
  `StaticMeshActor` in `DM-Praxis.unr` failed (399 of 1215 actors read).
- **UC2 textures** read with the int32 indices; `T_CharacterSkins.utx` has a
  `Format` property (8 = DXT5) and all 225 textures export. The alpha
  channel is a mask, so diffuse PNGs look sparse in viewers that show alpha.
- **UC2 skeletal meshes**: from version 136 one int precedes the LOD models,
  and each `FStaticLODModel` ends with three vectors (>= 136), sections,
  shorts, an int, an `FUC2Unk1` vertex block (licensee 0: 64-byte items, 3+3+1+1+8
  ints) and `FUC2Unk2` groups (>= 128). The base `Points`/`Wedges`/
  `Triangles`/`VertInfluences` are present, so geometry comes from them. All
  22 meshes in `K_Female.ukx` convert. Mesh texture refs are null; the skin
  is the skin package's `<Mesh>_Diffuse` (5 of 22 match by name).
- **UC2 animation (>= 147)**: `FNamedBone` adds a vector (>= 130) and byte
  (>= 132). Moves are a byte buffer (`DataSize`, plus a flag on licensee 1
  meaning "in an .xpr"), then the motion chunk headers (analog tracks carry
  only `Flags`, flex tracks only their type), then per array its byte size;
  keys come from the buffer in the same order. Type 4 maps to 3 from
  version 130. 197 sequences read from `K_Female.ukx`; frame 0 quaternions
  sit within 0.01 (median 1 - |dot|) of the bind pose.
- **UC2 static meshes** add `f120, VectorScale, 4 ints` (>= 135) and
  `VectorBase` (>= 137) after the second bounding box. On licensee 0 the
  streams are the plain UT2004 ones (UE Viewer's int-packed reading is for
  licensee 1, and it then loads geometry from `.xpr`). Index buffers are
  triangle strips; `NumFaces` counts indices. Read as lists they leave half
  the faces missing; as strips the `DM-Praxis.unr` tube closes.
- **Unreal II** textures carry one extra byte (equal to `TextureType`)
  between the properties and the mip array. BSP nodes have 16 more bytes
  after `ExclusiveSphereBound` (zero in `PD_Hell.un2`). Version-110 static
  meshes already use the version-112 layout (`AsteroidA` reads 479 verts,
  800 tris).
- **UC1 textures** ship the 64x64 top mip with zero bytes; start at the first
  mip with data (as UE Viewer does for `DemoPlayerSkins.utx`).
- **UC1 animation keys** are shorts: quaternions / 16383, positions / 100
  (UE Viewer `AnalogTrack::SerializeUC1`). Not yet checked on the
  `XBoxGame.umd` packages.
- **Golem `.gem`** (`Aida.gem`): `LGEM` skeletal container — now natively decoded (see "Unreal II Golem (`.gem` / `LGEM`), 2026-12-01" below).

## UE2 Xbox map geometry

UC2 v150 and v151 licensee 1 store 82-byte BSP nodes. After the vertex
count, two leaves and three section, vertex and lightmap fields occupy
ten bytes in total. The surface index still takes four bytes on disk.
Use its low unsigned 16 bits. The surface base, normal and texture vector
indices each use the low signed 16 bits of a four-byte slot. The upper
bits may contain unrelated data. Keep the PC layout for licensee 0.

Verified with 14 demo map files and 58 cooked maps. For each of the
58 maps with a PC companion, the exported triangles matched exactly
after sorting by their three ordered glTF positions. This checks shape
and winding independently of material grouping. It does not test
external mesh packages, texture resolution or gameplay collision.

## UE2 (UT2004 / UC2) characters

- **UE2 v94 licensee 14 packages: bodies are `Deca*` objects, not
  `USkeletalMesh` (2026-12-11).** Layout worked out from sample bytes, checked by parsing all 96 `ecaSkin`, 48 `ecaMesh` and 29 `ecaAnim`
  exports to their exact end and rendering all 24 bodies. Reader:
  `assets/ue1/eca.rs`.
  - `ecaSkin`: props, i32 NumPoints, i32 NumWedges, TArray bones (FName,
    i32 flags, 4×i16 quat /16383, 3×i16 pos /100, i32, i16 parent, u16),
    TArray sections (u16, i32, u16 material, TArray<u16> wedge indices,
    i32 count, i32 kind 2=list 3=strip, i32), TArray 3x4-float inverse binds,
    TArray points (pos, normal floats), TArray influences (u16 point, u16
    bone, f32 weight), i32, TArray wedges (f32 u, f32 v, u16 point), TArray
    point faces (14 bytes), TArray edges (26 bytes on disk, 28 in memory).
  - Bones keep the UE2 rule (root unconjugated, children conjugated): the
    inverse binds match only that way. The importer already flipped the PSK
    Y axis (quat x,-y,z,-w; pos and points -y; wedge swap), so data is engine
    space as-is. Strip triangles swap corners on odd steps; stored order then
    matches the stored normals.
  - `ecaMesh`: UPrimitive (box, sphere), TArray<obj> skin LODs (best first),
    obj DefaultAnim, obj anim, FVector origin, FVector scale, 3×i32 rotator,
    TArray<obj>, TArray of 100-byte weapon attachments (i32, bone, tag,
    floats), obj last skin. The anim link is an import into a sibling animation package.
  - `ecaAnim`: props, TArray bones (same struct; last u16 = byte offset of the
    bone inside a key record, flags bit0 = no position, bit1 = no rotation),
    TArray sequences (u16 first key, u16 keys, f32 rate, TArray<f32> key times
    as 0..1 fractions plus a loop sentinel, FName name, FName group, f32
    frames), TArray<u8> key records, i32 record size.
  - Skins: no texture refs in the mesh; the owning classes name skins as
    `PlayerSkins.<Name>BodyA` (slot 0) and `<Name>HeadA` / `HeadB` (slot 1).
    Some bodies have a third slot with no named skin.

- **Load characters by name.** In `HumanFemaleA.ukx` the first SkeletalMesh
  export is `MercFemaleB` (31 bones); the tracer `MercFemaleA` has 39 bones,
  89 anims (`BipedFemaleA`), 2490 verts, 2 slots. Unnamed loads give the wrong
  mesh.
- **Skins live in another package.** `MercFemaleA` slot textures
  (`MercFemaleABodyA`, `MercFemaleAHeadA`) are imports resolved from the live
  UT2004 `Textures/PlayerSkins.utx`. `DemoPlayerSkins.utx` uses different
  names (`MercFem1_Body`) and does not resolve them.
- `IrMeshMaterial.texture_ref` on real UE2 meshes is a package `ObjectRef`
  (usually a negative import), not a slot index. `validate_closure` still
  assumes a slot index; do not run it on real UE2 closures.
- **UC2 textures omit the `Format` property.** Infer it from the base mip's
  byte count (4 Bpp RGBA8, 3 Bpp RGB8, 1 Bpp P8, 0.5 Bpp block-aligned DXT1).
  Palette-less P8 gets the engine's grayscale ramp (`UTexture::PostLoad`).
  Verified on 419 textures from `UC2PlayerPictures.utx` and
  `UC2PlayerSkins.utx`.
- UE1 and UE2 disagree on texture format codes: UE1 6/7 = DXT3/DXT5, UE2 7/8
  (per UEViewer `GetTexturePixelFormat`).
- Legacy `EPolyFlags` used for blend mode: Masked 0x02, Translucent 0x04,
  Modulated 0x40, AlphaBlend 0x20000. PBR defaults when the source has no
  maps: roughness 0.8, metallic 0.0, reported on `FidelityReport.defaulted`.
- `PD_Hell.un2` is Unreal II v110 (pre-112 StaticMesh layout); UT2004 `.usx`
  samples are v126.
- **Unreal II Steam (v110, licensee `2481` and `2609`)**: both licensee
  versions use the same 1-byte `UTexture` tail and 16-byte BSP node extra.
  `GraysonT.utx`, `JungleT.utx`, and `SulferonT.utx` use `Format = 10`
  (`TEXF_G16`, 16-bit LE grayscale -> high-byte grayscale RGBA8). `GrantT.utx`
  contains only `FinalBlend` wrappers and 0 `Texture` exports; `M09a.usx`
  is an empty 0-export stub. Verified on Steam Unreal II (2026-12-01): 47/47
  `.un2` maps, 34/35 `.usx` static meshes (`M09a.usx` empty), 55/57 `.utx`
  bitmap packages (other 2 FX/material-only), and 77/77 `.uax` sounds convert.
- **UC1 (`XBoxGame.umd`) and UC2 (2026-12-01)**: unpacking `XBoxGame.umd` yields
  139 readable v119 (`lic=28/30`) packages; all 7/7 `.ukx` characters and 88/91
  `.utx` texture packages export (`CheckerFXUC.utx` is `TexPanner`-only,
  `DefaultFluid.utx`/`gooseFX.utx` have 0 exports), while 3/3 Xbox `.usx` and
  16/16 stub `.uax` (audio is in XACT `.xwb/.xsb`) remain unsupported. UC2 PC
  spot-checks (`K_Female.ukx`, `K_Male.ukx`, `K_Liandri.ukx`,
  `S_LI_Architecture.usx`, `CTF-Judgment.unr`, `CIN_Stadium_Tex.utx`) convert
  cleanly; `XboxStaticMeshes/*.usx` (`lic=1`) fail cleanly because geometry
  lives in `.xpr`.
- Known gap: UT2004 `WarfareFonts.utx` fails on an FString property holding a
  lone-surrogate UTF-16 code unit.
- **UE1-3 IR bone rotations are Unreal's legacy quaternions**, inverted for
  every non-root bone; `IrSkeleton::global_bind_matrices` on a UE2 skeleton
  puts MercFemaleB's head bone at x=62 while its head vertices are at z=200.
  Conjugate non-root rotations first (`mixer::retarget::bind_positions` with
  `BindConvention::LegacyUnreal`). The UE5 reader stores standard rotations,
  so the glTF exporter (which assumes legacy) gives wrong joints for a UE5
  skeleton: checked 2026-12-01, `nf_b_foot_R` lands at glTF y=2.8 m instead
  of 0.18 m.

- **UT2004 player meshes are placed by `ULodMesh` fields, not the skeleton.**
  HumanFemaleA meshes: `MeshOrigin` (0, 0, 105), `RotOrigin` yaw -16384,
  `MeshScale` 0.44. Now kept as `IrSkeletalMesh::legacy_placement`; the
  UT2004 `#exec MESH ORIGIN` takes yaw/pitch/roll as `RotOrigin >> 8`.
- **No hand-written UE2 skeletal meshes.** `FStaticLODModel::SkinningData`
  (UEViewer `UnMesh2.h`: "floating stream format") is undocumented, so a
  playable UT2004 mesh comes from `ucc make` importing a PSK, not from a
  package writer.

## UE1 (UT99 / Unreal) vertex meshes

- **`LodMesh` and `Mesh` exports convert to glTF morph targets.** Every frame
  is a full set of packed `FMeshVert` words (X:11, Y:11, Z:10 signed, raw
  integers, no /8 scaling unlike the `.3d` files). The in-game pose is
  `RotOrigin * ((v - MeshOrigin) * MeshScale)`. Wedge indices skip the
  `SpecialVerts` block at the start of each frame. Verified 2026-11-30: all
  542 `LodMesh`/`Mesh` exports in UT99 `BotPack.u` (198), `UnrealShare.u`
  (232) and `UnrealI.u` (112) convert; all 50 in `UPak.u` parse in tests.
- **UE1 vertex-mesh triangles must be re-wound for glTF.** With the exporter's
  Y/Z swap, raw winding gives negative signed volume on 50 of 50 `UPak.u`
  meshes; swapping corners 0 and 1 fixes it.
- **UT99 player models carry no mesh textures.** The player class whose
  `Mesh` default is the model (`TMale2` for `Soldier`) names the skin in
  `DefaultSkinName` ("SoldierSkins.blkt"), and the game script assigns
  `<skin><n>` per slot, with face variants like `blkt4Malcom`. The converter
  does the same: slot texture index *i* draws `Blkt<i+k>` (k = 0 or 1,
  whichever resolves more), loading the skin package from the `Textures`
  folder. Soldier, Commando, FCommando, SGirl and Boss come out fully
  textured. Classes that set `MultiSkins`/`Skin` instead are honoured too.

- **UT99 Dreamcast (`BOTPACK.U`, `DCEXTRA.U`, `DCTEX.UTX`, `DCMINITEX.UTX`,
  `*.UNR`, `*.PVR`, `*.ADX`)**:
  - `.UNR` maps (`DM_BARRICADE_DC`, `DOM_HOOD_DC`) are standard UE1 v69 packages
    and convert directly; `*.DAT` (`ENTRY.DAT`, `DM_DECK16_DC.DAT`) are
    interleaved linear-load streams (`UMOD` magic at offset 0 for `ENTRY.DAT`,
    dependency headers injected mid-stream in `*_DC.DAT`).
  - `.UTX` mipmaps store Sega PowerVR `PVRT` payloads (`VQ`, `VQ+Mipmaps`,
    `Twiddled`, `Twiddled+Mipmaps`, `Rectangle` in `ARGB1555`, `RGB565`,
    `ARGB4444`) with no `Format` property on the `UTexture` (`DCTEX.UTX`: 233,
    `DCMINITEX.UTX`: 23, plus standalone `DCGAME.PVR`).
  - Secret Level's `ULodMesh` leaves PC `Verts` and `Faces` empty and appends
    five arrays: `TArray` strips (`mat, flags, first, count`), strip indices
    (`u16`), compressed frame vertices (`u16` stream: bit 15 = 15-bit signed
    5-bit delta `(dx, dy, dz)` from previous vertex in the same frame; bit 15
    = 0 = 31-bit `(w0<<16)|w1` with `X = 10b*2, Y = 11b, Z = 10b`), `u32`
    frame offsets, and strip `(u8 u, u8 v)` coordinates. Strip indices already
    address `0..FrameVerts` directly (do not re-add `SpecialVerts`). Verified
    all 257 meshes in `BOTPACK.U` convert cleanly, and closed-shell signed
    volumes (`AutoML`, `Trans3loc`, `Flag1M`, `MedBox`) match positive PC
    volumes.
  - `DCEXTRA.U` `USound` prepends four zero bytes before a `RIFF/WAVE` header
    using `wFormatTag = 0x0020` (Yamaha AICA 4-bit ADPCM); voice directories
    (`VOICE*/`) contain standard CRI `.ADX` streams.
- **UT99 PlayStation 2 (`PSX2SHIP.UMD`, `PSX2LINS.UMD`)**:
  - `PSX2SHIP.UMD` is a standard UMOD container with 5 character `.utx` packages
    (388 textures, row-major P8, no GS swizzle). `PSX2LINS.UMD` holds 57
    `.lin` linear-load streams (`e0 fc 11 16` prefix).

## Weapons (UT99 / UT2004), 2026-12-01

- UT2004 1st/3rd-person weapon meshes (`Animations/Weapons.ukx`) reference
  Shaders/FinalBlends in `Textures/WeaponSkins.utx`; `convert` follows them
  with the map loader's slot resolution through the game folders, so no
  `--skins` is needed. 28/28 meshes validate, 47/48 slots textured (one
  ShockRifle_1st effect slot left).
- UT2004 pickups and props are `StaticMesh` exports (`StaticMeshes/
  WeaponStaticMesh.usx` etc.); `convert --asset <StaticMesh>` writes a
  textured, unskinned glTF. 38/38 validate, 35 fully textured.
- UT99 weapon ammo counters (`FlakAmmoLED`, `AmmoLed`, `miniammoled`) are
  `ScriptedTexture`s drawn at run time; their `SourceTexture` is exported as
  the background.

## UE1 maps (`.unr`)

- **UE1 v60–61 `UModel` (Unreal Gold campaign maps: 54 of 55 `.unr`)**:
  `FSphere` omits its `f32` radius at `version <= 61` (12 bytes; radius is
  `version > 61`), and `UModel` stores 5 compact object refs (`Vectors`,
  `Points`, `BspNodes`, `BspSurfs`, `Verts`) instead of inline arrays. Each
  referenced `UDatabase` export starts with `skip_state_frame` + property list +
  `i32 count, i32 max`: `Vectors`/`Points` store `FVector`s, `BspNodes` stores
  nodes with `Zone0`/`Zone1` as compact indices (identical to bytes for 0..63),
  `BspSurfs` stores UE1 surfs, and `Verts` stores `(pVertex, iSide)` compact
  pairs. Verified on all 54 v60–61 maps in Steam Unreal Gold (2026-11-30).
- **`ULevel` layout (v60+)**: state frame if `RF_HasStack`, property list,
  `Actors` as a TTransArray (i32 count, i32 max, compact refs), then URL
  (4 FStrings, options array, port i32, valid i32), then the `Model` ref.
- **`UModel` reading order** after UPrimitive props + bounds: Vectors,
  Points, Nodes, Surfs, Verts. Node: 25 bytes of plane/zone mask/flags,
  then iVertPool, iSurf and 7 more compacts, NumVertices u8, then 8 bytes.
  Surf: Texture, PolyFlags u32, pBase, vNormal, vTextureU, vTextureV,
  iLightMap, iBrushPoly, PanU i16, PanV i16, Actor.
- **BSP UVs**: `u = (dot(p - Points[pBase], Vectors[vTexU]) + PanU) / USize`.
- **BSP polygon winding is not reliable from the first triangle**: node
  polygons often start with collinear corners. Orient each polygon with
  Newell's normal against `Vectors[vNormal]` and drop zero-area fan slivers.
  UT-Logo-Map: 37/37 triangles agree with the surface normal after that.
- **Skip surfaces** flagged Invisible (0x1), FakeBackdrop (0x80) and Portal
  (0x04000000).
- **UE1 class defaults are at the end of the class export.** UE1 class
  exports have a Null class ref. The defaults property list is found by
  scanning back from the end for a start offset whose list parses to exactly
  the end *and* where the UClass tail (ClassFlags, Guid, Dependencies,
  PackageImports, ClassWithin, ClassConfigName) ends exactly there. A plain
  back-scan gives many false hits. Finds all 166 real classes in `UPak.u`
  (the other 112 Null-class exports are named `None`, not classes) and 358
  of 360 in UT99 `UnrealShare.u`.
- **Actor visuals come from the class chain.** Pickups and decorations set
  `Mesh`/`DrawType` only in class defaults, so the converter walks
  class -> `super_field` across packages (`Botpack` -> `Engine`), applies
  defaults root class first, then the instance's own properties. Object refs
  in defaults index the class's package, not the map. DM-Deck16: 69 pickup
  and weapon actors placed this way. Instances can override to a sprite
  (`Barrel0` in DM-Deck16 sets `DrawType=1`), which stays an empty node.
- **Movers draw their own brush model** (`DrawType` 3, `Brush` property): the
  brush `Model` has its own built BSP, read with the same node/surf reader,
  in coordinates relative to `PrePivot`. CSG `Brush` actors are skipped.
- **Procedural textures have no pixels to export.** `FireTexture`,
  `WaveTexture` and friends (e.g. `BotPack.top3`) are generated at runtime;
  they stay unresolved in `map.json`.

## UC2 Xbox XPR1 and static meshes

- The December 9 prototype's v150/licensee-1 `S_LI_Architecture.usx` has
  inline packed vertices, float UVs and 16-bit strip indices. The first
  mesh has 1,450 vertices and 860 nondegenerate triangles, and unpacking
  its signed shorts using the stored scale and offset matches its bounds.
- The Avaris v151 Xbox packages can store vertex and UV arrays in
  `*_uma.xpr` and per-section indices in `*_pb.xpr`. The
  `FlakCannon3rdP` export in `S_Weapons.usx` references 883 vertices
  and UVs in `Natives_uma.xpr` and a 1,272-index strip in
  `Natives_pb.xpr`. The section's declared index range matches the
  decoded push buffer.
- XPR1 directory offsets are relative to the end of the 12-byte file
  header. Bulk offsets are relative to the data block.
  `FlakCannon_a_uma.xpr` contains a single animation array named
  `FlakCannon_anim`. Texture resources are present in `Natives.xpr`,
  including `FX_MuzzleFlash_FlakCannon_01`.

## UE2 maps (`.ut2`)

- **`ULevel` header is the same as UE1** up to the `Model` ref (actors
  TTransArray, URL, port 7777, valid, model). Checked on CTF-Magma (v127).
- **UE2 `FBspNode`**: Plane, ZoneMask, NodeFlags, then 7 compacts (iVertPool,
  iSurf, iBack, iFront, iPlane, iCollisionBound, iRenderBound), then
  ExclusiveSphereBound (FSphere, 16 bytes), iZone[2] (bytes), NumVertices
  (byte), iLeaf[2] (i32), then iSection, iFirstVertex, iLightMap (i32).
- **UE2 `FBspSurf`**: Material, PolyFlags u32, pBase, vNormal, vTextureU,
  vTextureV, iBrushPoly, Actor (compacts), Plane (16), LightMapScale (f32).
  No iLightMap and no PanU/PanV (panning is baked into pBase).
- **UE2 `FVert`** is still two compacts (pVertex, iSide). CTF-Magma: 296
  vectors, 1288 points, 979 nodes, 343 surfs, 18961 verts.
- **Map imports carry the class name**, so an import is matched to the
  export with the same name *and* class (BotPack has a `Palette` and a
  `FireTexture` both named `bluestuff`).
- **UE2 terrain** (`TerrainInfo`): `TerrainMap` is a G16 texture (format
  10, 16-bit heights); vertex `(x, y)` is at `Location + ((x - W/2) *
  Scale.X, (y - H/2) * Scale.Y, (h - 32768) * Scale.Z / 256)`. Checked on
  ONS-Torlan: all PlayerStarts sit 0.3-0.5 m above the terrain under them
  (their collision half-height). `Layers[i]` are tagged TerrainLayer structs
  (`Texture`, `AlphaMap`, `UScale`, `VScale`); `QuadVisibilityBitmap` is a
  DWORD array, one bit per sample, 1 = drawn. `TerrainScale.Z` can be
  negative.
- **Terrain layers in glTF** (2026-12-01): baked into one texture per
  terrain, 8 texels per heightmap quad (max 4096 px): layer 0 everywhere,
  each later layer blended over by its alpha map (one alpha sample per
  heightmap vertex, bilinear) and tiled every `UScale * width` world units.
  ONS-Torlan's 6 alpha maps are 128x128 RGBA with the weight in alpha and
  RGB a constant 127; greyscale maps (constant alpha) use red.
- **Actor skins**: UE2 `Skins` is a dynamic array (type 9: compact count,
  compact refs); `Skins[i]` replaces static-mesh material *i*. UE1 follows
  `UMesh::GetTexture`: `MultiSkins[texture index]`, else the mesh texture
  unless it is slot 0 or empty, else `Skin`.
- **Animated textures**: a texture's `AnimNext` chains frames (loop back to
  the first); `MaxFrameRate` is the speed, 0 = one frame per rendered
  frame. Exported as extra PNGs listed in `map.json` and in the glTF
  material's `extras.unrealizer_animation`. DM-Morpheus: `jptrimA`, 2
  frames at 2 fps.
- **UE2 class defaults** use the UE1 tail plus up to two trailing FName
  arrays after ClassConfigName (HideCategories, ...). With that, the same
  back-scan finds 10/10 classes in `XPickups.u` and 279/281 in `Engine.u`.
- **UE2 `StaticMesh.Materials`** is a tagged array: compact count, then each
  FStaticMeshMaterial element is its own tagged property list
  (`EnableCollision` bool, `Material` object, `None`). Section *i* draws
  material *i*.
- **Negative `DrawScale3D`** is used to mirror static meshes (CTF-Magma);
  it goes to the glTF node scale as is, and glTF flips winding for a
  negative-determinant transform just as the engine does.

## UE3 PC, PS3 & Xbox 360 (`*.upk`, `*.ut3`, `*.xxx`, `*.tfc`), 2026-12-01

- **UT3 Xbox 360 (`v514`, `licensee=0`, big-endian) differs from standard `v514+`**:
  - `FObjectExport` still omits `ComponentMap` (68-byte exports instead of PC v512 72-byte).
  - `FStaticMeshSection3` omits the `v514` `TArrayOfArray<int, 2>` (`f30`) field; reading `f30` consumes `VertexSize = 12` and skips straight into float vertex positions. After skipping `f30` for big-endian `v514` `licensee=0`, Xbox 360 static meshes (`S_ASC_Floor_SM_StairsSid01`, `S_EV_FogSheet_01`, `S_Necris_Nano_Gas_Cone01` in `DM-Sanctuary.xxx`) and `RB_BodySetup` collision convert cleanly.
- **UE3 `.tfc` texture streaming (`TextureFileCacheName`)**:
  - Cooked console packages (`CHARTEXTURES.TFC` / `TEXTURES.TFC` on PS3; `CharTextures.tfc` / `Textures.tfc` on Xbox 360) keep lower mips inline and mark high-res top mips with `BULKDATA_STORE_IN_SEPARATE_FILE` (`0x1`) + Zlib (`0x2`) or LZX (`0x80`) + `BulkDataOffsetInFile` into `<TextureFileCacheName>.tfc`. Seeking directly to `BulkDataOffsetInFile` and reading `BulkDataSizeOnDisk` bytes streams top mips up to `1024x1024` (`CH_IRONGUARD_MALE_SF.XXX` 155 PNGs, `CH_IRNM_Blaine_SF.xxx` 18 PNGs) without loading the 225–660 MB `.tfc` into memory.
  - Xbox 360 textures (including streamed `.tfc` mips) untile cleanly with `XGAddress2DTiledOffset` (32x32 macrotiles, 2-byte/4-byte block swap, and packed 16 px mip-tail skip).
- **UE3 maps (`StaticMeshActor`, `InterpActor`, `KActor`, `StaticMeshComponent`)**:
  - Map actors carry `RF_HasStack` (`0x0200_0000_0000_0000` in 64-bit `ExportEntry::flags`), so serialization starts with a 28-byte+ `FStateFrame` (`Node`, `StateNode`, `ProbeMask` u64, `LatentAction` i32, `StateStack` count * 12, and `Offset` i32 when `Node != 0`) before `NetIndex` and `FPropertyTag`s.
  - `StaticMeshComponent` starts with `TemplateOwnerClass` (`i32`), an 8-byte `TemplateName` (`FName`) when template flag `0x0000_0004_0000_0000` is set, then `NetIndex` and `FPropertyTag`s (`StaticMesh`, `Materials`, `Scale`/`Scale3D`/`Translation`/`Rotation`, `HiddenGame`). Verified on UT3 PC (`DM-Deck.ut3` 4772/4772 actors, `DM-Sanctuary.ut3` 4310/4310 actors), PS3 (`DM-DECK.XXX` 4666 actors), and Xbox 360 (`DM-Sanctuary.xxx` 4415 actors).
- **UE3 World BSP (`Level` -> `UModel`), Terrain (`UTerrain`), Lights, and Console Collection Actors (2026-12-01)**:
  - **World `UModel`**: `Level` serializes `NetIndex` + properties + `TTransArray<AActor*>` + `FURL` (4 `FString`s + `Op` array + `Port` + `Valid`) + `Model` `ObjectRef`. After properties + 28-byte `FBoxSphereBounds`, `UModel` stores `Vectors` (`TBulkArray<FVector>`, elem 12), `Points` (`TBulkArray<FVector>`, elem 12), `Nodes` (`TBulkArray<FBspNode>`, elem 64 with `NumVertices u8` at offset 54 on both LE PC and BE PS3/Xbox 360), `Surfs` (`TTransArray<FBspSurf>`, 56 bytes/surf starting with `Material`, `PolyFlags`, `pBase`, `vNormal`, `vTextureU`, `vTextureV`), and `Verts` (`TBulkArray<FVert>`, elem 24 starting with `pVertex`). UE3 BSP UVs divide by a canonical `128.0` (`u = dot(d, u_vec) / 128.0`), not by texture dimensions. Verified `DM-Deck.ut3` / `DM-DECK.XXX` = 7,233 BSP triangles, `WAR-Torlan` PC/PS3/Xbox360 = 2,991 BSP triangles.
  - **UE3 `Terrain`**: `Terrain` omits `DrawScale3D` when equal to the UT3 class default **`[256.0, 256.0, 256.0]`** (observed on `WAR-Torlan` `Terrain` #2); `TERRAIN_ZSCALE = 1.0 / 128.0` around mid-height `32768`. Immediately after `None`, `Terrain` serializes `Heights` (`i32` count + `u16` grid), `InfoData` (`i32` count + `u8` flags where bit `0x01` is `TID_OrientationFlip` diagonal flip and bit `0x02` is `TID_Visibility_Off`), and `AlphaMaps` (`i32` count + `i32 len` + raw `u8` arrays). Layer textures resolve `Layers[i].Setup` -> `TerrainLayerSetup.Materials[0].Material` -> `TerrainMaterial.(Material, MappingScale)` (default `4.0`). Verified `WAR-Torlan` (PC/PS3/Xbox360) = 106,390 terrain triangles, `Xbox360 DM-Sanctuary.xxx` = 524,288 terrain triangles.
  - **UE3 Lights & `KHR_lights_punctual`**: Light components (`PointLightComponent`, `SpotLightComponent`, `DirectionalLightComponent`, `SkyLightComponent`) store `LightColor` as `FColor::DWColor()` (`u32`, endian-safe `(dw >> 16) & 0xff` R / `(dw >> 8) & 0xff` G / `dw & 0xff` B) converted from sRGB to linear RGB. Since Unreal lights aim along `+X` and glTF `KHR_lights_punctual` shines along `-Z`, compose `-90°` around `+Y` (`[0, -FRAC_1_SQRT_2, 0, FRAC_1_SQRT_2]`) after `rotator_to_gltf_quat`.
  - **Console `StaticMeshCollectionActor` & `StaticLightCollectionActor` (PS3 & Xbox 360)**: UT3's console cooker merges static components into collection actors holding `StaticMeshComponents` / `LightComponents` (`ArrayProperty<ObjectRef>`) followed immediately after `None` by `refs.len()` raw 64-byte row-major `FMatrix` actor transforms (no extra count prefix). Note: `StaticMeshComponent` `Scale3D`/`Translation` stay on the component and are NOT baked into the `FMatrix`. Expanding collections brings PS3 `DM-DECK.XXX` to 4,666 actors / 659 lights and Xbox 360 `WAR-Torlan.xxx` to 3,031 actors / 311 lights.
- **UT99 Bonus Pack 4 UE1 `SkeletalMesh` & `Animation` (`SkeletalChars.u`, 2026-12-01)**:
  - `SkeletalChars.u` stores animations in an export of class `Animation` (not `MeshAnimation` — `SoldierAnim`, 48 `RefBones`, 68 `Moves`/`AnimSeqs`), with `KeyTime` stored in seconds (`<= track_time`) and occasional empty `key_time` vectors across multi-key tracks (synthesized uniformly as `k / rate`).
  - `VBoneInfIndex` / `VBoneInfluence1` assigns multiple bone weights to individual vertices, so per-vertex influences must be accumulated as `Vec<(usize, f32)>` rather than overwriting with an `Option`. Verified `SkeletalChars.u`: `NewXan` (915 verts, 47 bones, 68 anims, `SteveXan.png`), `WarMachineBoss` (933 verts, 47 bones, 68 anims).
- **UT3 Console Audio (`SoundNodeWave` PS3 `.msf` & Xbox 360 `.xma`, 2026-12-01)**:
  - PS3 `SoundNodeWave` stores Sony MSF (`MSF\x02...`), decoded directly to 16-bit PCM WAV via `ffmpeg`.
  - Xbox 360 `SoundNodeWave` stores a 12-byte big-endian `(fmt_sz, seek_sz, data_sz)` header, big-endian `XMA2WAVEFORMAT` (`fmt_sz >= 44`: version 3 or 4, `num_streams`, `loop_count`, `sample_rate`, `avg_bps`, `block_size`, `samples_encoded`, `block_count`, `channels`), seek table, and raw XMA2 payload. Repacking into a 52-byte little-endian `WAVE_FORMAT_XMA2` (`0x0166`) `RIFF/WAVE` lets `ffmpeg` decode directly to 16-bit PCM WAV. Verified 28/28 voice lines on both PS3 `DM-DECK_LOC_INT.XXX` and Xbox 360 `DM-Deck_LOC_int.xxx`.
- **Console Linear-Load Maps (UT99 PS2 `.lin`, UT99 Dreamcast `*_DC.DAT`, UC1 Xbox `.lin`, 2026-12-01)**:
  - Package 0 inside linear-load streams stores its Name, Import, and Export tables sequentially right after the summary header (`Package::parse_sequential`), while export `serial_offset` values remain PC-side offsets unusable inside the stream.
  - World `UModel` BSP starts with `None` + 41 zero bytes (`FBox` + `FSphere`) followed by `Vectors`, `Points`, `Nodes`, `Surfs`, and `Verts`.
  - Dreamcast `DM_AGONY_DC.DAT` records actor property lists after the world BSP. Idle state frames repeat the class reference and have an all-enabled probe mask. Matching the class and serialized size against Package 0 and checking the actor's `Level` reference recovers placements. Ambiguous export names use class-and-offset labels. Pickup meshes and class defaults can come from the companion `BOTPACK.U`. Stream-local mesh bodies and mover brush geometry require further offset recovery.
  - In UT99 PS2 `.lin`, lazy dependency preloads (e.g. `Fire.WetTexture` / `hubeffects`) inject dependency package/class data mid-`FBspSurf` immediately after `Texture` (`ObjectRef`), occasionally on the very last surface (`dom-osiris.lin` surf 209/210). Resyncing requires checking either subsequent surfaces (`min(6, remaining)`) or, when `< 6` remain, matching the immediately following `Verts` header with `nvt >= max_vp` computed from `Nodes`. Verified **54/54** UT99 PS2 `.lin` maps (`dm-deck16.lin` = 4,531 tris / 28/28 textures, `dm-hood.lin` = 2,343 tris / 20/20 textures).
  - PS2 P8 mip skip positions locate embedded texture bodies against the virtual export offsets. In `dm-agony.lin`, some stripped top mips retain the virtual skip over the missing compact count and pixels. For example, `DeckSm1` keeps the virtual span of its 256×256 mip while the first stored mip is 128×128. Its BSP UVs still use 256×256. Palette bodies carry no skip position. The decoder matches their colors against the texture's `MaxColor` and `MipZero`, with resident tables and palette candidates from `common.lin`.
  - **UC1 `.lin` files** frame chunks as `[u32 raw_size][u32 comp_size][zlib 0x78 ...]`, store `u16`-length names (`uses_uc1_names()`), and follow UE2 `FBspNode`/`FBspSurf` layouts (`TexPanner`/`Cubemap` material refs included). Verified **32/32** playable UC1 `.lin` maps (`BR-*`, `CTF-*`, `DM-*`, `DOM-*`).
  - The v119/30 `BR-Adrift.lin` byte probe found 430 idle `StaticMeshActor` frames. The frames repeat the class ref, have an all-enabled probe mask and a compact `-1` code offset, and carry a native `PointRegion` value. Their property-list lengths match the actor export sizes as a group. Three local mesh records retain virtual offsets in their raw-triangle trailers, which identify the exports even when the recorded bodies are shorter than their package sizes.
- **Unreal II Golem (`.gem` / `LGEM`), 2026-12-01**:
  - **Container**: 128-byte LE `u32[32]` header (`hdr[0]="LGEM"`, `hdr[1]=1`, `hdr[2]=file_size`), Latin-1 NUL-separated string table (`hdr[3..6]`), 64-byte objects (`hdr[6..8]`), 16-byte imports (`hdr[8..10]`), `u32` value pool (`hdr[10..12]`), and 16-byte typed properties (`hdr[12..14]`: `val_type` 1=int, 2=f32, 3=string, 4=signed 1-based object/import ref; `array_index = type_and_idx >> 16`). All 226 shipped `.gem` files use skeletal `GemBlueprint` → `GemModel` (0 `GemPointFrames` files exist).
  - **Geometry & Skeleton**: `GemBoneHierarchy` = `BoneCount * 88` bytes (`name_idx`, `parent_idx`, `t[3]`, RH `q[4]`, `s[3]`); `GemBonePoints` = `BoneCount*4` + `PointCount*16` (`pos[3]`, `u16 wc`, `u16 ws`) + `WeightCount*8` (`u32 bone`, `f32 w`) + `NormalCount*16`; `GemVertices` = `VertexCount*10` bytes (`u16 pt, norm, uv, col` at offset 0); `GemTexUVFrames` = `TexUVCount*8` bytes (`f32 u, v`); `GemTriangles` = `80`-byte header (`tri_count = u[0]`) + `tri_count*8` (`u16 mat, v0, v1, v2`, CCW outward in Golem Y-up RH).
  - **Materials**: `GemMaterials` stores `MaterialCount * 32 + LevelCount * 320` bytes (`mat[i]` `u[0]=slot_name`, `u[2]` `lvl_start=(u[2]>>16)`/`lvl_count=((u[2]>>8)&0xff)`; `lvl[lvl_start]` `u[17]` = texture name string index). Variants also specify `GemBlueprint.Material` (`MattT.<Group>.<Mat>`) and `CommonBlueprint`.
  - **5-byte Animation Keys (`GemBoneFrames`)**: Payload holds `UsedBoneCount` `u32` string-table indices naming the animated bones (`file.str_at(idx)`), `t_mask`/`r_mask`/`s_mask` (`FrameCount * ceil(ub/8)` bytes), `FrameCount * 16`-byte frame info, `tc*12`-byte translations, `rc*5`-byte rotations, `sc*12`-byte scales. Each 5-byte rotation encodes `[axis_oct_24 | angle_16]` with sign bits `23(X), 22(Y), 21(Z)` and 21-bit octahedral L1 projection (`M=2047`, `a=(v24>>11)&0x3ff`, `b=v24&0x7ff`; fold `(2048-a, 2047-b)` when `a+b>2047`; `iz=2047-ix-iy`) plus angle `ang16 / 65536 * 2*pi` applied as `q_bind * q_delta` (`min |qdot| = 0.9999998` across 913/913 keys vs `ArmorAnimsAimDn_Fr01.FT.psa`), while translation keys add `q_bind`-rotated delta (`max err = 1e-6`).
  - **Modular `AttachStaticMesh` & Cross-Category Imports**: Shipped Unreal II weapons (`AssaultRifle.gem`, `RocketLauncher.gem`, `SniperRifle.gem`, etc.) and modular characters (`Neban.gem`, `Troopship.gem`) store a 3-vertex dummy skeleton rig inside `.gem` and attach `.usx` `StaticMesh` parts via indexed `GemBlueprint` properties `AttachStaticMesh[i]` (`MalekythM.Weapons.AR_Gun`) + `AttachStaticMeshNode[i]` (bone name). StaticMesh Unreal coordinates `(x, y, z)` (`+X` forward, `+Y` right, `+Z` up) map by `+90°` around Z (`(-y, x, z)`, `det = +1` keeping winding and normals) added to the target bone's Unreal IR bind-pose world position and rigid-weighted (`1.0`) to that bone. Cross-category imports such as `KaiTransformation.gem` (`Meshes/Characters/Kai/`) importing `Tosc` (`Meshes/Creatures/Tosc/`) resolve via sibling category scan under `Meshes/`.

## glTF hand-off

- **The Khronos glTF validator must report 0 errors** before calling an
  export UE-ready. Fixed 2026-11-30: morph-target POSITION accessors need
  exact min/max, animation sampler inputs need min/max, animation outputs
  must not use an ARRAY_BUFFER buffer view, and UE2 skin influences must be
  merged per bone, cut to the 4 heaviest and renormalized (MercFemaleA had
  282 errors from that).
- **Shipped UT2004 static meshes carry zero normals and NaN UVs** (e.g.
  `vegemitekid` in AS-BP2-Outback). glTF forbids both, so the exporter
  normalizes normals (zero -> +Y) and writes non-finite UVs as 0. After that
  fix, 213 of the 214 converted UT99 + UT2004 stock maps were validated and
  all report 0 errors (2026-12-01).

- Blender 5.2 merges split glTF vertices on import (MercFemaleA 2490 -> 2421)
  but keeps all 39 bones and 89 actions; `Idle_Rest` deforms the mesh. That is
  the interim Phase C proof; UE 5.8 Interchange import is still open.
- Image URIs are not percent-encoded; fine for UE texture names, which have no
  spaces.

> **Canon review note (2026-11-30):** (1) Unversioned UE4/UE5 packages: since PR #56 the reader takes the engine version from `--ue X.Y` or `UNREALIZER_UE_VERSION` (with `--usmap` for unversioned properties) and refuses with the "unversioned" error only when neither is given. (2) UC2 static meshes: since PR #55 each `FStaticMeshSection` starts with an `i32` `IsStrip` flag. Only strip sections are triangle strips whose `NumFaces` counts indices; non-strip sections are plain triangle lists whose `NumFaces` counts triangles. (3) "The UE5 reader stores standard rotations" refers to the editor-save `assets::ue5::skeleton` reader only. The cooked `assets::ue45::skeletal_mesh` reader (PR #56) conjugates child rotations into the legacy UE1-3 convention, so its glTF joints are correct. (4) Dates written 2026-12-01 are UTC (evening of 2026-11-30 Pacific).

## UE4 cooked assets & UT4 (2026-12-01)

- **UT4 (`++UT+Release-Next`, CL 3525360) is a hybrid UE4.16 / UE4.15 layout**:
  - UT4 cooks are version-less (`FileVersionUE4 = 0`) with classic tagged properties (not `PKG_UnversionedProperties`). Passing `--ue ut4` (auto-detected under `--game` via `UnrealTournament/Content/` in `GameFiles::detect_ut4`) substitutes `file_version_ue4 = 513` and enables UT4-only branches (skeletal mesh v5, `bLODsShareStaticLighting` kept, no 4.16 weighted samplers). Passing `--ue 4.15` gives `file_version_ue4 = 510`, which misreads 64-bit export `SerialSize`/`SerialOffset` (i64 starts at 511) and skips UT4-only mesh branches.
  - `GameFiles` VFS sorts patch archives (`_P.pak`) numerically by patch index (`natural_key`: `_1_P < _2_P < _10_P`) after base archives, and `/Game/`, `/Engine/`, and plugin mount points resolve case-insensitively with virtual-mount candidates.
- **Cooked `UStaticMesh` material tables live after LOD render data (UE4.14–4.22)**:
  - Serialization order: tags, `ObjectGuid`, `FStripDataFlags`, `bCooked`, `BodySetup`, `NavCollision`, `LightingGuid`, `Sockets` (`i32` count + refs), then `RenderData` LODs. When tagged `StaticMaterials`/`Materials` properties are absent on UE4.14–4.22, `read_static_mesh` reads the post-LOD tail after `DistanceFieldData`, `Bounds`, `bLODsShareStaticLighting`, `ScreenSize[8]`, 4.20+ occluder data, and the SpeedTree flag (`FStaticMaterial`: `MaterialInterface` `i32`, `MaterialSlotName` `FName`, optional `ImportedMaterialSlotName` if uncooked, and 24-byte `FMeshUVChannelInfo` gated on UE4.14).
  - `Material` and nested `MaterialInstanceConstant` chains resolve `TextureSampleParameter2D` / `Parent` / `TextureParameterValues` / `ScalarParameterValues` / `VectorParameterValues` / `BlendMode` / `TwoSided` cleanly, caching decoded materials in `MaterialCache` keyed on lowercase `(package_path_or_mesh_path, object_name)` so shared embedded exports never collide across meshes.
- **Cooked `USoundWave` audio (`ue45::sound`)**:
  - `bStreaming` is read from tagged properties. The body reads `bCooked` (`bool32`), optional `DummyCompressionName` (`FName`, fallback retry), then if `!bStreaming` reads `FFormatContainer` (cooked) or `RawData` bulk + `CompressedDataGuid` (16B); for streaming (or fallback when no format payload exists), reads `i32 NumChunks`, `FName` format, and chunks `{bCooked bool32, FByteBulkData, DataSize (>= 4.4), AudioDataSize (>= 4.19)}`.
  - Format preference is `OGG > WAV > PCM > ADPCM > OPUS > RAW`; uncompressed PCM chunks without a `RIFF` header wrap as a 44-byte canonical PCM `RIFF/WAVE` using `SampleRate` and `NumChannels`.
- **Cooked `USkeleton` & `UAnimSequence` (`ue45::skeleton`, `ue45::anim`)**:
  - `USkeleton` (requiring `file_version_ue4 >= 310` / `VER_UE4_REFERENCE_SKELETON_REFACTOR`): reads tagged properties, `ObjectGuid`, and `FReferenceSkeleton` via shared `read_ref_skeleton_into` with `USkeletalMesh` (`AnimRetargetSources`, `Guid`, `SmartNames`, and `SlotGroups` are not read).
  - `UAnimSequence` checks `Skeleton` property + optional `SkeletonGuid` (`>= 338`) and chooses its decoder by engine version: pre-4.12 property-backed, 4.12–4.22 `SerializeCompressedData` (`TransferPerTrackData` layout), 4.23–4.24 `SerializeCompressedData2`, 4.25+ `SerializeCompressedData3`, plus raw-track fallback. Decodes `ACF_None`, `ACF_Float96NoW`, `ACF_Fixed48NoW`, `ACF_IntervalFixed32NoW`, `ACF_Fixed32NoW`, `ACF_Float32NoW`, and `ACF_Identity`, mapping frame intervals as `t = k * SequenceLength / (NumFrames - 1).max(1)`. Verified end-to-end with UT4 `Bio_Rifle_1p` + `Idle_BIO` / `Shoot_BIO` in headless Blender 5.3 (`action_count = 2`, non-zero animated displacement).
- **Cooked UE4 `.umap` maps (`ue45::level`)**:
  - Supports `StaticMeshComponent`, `InstancedStaticMeshComponent`, `HierarchicalInstancedStaticMeshComponent`, `FoliageInstancedStaticMeshComponent` (`PerInstanceSMData` property array or binary `FInstancedStaticMeshInstanceData` tail accepting element sizes `64/72/80/128`, where `128` is `f64` LWC matrix and `72/80` skip trailing bytes after the 64-byte `f32` matrix, optionally preceded by `i32 bCooked`), `SkeletalMeshComponent` (`SkeletalMesh`/`SkinnedAsset`), and `LandscapeComponent` tiles (`HeightmapTexture` internal export or external package with R8G8 16-bit packed height `((r << 8) | g - 32768) / 128`).
  - Punctual/sky light components (`PointLightComponent`, `SpotLightComponent`, `DirectionalLightComponent`, `SkyLightComponent`) convert sRGB `LightColor` via IEC sRGB-to-linear transfer, apply UE4 `IntensityUnits` (dividing non-`Candelas` Point/Spot `Intensity` by `4*pi` for glTF `KHR_lights_punctual`), and default Directional intensity to `10.0`. Checked on UT4 `Example_Map` (59/60 placements, 14 punctual lights), `CTF-Face` (2,229/2,334 placements, 147 lights), and Bloodstained `m01SIP_000_BG.umap` (211 placements, 30 lights, 0 skipped).

## Full-corpus E2E audit fixes (2026-12-01)

- **Early UC2 `v140` `.usx` static meshes (`PackageHeader::is_uc2`)**: Six UC2 `.usx` packages (`S_Cin_TV.usx`, `S_LI_David.usx`, `S_Liandri_Converted.usx`, `S_NK_ArchitectureED.usx`, `S_Racing.usx`, `UI_Backdrop.usx`) are `version 140, licensee_version 0` — before UC2 switched package tables from compact indices to `int32` at `version 145` (`uses_int32_indices()`). However, their `UStaticMesh` body already writes the 52-byte UE2X quantization header (`>= 135`/`>= 137`) after `_bounds2` and uses triangle-strip sections (`strips_to_lists`). Gating StaticMesh quantization/strips on `PackageHeader::is_uc2()` (`EngineGeneration::Ue2 && (135..=151).contains(&version) && licensee_version <= 1`) keeps compact-index package tables intact while decoding all 45/45 UC2 `.usx` packages.
- **UC2 `ETextureFormat` codes 12–16 (`codecs/texture/mod.rs`)**: As observed in UC2 texture data, UC2 uses `12 = TEXF_V8U8` (2B/px), `13 = TEXF_L6V5U5` (2B/px: signed 5-bit `U` [0..5], signed 5-bit `V` [5..10], 6-bit luminance `L` [10..16]), `14 = TEXF_V16U16` (4B/px), `15 = TEXF_A8` (1B/px), and `16 = TEXF_R5G6B5` (2B/px) — diverging from generic UE2/Tribes codes `12..=14` (`CxV8U8`, `DXT5N`, `3DC`). Gating these behind `resolve_format_for_package(&pkg.header, raw)` (`header.is_uc2()`) fixes `T_NK_TechSkins.utx` (`NK_Tech_Arch_Sup04Em`, format `15`) and `T_Terrain.utx` (`Ter_Rock_RiverBasin05_Bump`, format `13`), bringing full-tier textures to 416/416 packages (17,088 validated PNGs, 0 failures).
- **UT3 StaticMesh print/render & UE4/UE5 `export-texture --all`**: Added `EngineGeneration::Ue3` `StaticMesh` support to `unrealizer print` (`crates/unrealizer-print/src/stage.rs` via `ue3::static_mesh::parse_static_mesh`) and `unrealizer render` / desktop viewer (`crates/unrealizer-viewer/src/loaders.rs` via `load_ue3_static_mesh`), unified `find_static_mesh_export`, and added `export_all_ue45` + unique-stem collision deduplication to `crates/unrealizer-cli/src/commands/export_texture.rs`.
- **Blender 5.3 & Linux Steam filesystem notes**: Unrealizer's `export-mesh` emits ASCII FBX 7.4 (`; FBX 7.4.0 project file`), which Blender 5.3's FBX importer rejects (`ASCII FBX files are not supported`; geometry is verified in Blender via glTF). Steam Linux installs use mixed-case subdirectories (`UT2004/maps`, `Unreal II/textures`), so discovery scripts resolve subdirectories case-insensitively.

> **Canon review note (2026-12-02):** (1) "Streamed `.tfc` texture data is reported as unsupported" in older notes is superseded: UE3 `.tfc` top mips now stream via `TextureFileCacheName` (PC, PS3, and Xbox 360). (2) "Xbox 360 v514 `DM-Sanctuary.xxx` hits implausible array count" is fixed: Xbox 360 v514 `FStaticMeshSection3` omits `f30`. (3) "`SkeletalChars.u` ... our UE1 path reads only `LodMesh`/`Mesh`" is superseded: UE1 `SkeletalMesh` + `Animation` now convert (`NewXan`, `WarMachineBoss`). (4) "UC2 textures omit the `Format` property" applies to `UC2PlayerPictures`/`PlayerSkins` only; `T_CharacterSkins.utx` and the UC2 format 12–16 packages carry `Format`.

## UT2004 Shaders, Alpha Maps & DXT3/DXT5 Decoding (2026-12-02)

- **DXT3 / DXT5 decoder fixes (`crates/unrealizer-core/src/codecs/texture/dxt.rs`)**:
  - `bc3_alpha` 8-value mode (`a0 > a1`) uses truncating integer division `((7 - k)*a0 + k*a1) / 7` (`k = index - 1` for indices `2..=7`); 6-value mode (`a0 <= a1`) uses divisor `5` for indices `2..=5` and constants `0` (`index 6`) / `255` (`index 7`). Applying those 6-value constants during 8-value mode previously caused black (`0`) / white (`255`) alpha holes on index 6/7 texels in DXT5 opacity maps.
  - DXT3 and DXT5 color blocks always use the **4-color opaque BC1 palette** regardless of `c0 <= c1`; sharing `bc1_palette` (transparent black on `c0 <= c1`) previously zeroed alpha or darkened interpolated colors inside DXT3/DXT5 surfaces.
- **`UTexture` surface flags & `TEXF_P8` alpha (`crates/unrealizer-core/src/assets/texture.rs`)**:
  - Captures UE1/UE2 `bMasked`, `bAlphaTexture`, and `bTwoSided`, exposing them on `IrTexture` for UE2 so `translate_legacy_to_pbr()` sets `BlendMode::Masked` / `BlendMode::Translucent` / `two_sided` without guessing transparency from raw pixel alpha (essential because UT2004/UC2 skins such as `MercFemaleABodyA` pack specular gloss masks in DXT5 alpha while leaving `bAlphaTexture = false`, whereas hair/eyelash cards such as `MercFemaleAHeadA` set `bAlphaTexture = true`).
  - `TEXF_P8`: for UE2 packages with `bMasked`, palette index `0` is transparent (`a = 0`; UE1 uses `PolyFlags`); when every entry of a non-empty palette has `alpha == 0` (common legacy opaque P8 authoring), palette alpha normalizes to `255` (keeping index `0` transparent when UE2 `bMasked` is true).
- **UE2 Material Graph Evaluator (`crates/unrealizer-core/src/assets/ue2/material.rs`)**:
  - Evaluates `Shader`, `FinalBlend`, `Combiner`, `ColorModifier`, `ConstantColor`, `FadeColor`, `TexModifier` subclasses (`TexCoordSource`, `TexEnvMap`, `TexMatrix`, `TexOscillator`, `TexPanner`, `TexRotator`, `TexScaler`, `VariableTexPanner`), `MaterialSwitch`, `MaterialSequence`, `ScriptedTexture`, `Cubemap`, and `Texture` across cross-package imports (following the `FallbackMaterial` property as a fallback child, with cycle/depth guard `MAX_DEPTH = 12`).
  - `Shader` composites `Opacity` (via alpha if present, else luminance, bilinearly resampled to `Diffuse` size under a unique `<diffuse>__<shader>__opacity` name) and masked `SelfIllumination` (`SelfIlluminationMask`), honors `OutputBlending` (`0..=6`), `AlphaTest`/`AlphaRef`, `TwoSided`, `Specular` roughness, and `SelfIllumination`-only unlit emission (`unlit = true`).
  - `Combiner` applies child tints, resamples to `max(w1, w2) x max(h1, h2)`, and implements `CombineOperation` (`0..=7`: notably `CO_AlphaBlend_With_Mask = 5` blends `Material1` at black `0.0` and `Material2` at white `1.0`, inverted when `InvertMask = true`) and `AlphaOperation` (`0..=4`), plus `Modulate2X`/`Modulate4X`.
  - Wired into `convert/map.rs`, `convert/character.rs`, `export/gltf.rs` (`alphaMode`, `alphaCutoff` only on `MASK`, `doubleSided`, `emissiveFactor`/`emissiveTexture` when unlit), `unrealizer-cli` `export-texture` for named shader exports, and `unrealizer-viewer` (2D Shader inspector, textured `.usx` `StaticMesh` loading via `load_static_mesh`, and multi-pass wgpu rendering for Opaque/Masked depth-write + Translucent/Additive/Modulate depth-test-no-write + Unlit shading). Verified against real UT2004 assets (`AW-2004Shaders.utx` `AmethystLargeFallback`, `ArboreaHardwareBrush.utx` `LeafTexB_AlphaTwoSided`, `ArboreaHardware.usx` `AbTreeALeaves` & `Reactor2WithFuelRodOutAR`, `HumanFemaleA.ukx` `MercFemaleA`).

## Cross-Engine Shaders & Materials: UE1, Unreal II, UE3 & UE4/UE5 (2026-12-02)

- **UE1 BSP `PF_UNLIT` & `ScriptedTexture` (`ir/material.rs`, `convert/map.rs`, `loaders.rs`)**:
  - `PF_UNLIT` (`0x0040_0000`) is preserved in BSP `material_flags` and mapped by `translate_legacy_to_pbr()` onto `IrMaterial::unlit`. Verified on UT99 `DM-Deck16][.unr` (58 materials: 53 Opaque, 2 Mask, 3 Blend, 4 Unlit, 5 TwoSided).
  - UE1 `ScriptedTexture` exports resolve their `SourceTexture` reference when opened directly in the desktop viewer.
- **Unreal II (`.gem` + `.utx`)**:
  - `resolve_golem_slots` now retains full `ResolvedUe2Material` flags (`blend_mode`, `two_sided`, `alpha_cutoff`, `unlit`, `base_color_tint`) via `resolve_package_object_material`, and the viewer applies `apply_ir_materials` on `.gem` loads (`Aida.gem`: 6/6 slots resolved, 0 unresolved).
- **UE3 `Material` & `MaterialInstanceConstant` (`assets/ue3/material.rs`, `convert/map.rs`, `convert/character.rs`, `export_texture.rs`, `loaders.rs`)**:
  - Reads `BlendMode` (`EBlendMode`: `0=Opaque, 1=Masked, 2=Translucent, 3=Additive, 4=Modulate, 5=ModulateAndAdd->Modulate, 6=SoftMasked->Masked, 7/8=AlphaComposite/DitheredTranslucent->Translucent`, plus string enum names), `TwoSided`, `OpacityMaskClipValue` (default `0.3333`), `LightingModel` (`0=MLM_Phong, 1=MLM_NonDirectional, 2=MLM_Unlit`), `EmissiveColor`, and `Opacity`/`OpacityMask` inputs (plus `BasePropertyOverrides` on instances).
  - Note on lit master materials: cooked UT3 character master materials (such as `M_CH_All_Base_02` in `CH_All.upk`) often omit `LightingModel` (default `MLM_Phong`) while connecting `DiffuseColor` and `EmissiveColor` to default parameter expressions. Unlit inference must only fall back when `LightingModel` is `MLM_Unlit` OR `DiffuseColor` is genuinely absent (`!has_diffuse_input && emissive_ref.is_some()`), never merely when diffuse/emissive resolve to the same placeholder ref.
  - Parent chains merge root-first across packages (`resolve_ue3_material_in`, capped at 8 hops), resolve diffuse hops before emissive fallbacks, implicitly exclude non-alpha masks (such as `TeamMask`/`DamageMask`) by matching only `opacity`, `alphamask`, `alpha`, `alpha_mask`, `_a`, or `_alpha`, and composite separate `Opacity`/`OpacityMask` maps only for `Masked`/`Translucent`. Verified on UT3 `CH_IronGuard_Male.upk` (`MI_CH_IronG_Mbody01_V01`, `MI_CH_IronG_Male_Helmet01_V01`, textured viewer load `SK_CH_IronG_Male_Arms01`) and `DM-CarbonFire.ut3` (126 materials: 115 Opaque, 4 Mask, 7 Blend, 18 Unlit, 15 TwoSided).
- **UE4/UE5 `Material` & `MaterialInstanceConstant` (`assets/ue45/material.rs`, `loaders.rs`)**:
  - Captures `OpacityMaskClipValue` and `ShadingModel` (`MSM_Unlit = 0` or string containing `"UNLIT"`), including `BasePropertyOverrides` (`bOverride_OpacityMaskClipValue`, `bOverride_ShadingModel`). Base-color vector tint parameters (`basecolor`, `base_color`, `base color`, `diffuse`, `albedo`, `tint`, `color`) force `base_color_tint[3] = 1.0` so `A=0` vector tints cannot zero out masked alpha tests (emissive vector parameters keep their alpha).

## Cross-Engine Mixing, Smooth Normals & glTF Animations (2026-12-02)

- **Unreal CW winding vs glTF `[x, z, y]` outward normals (`ir/mesh.rs`, `export/gltf.rs`)**:
  - Unreal stores left-handed Z-up triangles wound clockwise from the outside, so `ac x ab` (not `ab x ac`) produces outward normals in Unreal space and maps cleanly to right-handed `(pb' - pa') x (pc' - pa')` under `[x, z, y]` glTF coordinate reflection (`determinant = -1`). Verified empirically on a mixed `MercMaleC` + UT3 IronGuard glTF (`MercMaleCBodyA` jumped from `0.6%` to `98.7%` outward, matching UT3's `99.5%`). Accumulating by quantized finite vertex position (`(p * 1000.0).round()`) welds smooth normals across UV seams.
- **Cross-engine mixer sibling textures & UT99 weapon pickup views (`mixer/mod.rs`, `mixer/weapon/load.rs`)**:
  - `mixer::load_source` resolves UE2/UC2 sibling `.utx` textures via `default_search_dirs` + `resolve_ue2_slots_from_search` and routes UE3 sources through `load_ue3_closure` + `resolve_ue3_slots_from_search`, honoring `source.asset` and calling `ensure_smooth_normals()`.
  - Loading UT99 weapon classes without `"view": "pickup"` (or `"third_person"`) defaults to `WeaponView::FirstPerson` (`PlayerViewMesh`), which uses tilted 1st-person view transforms that misalign as 3rd-person stocks in cross-engine weapon mixes. Setting `"view": "pickup"` on UT99 donor weapon classes (`ShockRifle`, `UT_Eightball`) aligns stock attachments cleanly.
- **glTF 2.0 animation channels (`viewer/src/loaders.rs`, `viewer/src/anim.rs`)**:
  - `CUBICSPLINE` glTF samplers store 3 entries per keyframe (`[in_tangent, value, out_tangent]`); extracting index `1` of each 3-element chunk prevents tangents from corrupting joint poses, and `STEP` samplers hold key `a` without linear/slerp blending. `safe_quat` returns `Quat::IDENTITY` for non-finite or zero-length quaternions.

## v0.3 Refinements: Viewer Mixing, Richer UT2004 Maps, Playable Installs & Newer UE5 (2026-12-03)

- **Portable recipes & part nudging (`recipe_file.rs`, `mixer/`, `viewer/src/builder.rs`, `viewer/src/weapon_builder.rs`)**:
  - `RecipeFile` rewrites paths under detected `GameInstall.root` entries into `<game>:<rel>` portable references (`relativize_paths`), rejecting `..` traversal or drive prefixes on `resolve_paths`.
  - Character (`PartNudge`: `offset`, `rotation`, `scale`) and Weapon (`WeaponPartPick` + `Body` mount propagation) nudges apply live with a 150ms debounce while preserving the 3D viewer camera orbit.
- **Richer UT2004 maps (`assets/level.rs`, `convert/map.rs`, `ir/math.rs`)**:
  - Terrain layers honour `Rotation`, `Inverted`, `EdgeTurnBitmap`, `bHidden`, `UPan`/`VPan`/`TextureRotation`/`TextureMapAxis` in local terrain space, and corner-aligned `AlphaMap` (using `ue_light_hsv_to_rgb` for legacy UE1/UE2 `Light` HSV `Brightness/Hue/Saturation` extraction and `ELightEffect` `8/12/19/21`).
  - `SkeletalMeshActor` and placed meshes apply `Scale * RotOrigin * (pos - Origin)`, and Mover brushes preserve external `Skins`/`MultiSkins` & `SlotTable::poly_flags`.
- **UT2004 `.psa` export, playable installs & `ucc make` safety (`export/psa.rs`, `games/ut2004.rs`, `script/compile.rs`, `assets/ue2/mesh.rs`)**:
  - ActorX `.psa` export writes `ANIMHEAD`, 120B `BONENAMES` (bone 0 `ParentIndex = 0`), 168B `ANIMINFO`, and 32B Y-mirrored `ANIMKEYS` (`last_time * rate` frame count lower bound). UT2004 import scripts require `#exec ANIM DIGEST ANIM=... USERAWINFO VERBOSE` alongside `#exec ANIM IMPORT`.
  - When `#exec MESHMAP SETTEXTURE` is emitted for each slot, `ucc make` sets `FMeshMaterial.TextureIndex` sequentially (`0..N-1`); `patch_compiled_skeletal_mesh_material_indices` remains an idempotent safety net using `export.serial_offset + reader_pos` (export-relative positions must be offset by `serial_offset`) for cases where all indices compile as zero.
  - Verified in isolated sandbox `wine UCC.exe make` builds (`NightMerc.u`, `RocketCAR.u`, `TwinCAR.u`). `compile::plan` / `compile_package` block reserved stock UT2004/UE2 package names and non-Unrealizer `.u` overwrites, and `compile::run` backs up any existing `.u` before invoking `ucc make`.
- **Newer UE5 readers (`assets/ue45/texture.rs`, `archive/iostore.rs`, `package/zen.rs`, `archive/vfs.rs`, `assets/ue45/level.rs`, `assets/ue45/acl.rs`)**:
  - UE5.4+ `FTexturePlatformData` bit `1 << 29` (`bHasCpuCopy`) reads `FSharedImage` (`SizeX/Y/Z` `i32`, `EPixelFormat` `u8`, `GammaSpace` `u8`, `i64` byte length) before `FirstMipToSerialize` and falls back to decoding `FSharedImage` if 0 inline GPU mips are present (tested with synthetic UE5.4 buffers; real UE5.4+ sample assets are not yet in `test-assets/`).
  - IoStore `FIoContainerHeader` parses `PackageIds` + `FFilePackageStoreEntry.ImportedPackages` (skipping the 4-byte `PackageCount` present in `version < 2` and `ExportCount`/`ExportBundleCount` 8 bytes in `version < 3`) and pairs with Zen `ImportedPublicExportHashes` + `GraphData` (`5.0-5.2`) in `ZenImportResolver` to turn `IndexKind::Package` into `(Package -> Object)` imports; CLI/Viewer map loading also traverses `__ExternalActors__/` and `_Generated_` World Partition cells.
  - Pure-Rust inline ACL decoder (`ue45::acl`, ACL v2.0 `version == 7` `k_bit_rate_num_bits_v0` & v2.1 `version == 8..=10` `k_bit_rate_num_bits`, `track_type8::qvvf`) decodes default, constant (`quatf_full`, `quatf_drop_w_full`), and big-endian bit-packed single/multi-segment variable-rate tracks (`num_segments > 1` range-reduced + `bit_rate == 0` u48 constant-in-segment; validated on synthetic binary fixtures).

## Viewer UI pitfalls found in the feature-freeze click-through (2026-12-03)

- **egui side panels grow to fit their content (`viewer/src/app.rs`, `builder.rs`)**:
  - A row sized as `available_width() - N` followed by widgets wider than `N` overflows the panel, the panel grows to fit, `available_width()` grows with it, and the panel runs away across the window. Lay such rows out right-to-left (`allocate_ui_with_layout` with a one-row height) so fixed widgets are placed first and the field takes the rest, and scroll panel content both ways so nothing can resize the panel.
  - A plain `ui.horizontal` never wraps, so a toolbar wider than its panel pushes its last buttons out of sight; use `horizontal_wrapped`.
- **Bundled egui fonts lack some symbols**: `🎛` (U+1F39B), `●` (U+25CF) and `→` (U+2192) draw as empty boxes; `⚙`, `•` and `›` exist. `crates/unrealizer-viewer/tests/ui_glyphs.rs` checks every non-ASCII character in the viewer source with `Fonts::has_glyph`.
- **Restoring a stashed `Scene` keeps its pose**: the animation player resets on any scene revision change, so a scene put back after a preview must have its pose cleared (`set_pose(0, None)`) or the asset is frozen mid-animation under a bar that reads "Bind pose".
- **Rust ignores SIGPIPE**: `unrealizer list pkg | head` panicked with "failed printing to stdout". The CLI restores `SIG_DFL` at the top of `main` (Unix only).
- **UT2004 `FinalBlend` (`FB_AlphaBlend` / `FB_AlphaModulate_MightNotFogCorrectly` + `AlphaTest` + `ZWrite`) (`assets/ue2/material.rs`)**: `UFinalBlend.ZWrite` defaults to `true` in UE2; when `FrameBufferBlending` is `2` or `3` with `AlphaTest = true` and `ZWrite != false`, `eval_final_blend` maps to `BlendMode::Masked` (preserving `0.5` cutoff when `AlphaRef` is omitted/`0` so DXT5 `alpha == 1` padding is discarded) instead of `BlendMode::Translucent`, fixing depth-sorting bleed-through on cutout hair/clothing (e.g., KOF XIV Model Pack). When `ZWrite = false` or `AlphaTest = false`, it stays `BlendMode::Translucent`.
- **UT2004 bare `UTexture.bAlphaTexture = true` depth-writing cutout classification (`ir/material.rs`, `viewer/src/scene.rs`)**: In UE2 (`D3DDrv`/`OpenGLDrv`/`UEViewer`), bare `UTexture` exports with `bAlphaTexture = true` keep `ZWrite = true` and alpha-test transparent holes. Mapping every `bAlphaTexture = true` skin unconditionally to `BlendMode::Translucent` (`ZWrite = false`) caused inside-out depth-sorting shredding on skins that use `bAlphaTexture = true` as well as stock UT2004 skins (`MercMaleBHeadA`, `AlienFemaleBBodyA`, `Hellion_Garrett_head`). `classify_alpha_texture` inspects the base mip's alpha distribution when `bAlphaTexture` is set: all-opaque (`min >= 250`, e.g., `BSQ_Alpha152_Color1_Body`) -> `Opaque`; `>= 50%` of visible texels (`a >= 16`) opaque (`a >= 240`, e.g., cutout hair/fishnets/solid bodies) -> `Masked`; genuine partial-alpha ghosts/decals (`max = 56`, e.g., `BSQ_FameDouglas_Ghost_Costume`) -> `Translucent`.
- **UT2004 `Combiner` opacity and `CO_Add_With_Mask_Modulation` (`assets/ue2/material.rs`)**: `UCombiner::IsTranslucent()` is unconditionally `false` in UE2 (only a parent `Shader` or `FinalBlend` grants translucency); `eval_combiner` now resets `blend_mode` to `Opaque`, `two_sided` to `false`, and clears `masked`/`alpha_texture`/`two_sided` on the output `IrTexture` so unresolved siblings or env-map specular masks (`BSQ_Zack_Head_Comb`, `BSQ_Zack_Costume4_Comb`) do not turn the mesh invisible or ghost-translucent. `CO_Add_With_Mask_Modulation` (`CombineOperation = 6`, `D3DTOP_MODULATEALPHA_ADDCOLOR`) computes `c1 * mask + c2` (modulating `Material1` env map by `Mask` and adding onto `Material2` diffuse), matching stock UT2004 (`AS_Vehicles_TX.utx`, `AS_FX_TX.utx`) and DOAD (`BSQ_Zack_Costume3_Comb`, `BSQ_Zack_Costume4_Comb`).

## UE2 skeletal meshes with stripped base mesh: LOD 0 render data (2026-12-03)

- Some shipped UE2 skeletal meshes have empty base `Wedges`/`Triangles`/`VertInfluences` TLazyArrays and empty LOD `Influences`/`Wedges`/`Faces` (only `Points` survive). UEViewer fails on them too ("bad LOD#0 mesh, switching to base" then "bad base mesh"). The geometry only exists as LOD render data, so Unrealizer now decodes LOD 0's render data when the base mesh has no wedges.
- `FSkelMeshSection` real field order (as observed in the files): MaterialIndex, FirstIndex, MinIndex, MaxIndex, TotalVerts, MaxInfluences, ShaderIndex, FirstFace, TotalFaces. Rigid sections reuse `MaxInfluences` as the bone index (UEViewer calls it `BoneIndex`).
- `SkinningData` (the stored skinning stream), one entry per wedge in order, ended by `0xFFFFFFFF`: either `0xFnnnnnnn` = copy the (n/6)-th stored vertex, then U, V floats; or `count` influence dwords then U, V. First influence dword: bit 31 = store this vertex for later copies, bits 28-30 = count-1; every influence dword holds `weight*65535` in bits 12-27 and `bone*6` in bits 0-11. Each non-copy wedge consumes the next `SkinPoints` entry (reference-pose, mesh-space position + packed normal). `SoftIndices` (section `FirstFace*3`, `TotalFaces*3`) index the wedges the stream produces.
- Rigid sections: `RigidIndices[FirstIndex .. FirstIndex + TotalFaces*3]` index `VertexStream.Verts` (`FAnimMeshVertex`: pos, normal, U, V; reference-pose mesh space, not bone-local). The engine fills that stream with every wedge, so only referenced vertices are kept.
- Checked against stock meshes with an intact base mesh: HumanFemaleA.ukx meshes and the stock 1st-person weapons (Weapons.ukx) and ONS vehicles rebuild the same positions, UVs, materials and main bones. Expected differences: stream weights are 16-bit and the LOD build drops tiny influences; some 3rd-person weapons (Minigun_3rd, ShieldGun_3rd, AssaultRifle_3rd) are one rigid section on bone 0 (frozen single piece), and a few faces of some materials are dropped from the LOD (AVRiL_3rd, PowerNode), so the LOD path is only used when the base mesh is empty.

## Viewer render guards: empty meshes, huge maps, RotOrigin tilt (2026-12-03)

- **wgpu cannot bind an empty buffer slice** (`viewer/src/render.rs`): `Buffer::slice(..)` on a 0-byte buffer panics ("buffer slice can not be empty"), so a mesh with 0 triangles (e.g. skeletal meshes whose geometry lives only in LODs) crashed `render` and the viewer. `split_parts` now gives no GPU parts for an empty mesh and line overlays are a list of chunks (empty list = nothing to draw). `unrealizer render` refuses a 0-triangle subject with a clear "has no geometry" error.
- **Default wgpu `max_buffer_size` is 256 MiB** (`downlevel_defaults` and eframe's default): the wireframe line list of a 2.16M-triangle map needed 362 MB. Line buffers are chunked by whole line pairs and mesh vertex/index buffers split into re-indexed parts, both sized from `device.limits().max_buffer_size`. A forced 16 MiB split renders the same map pixel-identical.
- **UE2 `RotOrigin` pitch/roll stands non-Z-up meshes up** (UEViewer `CSkelMeshInstance::SetMesh` puts `RotOrigin`/`MeshScale`/`MeshOrigin` in `BaseTransformScaled`): a mesh with `RotOrigin (0, -16384, 16384)` stands on its nose without the roll. Stand-alone views and the glTF export now apply only the tilt (`LegacyMeshPlacement::upright_rotator`: pitch and roll, yaw 0), since yaw only turns the model about Z and stock UT2004 characters (`(0, -16384, 0)`) stay byte-identical. The glTF puts it on the mesh node, which is the parent of the root bones (skinned vertices follow the joints); the viewer's glTF loader now places the bind pose by the joints' non-joint ancestor so it matches Blender.
- **A mesh that lies down in bind pose can be correct**: stock `MercMaleD` has `origin (0,0,116)`, `RotOrigin (0,-16384,0)`, scale 0.39; a 3ds Max biped reference pose is horizontal and every animation (`Idle_Rest`, `RunF`) stands it up. Not a placement bug.

## UE2 map-embedded StaticMeshes, early BSP nodes and P8 terrain (2026-12-03)

- **UE2 writes container `DataSize` too small (`assets/common.rs`)**: `FPropertyTag` sizes a struct or array-of-structs value with `FArchiveCountSize`, whose nested tags map every object/name through the base `FArchive::MapObject` (index 0). An inner object ref that is really a 3-byte compact index is written as `0x55 03 xx xx xx` but counted as 1 byte with no size byte, so the outer `DataSize` is one byte short per such ref. Only packages with more than 8191 exports/imports hit it, so it shows up in big maps: StaticMesh `Materials` (array of `FStaticMeshMaterial`) and TerrainInfo `Layers` (struct `TerrainLayer`). The engine never reads `DataSize` for a known property, so we walk tagged-list structs (v118+, all structs except Vector/Rotator/Color; UnProp.cpp `UStructProperty::SerializeItem`) and the named struct arrays, keeping the walk when it is at least `DataSize`. Before v118 structs are binary (DanielsMeshes.usx v115 `Materials` is 3 bytes).
- **Map StaticMeshes with no vertices are real**: some ~200-byte exports have sections but empty vertex/index streams and an empty `RawTriangles` lazy array. They now say "empty static mesh". A mesh with vertices but no triangles, or indices past the vertex stream, is reported as a misread instead of exported.
- **Early UE2 `FBspNode` has a dead 16-byte `InclusiveSphereBound`** after `ExclusiveSphereBound` (a legacy field absent from later packages). Unreal II (v110) and v121/29 maps have it; UT2004 v126-128 do not. We skip it for UE2 below v122 (not UC1).
- **P8 terrain heightmaps (UT2003-era maps)**: `ATerrainInfo::GetHeightmap` returns `256 * byte` for `TEXF_P8` (the palette is ignored; `ConvertHeightmapFormat` does the same when converting to G16). Some UT2003-era maps use them.

## Batch and package search (2026-12-03)

- **A UE1/UE2 class export has a null class reference** (`ClassIndex == 0`
  means the object is a `UClass`), so its class name reads `<none>`; counting
  by class name gave `classes: 0` for a package with 21 classes
  (as `script extract` lists).
- **A UE2 `Cubemap` export has no mips of its own**: its `Faces[6]` property
  points at six ordinary `Texture` exports, which convert by themselves.
  Reading it as a texture fails with "texture has no mip levels".
- **The package version picks the install to borrow stock packages from**:
  the first 8 bytes are the tag `0x9E2A83C1` and the version word (low 16 bits
  version, high 16 licensee); 61-69 UT99, 100-129 UT2004 (UT2004 is 128/29),
  512 UT3. A `.uz2` file has no tag until decompressed.
- **UT2004 Linux installs use lowercase `maps`** next to capitalised
  `Textures`/`System`; search-folder matching must ignore case.

## Full asset sweep tooling, 2026-12-03

- A redump Dreamcast GD-ROM (`.cue` with one `.bin` per track) can be read without
  a disc tool: the high-density area starts at sector 45000, each track file
  follows the one before it, a MODE1/2352 sector holds 2048 data bytes after a
  16-byte header, and the ISO 9660 volume descriptor is at sector 45016. File
  extents in the directory records are absolute sector numbers. UT99 Dreamcast
  extracted this way gives 864 files (`BOTPACK.U`, 86 `.DAT`, 88 `.PVR`, 325 `.ADX`).
- `unrealizer batch` does not pick up linear-load streams or loose console files.
  `scan` says "linear-load map stream" for the ones that hold a map;
  `convert <file> --to gltf` converts those, and `render` takes the written glTF
  (`render` on the `.lin` / `.DAT` itself fails on the package tag).
- `render --anim` plays bone animation only. A UE1 vertex mesh loads with
  "0 animations", from the package and from its converted glTF alike, though the
  glTF carries one morph-weight animation per sequence.
- `batch` exits 1 with "no Unreal packages found" on a folder that holds only
  loose files (the PS2 disc root, an unpacked `PSX2LINS.UMD`).
- A full UT99 install takes about 3 minutes through the sweep (batch 131 s, 719
  renders in under a minute, 8 jobs).

## Full asset sweep, first full run (2026-12-03, v0.3.3)

`sweep.py all` over 12 sources: 8.67 million exports listed, 441,028 of them
asset rows (262,432 pass, 7,720 warn, 2,403 fail, 168,473 skipped), the rest
actors and other objects. About 1.5 hours for the 11 UE1-UE3 sources and 25
minutes for UT4, 8 jobs, 63 GB of output. Not tested: UT2003 and UDK (no
files), UE5 (owner's call).

Tool facts:

- **UT4: point `--game` at the client's `Content/Paks`, not the install root.**
  The root also holds a `WindowsServer` pak. Its assets are stripped and win
  over the client's, so every texture fails with "no cooked platform data"
  (0 of 13,354 packages converted on the first pass).
- `batch` on a Paks folder writes one file per package and reports no
  `contents`. It does not convert `.umap` (34 of 38 are "nothing to convert";
  `convert --game <Paks> <map>.umap --to gltf` does, in 8-17 s a map). A font
  package with several `Texture2D` pages gets one PNG (16 pages unwritten).
- `list --game <Paks> <in-archive path>` takes 0.03 s and `render --game` 0.15 s,
  textured. The glTF that `batch` writes for a pak mesh carries no textures,
  so a render of that file is white.
- Over NFS, `unlink` followed by another process writing the same path can
  still read as "no such file" for a moment: 11 of 47,000 renders were
  recorded as failed with their PNG on disk. The sweep now retries.
- Five large UT4 maps timed out at 300 s when eight converted at once onto
  NFS. Alone they take 8-16 s.

What failed, by game (class-default `Default__*` objects left out):

| Game | Count | What |
|---|---|---|
| UC1 | 1,968 | sounds: audio is in XACT banks (catalog: not yet) |
| UC1 | 116 | static meshes: "failed to load StaticMesh" (catalog: open and list only) |
| UC1 | 1 | `MenuLevel.lin`: "failed to load linear-load map" |
| UC2 | 66 | static meshes that fail to load: flat planes and billboards (cloud layers, glass planes, puddles, banners, sky planes) |
| UC2 | 37 | maps: "compact index ... exceeds maximum encoded length", mostly `MapsOnHold` and `TestMaps` |
| Unreal II | 89 | textures in `U2.u`: "no mip levels" |
| Unreal II | 60 | `.u` packages under `System/ParticleRes` that hold a `Level` with no geometry: not playable maps |
| Unreal II | 5 | BSP index out of range, same `ParticleRes` packages |
| UT3 Xbox 360 | 7 | textures: "mip smaller than aligned tile" |
| UT3 Xbox 360 | 2 | `VCTF-Suspense_Necris.xxx` unreadable |
| UT4 | 16 | extra font pages that `batch` does not write |
| UT4 | 4 | 741-byte `SoundWave` stubs with no payload |
| UT4 | 3 | `Vista_01`, `Vista_02` and the map that uses them (`DM-Outpost23`): bounds over 100 km |
| UT4 | 1 | `Landmass_M` texture does not decode |
| UT2004, UC2, Dreamcast | 1 each | one texture with no mips each; `HIFU.PVR` |

UT99 PC, Unreal Gold and UT99 PS2 have no failures. Unreal II has no
skeletal column: its characters are Golem `.gem` files, not package exports.

Largest warning groups: static meshes that render mostly white (UT3 1,005,
Unreal II 961, UT4 650 of 2,221, UT3 Xbox 360 806, PS3 625, UT2004 163), maps
with unresolved textures (most UE1 and UT3 maps, all console maps run without
a stock install), UT2004 skeletal meshes with unresolved textures (303) and
UC2 characters whose skins live in `T_CharacterSkins.utx` (109).

A map that sits inside a sky sphere renders as the sphere from the outside
(UT4 `DM-Backspace`, `CTF-Pistola`): the shot is not blank, so it passes.

## UDK 2015-02 through the asset sweep (2026-12-03, v0.3.3)

- Epic's UDK download is gone. The Internet Archive item `udkbeta-2015` holds
  the last release as `UDKBeta2015.iso` (2.0 GB, SHA-1
  `81abdcbb9d144fd76a9416081a5ea9a0b5d4a7e2`) with `UDKInstall-2015-02.exe`
  inside. `7z x` opens the ISO and then the installer itself, so nothing has to
  be run: 5,636 files, 283 packages, 279 of them UE3 version 868.
- Sweep as a standalone source with the `ut3` profile, 2 minutes:

  | Class | Result |
  |---|---|
  | Textures | 2,268 pass, 402 warn (368 fully transparent editor textures), 20 fail (HDR float, render-target and V8U8 formats) |
  | Sounds | 701 pass |
  | Scripts | 2,368 classes extracted from 18 `.u` packages |
  | Skeletal meshes | 0 of 31: "UE3 multi-size skeletal index buffer (package version 868 >= 806)" |
  | Static meshes | 0 of 671: "UE3 StaticMesh for package version 868 (only 472..685 is implemented)" |
  | Maps | 0 of 20: they load with 0 triangles |
  | Packages | 3 `RefShaderCache` / `LocalShaderCache` files unreadable |

- Every mesh and map failure is a clean "unsupported" error, not a crash. The
  support catalog says the same for UDK meshes and maps. It lists UDK sounds as
  "not yet", but all 701 `SoundNodeWave` exports convert.

## Fixes from the first full sweep (2026-12-04, branch `fix/sweep-bugs`)

Each fix was checked on the failing assets themselves, then by re-running the
sweep on UC2, Unreal II, UT2004, UT3 Xbox 360, UT99 Dreamcast and UT4.

- **UC2 strip sections hold `NumFaces + 2` indices.** `NumFaces` counts the
  strip's triangles, not its indices: on 96 sections in `S_LI_Station` and
  `S_NK_Tech` every strip runs exactly to the next section's `FirstIndex`.
  Reading only `NumFaces` indices dropped two triangles from every UC2 static
  mesh and left 2-triangle planes (sky planes, puddles, glass) with none. All
  66 failing meshes render; the `DM-Praxis` tube goes from 118 to 120 triangles.
- **UC2 development maps (licensee 0, versions 123-132) keep the dead 16-byte
  `InclusiveSphereBound` in each BSP node**, which UT2004 (also v128) dropped.
  The version cannot pick the layout, so the reader retries with the sphere
  when the usual node layout fails. All 37 `MapsOnHold`/`TestMaps` failures
  load; UC2 maps from v134 up never needed it.
- **Textures saved with no pixel bytes** (all 89 `U2.u` sprite frames: a
  32x32 mip chain whose lazy arrays are all length 0; UT2004
  `X_jm-prefabs.jm_wall_brick2` and UC2 `TPU_Powerups_Armor` with no mips)
  now say "texture saved empty", and the sweep counts them as skipped.
- **Xbox 360 G8 tiles are 32 texels, and thin mips start the packed tail.**
  `UTGame.xxx` stores a 4x256 G8 ramp as 32x256 bytes and a 256x2 one as
  256x32, with the texels 16 in along the short side (a full untile shows the
  smaller mips at 8, 4 and 0). Small square G8 surfaces are padded to 4 KB, so
  tiled offsets are checked against the stored bytes. 7 failures fixed; 4 thin
  DXT/G8 gradients that came out striped or blank (`LowContrast_Gradient`,
  `T_CH_Necris_Gradient`, `T_VH_All_Burnout_*`) are now smooth; all other
  textures in `UTGame.xxx` and `Engine.xxx` are byte-identical. Square DXT
  mips under 16 texels keep the old placement (a 64-texel tail offset made
  `Engine.Gray` 8x8 black).
- **UE4 font packages hold several `Texture2D` pages**; `batch` now writes
  each (`<Package>_<Page>.png` after the first). UT4 `fntAmbex36/72`: 16 more pages.
- **Dreamcast PVRT data formats 0x10/0x11 are small VQ**: VQ with a codebook
  sized by width (16/32/128/256 entries; 16/64/256 with mipmaps, PuyoTools).
  `DPWWW/MODEL/HIFU.PVR` (32x32, mips, 64 entries) decodes.
- **Unreal II `System/ParticleRes/*.u` hold the editor's `MyLevel`**, empty or
  half-built (licensees 1331/1585/2481). They are not maps; the sweep now skips
  a failing level inside a `.u`. Adding 1331/1585 to `is_unreal2` did not make
  their BSP or `ImpactFX.StaticMesh1` read, so it was left out.
- Left open: `WAR-ColdHarbor.xxx` and `VCTF-Suspense_Necris.xxx` (UT3 Xbox
  360) fail LZX at the first block ("invalid path lengths"; other window sizes
  fail earlier), possibly a damaged rip. Four UT4 announcer `SoundWave`s are
  741-byte stubs with no inline or `.ubulk` payload; the error now says so.

## UE1 short palettes (UT99 pre-release menus, 2026-12-03)

- **A `UPalette` can hold fewer than 256 colors.** A pre-release UT99 build
  ships 61 menu textures (43 in `UMenu.u`, e.g. `ChkChecked`; 18 in
  `UWindow.u`, e.g. `MenuBar`) whose palettes store 4-5 `FColor`s. The game
  loads them. Unrealizer 0.3.3 and umodel both rejected them; the reader now
  accepts 1-256 colors and pads the rest with zeroed `FColor`s (black,
  alpha 0) before the usual P8 alpha rules run, so an all-alpha-0 short
  palette still comes out opaque. 0 or more than 256 colors is still an error.
- Checked with `unrealizer batch` on that build's `System` folder: both
  packages convert fully, and all 95 of their textures match the reference
  PNGs RGB-for-RGB (a standalone decoder that pads with black and matched
  umodel on every normal texture). The same research found no short palettes
  in an earlier build or retail UT99 (about 17,000 textures).

## Pre-release package sweep fixes (2026-12-06)

- **Pre-v55 UE1 package tables (`v35..v42`)**:
  - `version < 55` `FObjectImport` stores 4 compact-index `FName`s (`ClassPackage`, `ClassName`, `PackageName`, `ObjectName`) with no `int32 PackageIndex`, and `FObjectExport` omits `outer` (`PackageIndex`). Verified exact 0-byte table end across 142/142 `0x9E2A83C1` files (`v35`, `v37`, `v40`, `v41`, `v42`) in one pre-release sample set, plus 120/120 in another in Wave 2 below, taking package openability from 0/151 to 151/151.
  - Earlier 1995–1997 pre-release files use pre-package `Unreal Resource` and `Unrealfile` containers, read in later sections below.
- **Early Unreal II-era UE2 packages (`v68/7`, `v69/63`, `v69/127`)**:
  - `FMeshAnimSeq` (`v69`, `licensee >= 63`) inserts one extra compact-index byte (`00`) after `Group` (verified on 198/198 meshes in `Botpack.u`). Previously this desynced `read_anim_seqs`, feeding garbage `frame_verts * anim_frames` into `RemapAnimVerts` and aborting on OOM across 7 packages (`Botpack.u`, `TestHub.un2`, `U2.u`, etc.). Bounds/capacity checks in `ue1/mesh.rs` (`safe_vec_capacity` + `RemapAnimVerts` `4_000_000` cap and stride checks) eliminate all crashes.
  - `FBspSurf` (`v68..69`, `licensee >= 7`) inserts 13 bytes between `PolyFlags` and `pBase` (`v68/7` and `v69/127` maps align to byte `0` over all surfs). In Wave 1, the sample set improved from 225 converted / 100 failed / 7 crashes to 334 converted / 2 failed / 0 crashes (superseded by Wave 2 below: 400/400 readable packages, 0 failed).
- **Early UE2 `v88/4`, `v94/11..14` BSP layout**:
  - Even with `version < 100`, `UModel` serializes UE2 `FBspNode` bounds (`ExclusiveSphereBound` + `InclusiveSphereBound`, 32 bytes) + 8 trailing bytes (`iFirstVertex, iLightMap`, no `iSection`), and `FBspSurf` (`iBrushPoly, iLightMap, Actor, FPlane(16B), TArray<i32>`). Unused entries in the `Verts` pool can point past `Points`, while node-referenced vertices pass on 39/39 maps in the sample set (39 failed maps -> 0).
- **UT2003 pre-release (`v100..=119/25`) mixed-version packages**:
  - Wave 1 fixed `v119/25` `StaticMesh` `TArray<FStaticMeshMaterial>` (still serialized binary, 3–4 bytes per entry such as `01 01 91`, not a tagged property list; excluding `version < 120 && licensee_version == 25` from `tagged_structs` in `assets/common.rs` fixed `AWHardware.usx` and lifted the UT2003 sample set from 204 converted / 30 partial / 12 failed to 239 converted / 1 partial / 6 failed). The remaining 6 `v100..=109/25` maps were fixed in Wave 2 below (245 converted / 0 failed).
- **UE3 Xbox 360 packages (`BE v374`, `BE v533..539`)**:
  - `decompress_ue3_chunk` in `v374` writes `PACKAGE_FILE_TAG` (`0x9E2A83C1`) in the `block_size` slot when using the default 128 KiB (`0x20000`) block size; mapping that sentinel unlocks 272 converted + 17 partial packages (up from 0 converted).
  - Generalizing Xbox 360 macro-untiling from UT3 `v514` to `Package::is_xbox360_ue3()` (big-endian UE3 excluding PS3 UT3 `v512/0`, with linear fallback) plus filtering `Default__*` CDOs fixes all 426 `v533..539` failures: 518/534 converted, 0 failed.
  - Note: `BE v719/0` and `BE v845/0` Xbox 360 support was subsequently completed in Wave 2 below.
- **Unreadable batch subdirectories**: `batch::scan` now warns and skips unreadable nested directories (`PermissionDenied`, e.g. `ut99_beos/unreal/Logs`) instead of aborting the whole batch; `ut99_beos` now converts 197/243 packages cleanly (`46` nothing-to-convert, `0` failed).

## Wave 2: UE3 Xbox 360 `v719`/`v845`, Pre-v45 UE1, & Pre-release Formats (2026-12-06)

- **UE3 `BE v719/0` & `BE v845/0` Xbox 360 (`2026-12-06`)**:
  - `FPackageFileSummary` tail gates: `VERSION_ADDED_THUMBNAIL_TABLE = 584` (adds `ThumbnailTableOffset` `i32` before `CompressionFlags`) and `VERSION_ADDED_IMPORT_EXPORT_GUIDS = 623` (adds 12 bytes of `GuidCache` / `AdditionalPackagesToCook` metadata), keeping all summary offsets aligned across `v593/0` (UDK), `v719/0`, and `v845/0`.
  - Whole-file compressed `.xxx` streams (`Core.xxx` with header version `0`, flags `2`, `EngineVersion == 0` when `CompressionFlags` / `CompressedChunks` sit unparsed behind the version gate): `Package::decompress_if_compressed` unwraps whole-file `FCompressedChunkHeader` streams (`0x9E2A83C1`, LE or BE) before package header re-parse.
  - `USkeletalMesh` UE3 (`ue3/mesh.rs`): `v515+` adds `BoneColor` (`u32`) per `FMeshBone` in `RefSkeleton`; `v806+` (`FMultisizeIndexContainer`) prepends `item_size: u8` (`2` vs `4`) after `f0: i32` before the index bulk array; `packed_flag && reverse_bytes` Xbox 360 GPU vertices (`FVectorIntervalFixed32GPU`) unpack `(11, 11, 10)` normalized XYZ with `MeshOrigin`/`MeshExtension`.
  - Verified on a `v719/0` sample set (2 converted, 1 script-only `nothing_to_convert`, 0 failed; 269 files) and a `v845/0` sample set (2 converted, 1 partial on 1 unsupported HDR/V8U8 `physmask` texture [superseded: `PF_V8U8`/`PF_FloatRGBA` now decoded, see Sweep Polish section], 0 failed; 254 files).
- **Pre-v45 & v55 UE1 `UObject`, `UDatabase`, `ULevel`, & `FSphere` (`v35..v55`)**:
  - `version < 45` (`is_ue1_legacy_uobject`): always reads an early `FStateFrame` prefix (omitting the post-v45 `node != 0` guard when `version < 45` / skipping 8-byte `UDatabase` `(Num, Max)` at `version < 40` first), encodes `PROP_OBJECT`/`PROP_CLASS`/`PROP_NAME` values as variable-length compact indices even when `DataSize == 4`, and `ULevel` omits `FURL` so the `UModel` ref immediately follows `actor_refs`.
  - `version <= 40` (`Ue1`): `FSphere` already includes its 4-byte `f32` radius (`16` bytes vs `12` bytes on `v41..=61`).
  - `version < 56` (`has_ue1_post_none_parent_group`): appends two compact indices (`Parent`, `Group`) right after the `"None"` property terminator (`v35..v42` and `v55/0`).
  - Verified (`2026-12-06`): one pre-release UE1 sample set, 142/142 packages (76 converted, 66 nothing, 0 failed, 5,499 files), and another, 120/120 packages (`0` failed); the earlier 1995–1997 `Unreal Resource` and `Unrealfile` containers were handled in later sections.
- **Pre-release BSP, Texture `CompMips`, SkeletalMesh, & Animation Variants (`2026-12-06`)**:
  - **UT2003 pre-release (`v100..=109/25` maps alongside `v119/25` meshes)**: `FBspNode` carries both spheres + an 8-byte tail; `FBspSurf` reads `iLightMap, iBrushPoly, Actor, FPlane(16B)` with no panning or `LightMapScale` (sample set: 257 pkgs -> 245 converted, 11 nothing, 1 partial on empty `TowerRockSet_t`, 0 failed; 9,413 files).
  - **Early Unreal II-era UE2 (`v69/635` & `v83/635..763`)**: `FBspSurf` inserts a 4-byte `PolyFlags2` (`u32`) after `PolyFlags`; `v83/635+` nodes keep `Exclusive+Inclusive` spheres with 0-byte tail and surfs omit panning (`v69/635` script packages keep UE1 nodes/pan + `PolyFlags2`). `v83/635+` `USkeletalMesh` omits `ULodMesh::Version` and writes `Points2` + `BoneWeightIndex`/`BoneWeight` with 0..255 float UVs; `UMeshAnimation` inserts 5 extra `FName` compact indices after `Group` (all 12 `MeshAnimation` exports in the sample set hit `diff = 0`; sample set: 110 pkgs -> 103 converted, 7 nothing, 0 partial, 0 failed; 6,903 files).
  - **UE2 `v83/4`, `v88..=94/4..=14`**: `v94/14` `USkeletalMesh` uses `UpgradeMesh` (`VWeightIndex` + `VBoneInfluence`) with 12-byte `FMeshMaterial` and 0..1 float UVs. When `v83/4` `UTexture` normal mips hold only 1-byte `1x1` stubs under `bHasComp`, `read_texture_export` promotes `CompMips` with `CompFormat` (recovering the affected texture packages) and skips truncated sub-4x4 trailing DXT mips (sample set: 104 pkgs -> 88 converted, 16 nothing, 0 partial, 0 failed; 2,410 files).
  - **Early UE3 maps (`v130..v144`, `licensee == 0`)**: `v132..=143` maps insert 1–2 header bytes between `FSphere` and `Vectors` (`v141..=144` also strip `iRenderBound`, both spheres, and the 12-byte node tail down to 6 compact indices); `v144` switches `UPrimitive` from `FBox + FSphere` (`41` bytes) to `28`-byte `FBoxSphereBounds + 1` byte (sample set: 46/46 readable converted, 0 failed; 2 corrupt on disk).
  - **Early Unreal II-era UE2 (`v68/7+`, `v69/15+`)**: extends the surf layout & 1-extra-ci `FMeshAnimSeq` handling down to `v68/7+` and `v69/15+` with non-gap retry, bringing the sample set to 400/400 readable packages converted (334 converted, 66 nothing, 0 failed; 2 truncated on disk; 17,560 files).

## Sweep Polish, Xbox 360 LZX, HDR/V8U8 Textures, & Material Fixes (`2026-12-06`)

- **Xbox 360 `XMemCompress` LZX omits the 1-byte pad after odd uncompressed blocks**:
  - Standard MS-PATCH / CAB LZXD pads an odd-sized `BlockKind::Uncompressed` block with 1 alignment byte before the next block header. Xbox 360 `XMemCompress` does **not** write that pad byte (verified on `WAR-ColdHarbor.xxx` chunk 64 sub-block 7 where `size=6053` ends at byte 6069 and block 1 starts at 6069 with Kraft sum `65536/65536`).
  - Vendoring `lzxd 0.2.7` (`MIT OR Apache-2.0`) under `compression/lzxd` with `Lzxd::new_xbox360` (`pad_odd_uncompressed = false`) and CAB-pad fallback unlocks **420/420** UT3 Xbox 360 `.xxx` packages (`WAR-ColdHarbor.xxx` 155/155 files, `VCTF-Suspense_Necris.xxx` 114/114 files, 0 failed) and a UE3 `v719/0` `Engine.xxx` (13/13 converted).
- **UE3 `v805` Xbox 360 texture untiling**:
  - Expanding `Package::is_xbox360_ue3()` from `374 | 514 | 533..=539 | 719 | 845` to the verified title allowlist `374 | 514 | 533..=575 | 719..=828 | 845..=846` (excluding PS3 `v512`) enables Xbox 360 untiling on `v805` (one `_SF.xxx` package goes from 85 problem textures to 345/345 converted).
- **`PF_FloatRGBA` and `PF_V8U8` decoding across UE3/UE4/UE5**:
  - `TextureFormat::FloatRgba` decodes 64-bit IEEE-754 half-float textures (`f16` -> `f32`, Reinhard tone-mapping when any finite RGB > 1.0, linear->sRGB on RGB), unlocking UT4 `Landmass_M.uasset` (512x512).
  - `TextureFormat::V8U8` wires existing signed `i8` `(dU, dV)` normal decoding across UE3/UE4/UE45 (UE3 ordinal `25`, UE4/5 ordinal `24`, `"PF_V8U8"`, Xbox 360 `swap_bytes = 2`), unlocking UDK normal maps (`DefaultNormal_Uncompressed`, `T_UDK_Sky_CloudMask01_N`, `LS_Snow_01_N`, `T_UDK_Daylily_N`) and `v805` Xbox 360 normal maps.
- **UT3 SeekFree (`_SF.upk`) and cooked `.ut3` `Import -> Export(Package)` outer chains**:
  - UE3 SeekFree packages and `.ut3` maps store external package hierarchies (`CH_IronGuard_Male -> Materials`, `Envy_Effects -> flares -> Materials`) as `Package` **exports** rather than `Import` chains (`Import -> Export -> Export -> Null`). Walking both `ObjectRef::Import` and `ObjectRef::Export` in `convert::map::import_path`, plus updating `closure.manifest.entries` in `resolve_ue3_slots_from_search`, fixes cross-package UT3 `_SF.upk` character materials (`SK_CH_IronG_Male_Boots01`, `SK_CH_Krall_Male_Thighs01`, `SK_CH_RTeam_Male_Thighs03`), `SK_CH_Krall_Crowd_02` manifests, and `WAR-Torlan_Necris.ut3 :: S_VH_Powerups` (`M_VH_UDamage` -> `T_EFX_Sparks_02`).
- **UT4 / UE45 material role & vector parameter resolution**:
  - `classify_texture_role` now treats `_ao` / `_occ` / `_occlusion` / `ambientocclusion` as `TexRole::Ao` (never promoted to Diffuse in fallback), and base `Material` resolution reads `DefaultValue`/`Constant` colors from expressions wired to `BaseColor`/`DiffuseColor`/`EmissiveColor` (covers `Constant3Vector`/`Constant4Vector`) plus `MaterialExpressionVectorParameter` children (fixing `Robot_ut4_SKELMESH` material gray albedo and `SM_DPSDummy` warm orange `M_DPSDummy`).
- **Sweep ledger & verification notes**:
  - `Unreal II`: `Maps/m01c.un2 :: StaticMesh0` has 4 degenerate vertices at `(0, 0, 0)` (renders blank); `System/ParticleRes/ImpactFX.u` (`v110`, licensee `1585`) remains an unsupported editor stub package. `UT2004`: `AW-Tech.usx` has 0 material/texture imports and `AS_Weapons_SM.usx :: IonCannonStatic` assigns no material slot on the mesh itself (14/19 meshes in `AS_Weapons_SM.usx` already resolve textures).
  - `UT4`: `Vista_01` / `Vista_02` are genuine ~101.6 km / ~163 km space horizon meshes (`gltf_check` bounds cap raised from `1e5` to `1e6` m); empty `SoundWave` stubs (`"contains no inline or .ubulk audio payload"`) count as `skipped`; `run_paks` caps concurrent `.umap` conversions at `min(jobs, 2)` to avoid NFS timeouts (`CTF-Face.umap` 22.3s, `DM-Outpost23.umap` 18.5s).
  - `scripts/sweep.py` classifies `v0.3.10` `script extract` `empty_reason()` outputs (`"has no UnrealScript."` and `"removed when the package was cooked."`) as `no-source` (`skipped`).
  - **13-game full sweep verified (`2026-12-06`)**: `8,933,072` assets across `17,406` packages and `51,861` renders; **0 asset failures** across Unreal, UT99, UT99 Dreamcast, UT99 PS2, UT3 PC, UT3 PS3, UT3 Xbox 360 (`420/420` readable `.xxx`), and UT4 (plus `0` failed packages on UT2004 and UC2, and `0` texture or character failures on UDK).

## Early UE4, ActorX, & Early Pre-release Packages (2026-12-06)

- **Early UE4 (`4.0`–`4.11`, e.g. `ElementalDemo` & `KiteDemo` `ue4=289..451`)**:
  - `FPackageFileSummary`: `VER_UE4_ASSET_REGISTRY_TAGS = 112`, `VER_UE4_SUMMARY_HAS_BULKDATA_OFFSET = 212`, `VER_UE4_WORLD_LEVEL_INFO = 224`, and `VER_UE4_ADDED_CHUNKID_TO_ASSETDATA_AND_UPACKAGE = 278`..`< 326` (`VER_UE4_CHANGED_CHUNKID_TO_BE_AN_ARRAY_OF_CHUNKIDS`), which writes a single `i32 ChunkID` in `ue4=289` before switching to `TArray<i32>` (`DefaultLitSpriteMaterial.uasset` now parses cleanly).
  - `FPropertyTag`: `VER_UE4_ARRAY_PROPERTY_INNER_TAGS = 282`, `VER_UE4_STRUCT_GUID_IN_PROPERTY_TAG = 441` (omits the 16-byte struct GUID on older tags), `VER_UE4_PROPERTY_GUID_IN_PROPERTY_TAG = 503` (omits `bHasPropertyGuid`), and `VER_UE4_PROPERTY_TAG_SET_MAP_SUPPORT = 509` (omits `SetProperty`/`MapProperty` inner tags).
  - Pre-4.12 `UStaticMesh` omits `bUseHighPrecisionTangentBasis` when `ue4 < 4.12` (`S_1_Unit_Plane.uasset` converts with `--ue 4.8`).
  - Pre-4.13 `USkeletalMesh` (`sv < 1`) reads `FSkelMeshChunk4` chunks, `FMultisizeIndexContainer` (skipping a leading 4-byte `bOldNeedCPUAccess` when `ue4 < 283`), and `FSkeletalMeshVertexBuffer` `bExtraBoneInfluences` when `ue4 >= 334 && sv < 7`; `ElementalDemo-WindowsNoEditor.pak` (`--ue 4.8`) goes from `36` converted / `815` failed to **851 converted, 0 failed, 0 unreadable** across `1,744` packages.
- **UE3 `v373/0`, `v490`, `v689/10` packages**:
  - Pre-493 `USkeletalMesh` (`ue3/mesh.rs`) serializes `BulkSerialize TArray<FSoftVertex3>`.
  - `v373/0` whole-file `.xxx` streams write a double `PACKAGE_FILE_TAG` (`0x9E2A83C1` in the `block_size` slot for default `0x20000`), now unwrapped by `Package::decompress_if_compressed`.
  - Xbox 360 untiling (`Package::is_xbox360_ue3()`) now includes `v373/0` and `v689/10`.
- **ActorX `.psk`/`.psa` & loose `.3d` siblings**:
  - Added native ActorX `.psk`/`.psa` reader (`assets/psk.rs`) wired into `scan` and `convert --to gltf`, handling original UT2003 ActorX (`tf=1999801`) `VTXW0000` `u16 PointIndex + 2` padding bytes when `points.len() <= 65536`; **all 18/18** tested `.psk` character files convert cleanly.
  - Loose `.3d` (`export-mesh3d`) now resolves case-insensitive `_d`/`_a`, `*d`/`*a`, and sibling `*_a.3d_nested/` folders (`B1EXP_D.3D`, `8ball3_d.3d`), and `read_frames` (`vertex_mesh.rs`) skips trailing frame alignment padding (`0864v/Models/Kralld.3d`: 254 verts in 1024-byte frames).
- **Early pre-release packages (`UE1 v54/0`, `UC1 v119/29`, early UE3 `v186/0`, `UE1 v35`)**:
  - UE1 `version < 54` omits the import/export `PackageIndex` (outer); `v54+` reads it as `i32` (e.g. a `v54/0` texture package).
  - `uses_uc1_names()` covers `licensee_version 28..=30` (`UC1 Weapons.ukx` `v119/29`).
  - `is_early_ue3_proto()` (`Ue2`, `v180..=194`, licensee 0, e.g. `v186/0`) enables `uses_int32_indices()` with 32-byte export records + `ComponentMapCount * 8` (11/11 probed `v186/0` packages open and scan cleanly).
  - **Boundary — UE1 `v35`**: `Engine.u` opens cleanly and converts 17 textures & sounds, while 1997 pre-v45 `UMesh` objects use a distinct pre-release binary layout (read later; see the pre-release UE1 meshes section).

## Weapon & Character Mixer Audit (`feat/v0.3.15-mixer-showcases-and-cuts`, 2026-12-07)

- **Weapon forward-axis detection (`mixer/weapon/parts.rs` & `mod.rs`)**:
  - `is_muzzle_name` now matches UT3 `MF` (`SK_WP_Stinger_3P_Mid`), `Bio_MF` (`SK_WP_BioRifle_1P`), `tip2`, `muzzleflash`, `muzzleflashsocket`, `barrelend`, and `weaponpoint` while filtering `eject`/`shell`/`casing`; `is_rear_name` detects rear-hand/stock bones (`detect_frame_with_rear`).
  - Horizontal-axis dominance prefers X/Y over Z whenever `Z <= 1.15 * horiz_max` (fixing `BioRifle_3rd` where a tall side profile slightly exceeded X), removes the blind `_ if a == 0 => true` default so `-X` meshes (`NEWTranslauncher_3rd`) orient forward correctly, and prioritizes `zero_t < 0.38` grip-pivot cues before area tapering on flared wide-muzzle UT99 launchers (`EightHand`/`8Ball3rd`).
  - `dense_cut_t` trims sparse trailing vertices across an empty gap (such as `Flak_1st` rear floaters) by bucketing into 10 longitudinal bins with a `max(total / 12, 2)` triangle-count threshold, and `joint_anchor_and_diameter` computes single-pass cut-plane bounding-box centers/diameters to blend donor scaling (`0.50..=1.55 * len_scale` for barrel/stock) so thin rails/handles do not blow up joint diameters.
  - **Sutherland-Hodgman seam plane clipping (`parts::cut_plane_section`, `mod::append_clipped_triangles`)**: centroid-only triangle classification left long triangles (e.g., `SK_WP_ShockRifle_1P` rails, `SK_WP_Stinger_1P` shroud, `SK_WP_RocketLauncher_3P` rear edge, `ImpactHammer` rear fins) poking across `stock_end` / `barrel_start` cut seams. Non-bone geometric triangles now clip cleanly against `stock_cut_t` / `barrel_cut_t` using exact half-space polygon slicing with barycentric normal, UV, influence, and morph-target interpolation, anchored on `cut_plane_section` (excluding `Scope`/`Grip`/`Magazine`/`Hands` so cut sides do not double-emit) with shared per-source material `slot_maps` preventing duplicate material slots.
- **UT99 & UT3 stock modular quirks (observed during showcase audit)**:
  - UT99 `BotPack.u` third-person held meshes (`SniperRifle`, `ShockRifle`, `minigun2`, `ImpactHammer`, etc. with `"view": "third_person"`) are closed solid geometry pointing along `+X` with no floating hands, unlike hollow single-sided pickup meshes.
  - UT3 modular `Thighs` meshes stop at the knees without lower leg/boot skinning (`Boots` meshes carry calf/shin vertices onto `b_LeftLeg`), so full lower-body legs must come from full-character bases (such as UT2004 characters) when assembling cross-engine Lego mixes.
  - UT3 `SK_CH_Krall_Male_Helmet02` is a hollow brow shell requiring a full head (`SK_CH_Krall_Male_Head02`), and UT3 Krall's hunched posture pitches the head mesh upward (~38 degrees in X) when retargeted onto upright UT2004 rigs unless corrected with a per-part `rotation` nudge (`[-38, 0, 0]`, see `docs/recipes/examples/krall-bio-mercenary.recipe.json`).
- **1,000-combo stock mixer sweep (observed run, 500 characters + 500 weapons, stock UT99/UT2004/UT3 only)**:
  - Characters: **499/500 passed (99.8%)**, 1 height outlier (`2.96 m` > `2.95 m` threshold), zero crashes, zero missing textures, `Idle_Rest` present across all mixes, outward normal ratio min `0.9669` / avg `0.9947`.
  - Weapons: **362/500 strict pass**, 98 flagged only informational `'plasma: the class draws no mesh (sprite or particle projectile)'` from procedural `PlasmaSphere`, 40 compact-aspect (`aspect < 1.5`), **0 crashes, 0 backwards barrels, 0 missing textures**, outward normal ratio min `0.9681` / avg `0.9974`.

## Engine-Accurate Cinematic Rendering (`v0.3.16`, 2026-12-07)

- **Per-engine scales chosen in Unrealizer (`photo/cinematic.rs`, `loaders.rs`)**:
  - `ViewMesh.game` is stamped at load time via `identify_package` for Unreal packages (`.u`, `.utx`, `.ukx`, `.upk`, `.uasset`, `.umap`), directly as `Title::Unreal2` for Golem `.gem`, directly as `Title::Ut99` for `.3d` vertex meshes, and `None` (matched by `"glTF · ..."` source prefix) for glTF files.
  - `GameRenderProfile` maps each engine to Unrealizer's portrait/DoF meter scales: UE1/UE2 (`0.01905` m/UU, `16 UU = 1 ft` convention), `Ut99Ps2` (`0.0065` when raw Z-height > `200.0` UU based on ~265 UU PS2 actor heights), UE3 (`0.02` m/UU, `1 UU = 2 cm` convention), and UE4/UE5/glTF (`0.01` m/UU official Unreal `1 cm` unit).
  - Keeping DoF scaling symmetric (`eff_mpu = 0.35 / focus_dist_uu` when `focus_dist_uu > 1e-3 && focus_dist_uu * meters_per_unit < 0.35 m` in `photo/post.rs::apply_dof_bokeh`) prevents focus-plane mismatch on small close-up weapons and props (verified on `UPak.u :: Car1st`).
- **Engine-faithful material & texture propagation (`ue45/material.rs`, `convert/character.rs`, `loaders.rs`, `scene.rs`, `shader.wgsl`)**:
  - `ue45::material` now resolves and caches `emissive_object` -> `emissive_textures` alongside diffuse and normal maps (`to_gltf_normal()` flips UE DirectX `-Y` normal green to OpenGL `+Y` during decode), and `loaders.rs` propagates `emissive_textures`, `emissive_color`, `roughness`, and `metallic` onto `ViewMaterial.surface`.
  - UE3 characters in `loaders.rs` now invoke `ViewMesh::apply_slot_maps` so decoded normal and emissive maps reach the GPU viewer/renderer.
  - Per-game shading (`classify_material_for_game` + `GameRenderProfile`) handles UT99 `<set>4<Name>` face skins (`cmdo4blake`, `sgirl4cara`, etc., anchored to known UT99 prefixes), UT3 `Mhead`/`Fhead`/`Ghead` tokens with `IronGuard` faction guard across titles so human faces stay skin rather than iron armor, UE2 `SpecularityMask` coat/roughness modulation via `use_reflection_mask_for_coat` (`pflag 16` in `render.rs`/`shader.wgsl`), non-pink species scatter (`Necris` cool desaturated `[0.55, 0.65, 0.72]`, `Krall`/`Skaarj`/`Genmokai`/`Brute` olive-reptilian `[0.45, 0.75, 0.35]`), and on authored UE4/UE5/glTF PBR assets restrains clearcoat weight (`0.12` vs `0.32`) and procedural roughness noise (`0.15` UE4/5, `0.08` glTF).
- **Native linear HDR + AgX studio pipeline (`shader.wgsl`, `render.rs`, `photo/post.rs`)**:
  - Added `Rgba16Float` linear HDR capture (`capture_hdr`), 16-tap rotated Vogel-disk key shadows, 3-point `CinematicStudio` softboxes, wrapped RGB subsurface scatter, GGX + clearcoat + IOR 1.376 cornea shading, AgX curve with Medium-High / High Contrast presets, 4-level HDR bloom, and 32-tap DoF bokeh with foreground silhouette rejection (verified visually across Unreal/UT99 `UPak.u`/`Marine_d.3d`, UT2004 `MercFemaleA`, Unreal II `Aida.gem`, UC2 `K_Female.ukx`, UT3 `CH_Krall_Cine.upk`, and UE4 `--ue 4.18 SK_Inner_Female1.uasset` at ~670–720 ms for `1920x1080` on RX 9070 XT).

## UE1/UE2 Texture & Shader Material Fixes (2026-12-07)

- **UE1/UE2 `TEXF_RGBA8` BGRA byte order (`codecs/texture/mod.rs`)**:
  - UE1/UE2 uncompressed `TEXF_RGBA8` (format ordinal `5`, Direct3D `D3DFMT_A8R8G8B8`) stores little-endian `[B, G, R, A]` bytes rather than `[R, G, B, A]`. `decode_rgba8` swaps `R` and `B` (`[px[2], px[1], px[0], px[3]]`), fixing the blue channel-swap across classic UT99/Unreal skins (verified against UT99 `Malcom_Face` and full 150-character UT99 Roster renders).
- **UE2 `Shader` `Specular` (sphere envmaps, cubemaps, and `SpecularityMask` roughness) (`assets/ue2/material.rs`)**:
  - `Shader.Specular` pointing to a 2D `TexEnvMap` (directly or through `TexModifier` subclasses such as `TexOscillator`, `TexPanner`, `TexRotator`, `TexScaler`, and `TexMatrix`) represents view-space sphere reflection rather than a UV-space glow map. `eval_shader` skips baking 2D `TexEnvMap` `Specular` nodes into `EmissiveMap` via `add_specular` and keeps `Cubemap` `Specular` nodes without a `SpecularityMask` out of the sphere-env branch.
  - Independently of env-map kind, whenever any `Shader` has both `Specular` and `Diffuse`, `eval_shader` scales `roughness` smoothly from `SpecularityMask` mean alpha (`(0.70 - 0.35 * mean_a).clamp(0.35, 0.70)` instead of flat `0.35`), eliminating over-glossy plastic sheen and rim-glow bleed on skin/cloth (verified on 36 UC2 and 76 UT3 character renders).
- **Multi-slot species skins in UT2004 `.upl` rosters (tooling note)**:
  - UT2004 Species scripts sometimes assign a 3rd material slot (`P.Skins[2]`) outside `.upl` (`Nali Windstalker`: `UC2Mats.Nali_Windstalker_Opacity`, `Kraag`/`Szalor`: `UC2Mats.Skarrj2_Pshader`, `Jester`: `UT3Mats_TwinSouls.Jester_Hair_FB`, `Reaper`: `UT3Mats_TwinSouls.Reaper_Hair_FB`). Without applying that slot override, slot 2 renders untextured in standalone studio renders.

## Security, Windows, Parser & Automated Testing Audit (2026-12-08)

- **AMD Windows parallel `wgpu` headless device deadlock (`golden_renders.rs`)**:
  - Spawning separate `wgpu::Instance` / headless `Device` contexts concurrently across parallel Rust test threads on AMD Radeon Windows hung at 100% CPU (`16,832` CPU-seconds in one observed test run before forced termination), while `--test-threads=1` passed in ~3 seconds. Sharing a single `OnceLock<Result<Mutex<(Device, Queue)>, String>>` serializes `golden_renders` renders cleanly across parallel test threads on Windows.
- **Windows `canonicalize()` verbatim `\\?\` prefix (`games/mod.rs`, `browser.rs`, `diagnostics.rs`)**:
  - `std::fs::canonicalize()` returns `\\?\C:\...` (or `\\?\UNC\server\share`) verbatim prefixes on Windows, which surfaced in `unrealizer games` output and breaks `explorer.exe` launches. Strip `\\?\` / `\\?\UNC\` via `strip_verbatim_prefix` before display or shell handoff.
- **Viewer animation state & worker-thread recovery (`anim.rs`, `app.rs`, `app_bridge.rs`)**:
  - Material edits bump `Scene::revision()` and stopped `AnimPlayer` unless `player.adopt_scene(&scene)` runs alongside camera preservation (in `apply_material_override`, material edit/reset handlers, and `handle_bridge_animation` before `tick(0.0)`), whereas `reset_material_state_from_scene()` intentionally calls `player.stop()` before `adopt_scene(&scene)` when replacing the active mesh.
  - Background loader/export/material/print/script worker threads wrap execution in `std::panic::catch_unwind` so uncaught worker panics return error results over their channels instead of leaving `loading`, `bridge_opening`, `exporting_count`, or `busy` flags permanently wedged.
- **Malformed package & third-party texture decoder bounds (`ue3/anim.rs`, `ue45/skeletal_mesh.rs`, `ue45/static_mesh.rs`, `codecs/texture/block.rs`)**:
  - `texture2ddecoder 0.1.2` can panic on shift/subtract overflow in debug builds (`bc6.rs`, `astc.rs`) on malformed block bytes; wrap calls in `std::panic::catch_unwind` and validate compressed byte length + ASTC block size (`4..=12`) before allocating output pixel buffers.
  - Validate UE3 `Acf::Identity` track key counts against `num_frames` and remaining reader bytes, reject `FSkinWeightVertexBuffer` `stride == 0` with `vertices > 0` / buffer overflow before vertex loops, and reject UE4/UE5 `PositionVertexBuffer` `size != 12` whenever bulk `count > 0`, regardless of header `n`.

## Unreleased (post-v0.3.17): Deep-Test Fuzz & Unreal II Early Licensee Fixes (2026-12-08)

- **Unreal II Steam Legend licensees (`package/header.rs`, `assets/level.rs`, `assets/ue2/static_mesh.rs`)**:
  - Steam Unreal II ships `v110` packages under four licensee numbers: `2481` (253 packages), `2609` (38), `1331` (18 `System/ParticleRes/*.u`), and `1585` (7 `System/ParticleRes/*.u`). `PackageHeader::is_unreal2()` now recognizes `1331 | 1585 | 2481 | 2609`.
  - Early UE2 `v110/lic=1331` `FBspSurf` still carries a 4-byte `PolyFlags2` (`u32`) after `PolyFlags` (fixed in `level.rs`), removed by `lic=1585`.
  - Pre-retail `v110/lic=1585` `UStaticMesh` (`System/ParticleRes/ImpactFX.u :: StaticMesh1`, 36 triangles) omits the second `FBox`, stores `first_index`/`first_vertex`/`last_vertex`/`num_faces`/`is_strip` + inline `Material` compact index per section, and packs 32-byte interleaved `(position, normal, uv)` vertices before the `i32` revision and `u16` index stream (`parse_static_mesh_u2_early`).
  - Degenerate 0-extent static meshes (`Maps/m01c.un2 :: StaticMesh0`, 4 vertices at `(0,0,0)` with zero-size valid `FBox` bounds) are diagnosed as `ParseError::EmptyAsset` (`"saved empty"`) in `static_mesh.rs`, non-matching zero-size renders error cleanly in `unrealizer render`, and `scripts/sweep.py` indexes `"<kind> <name> is saved empty"` notes and treats empty/0-triangle `.u` code-package maps as warnings/skipped (`ut2004` + `unreal2` sweep per 2026-12-08 sweep report: `1,322` packages, `10,080` renders, 0 package/render/asset failures).
- **`texture2ddecoder 0.1.2` libFuzzer abort guards (`codecs/texture/bc6h.rs`, `codecs/texture/block.rs`)**:
  - Because `libFuzzer` aborts directly on Rust panics before `std::panic::catch_unwind` can intercept them, BC6H decoding now uses our own pure-Rust `codecs/texture/bc6h.rs` decoder (avoiding `texture2ddecoder`'s shift overflow in `bc6.rs`), and `validate_astc_blocks` enforces ASTC §C.2.24 header/weight/CEM limits and rejects §C.2.23 void-extent HDR blocks containing Inf/NaN half-floats (`floor(-inf)` `i32::MIN - 1` underflow in `texture2ddecoder 0.1.2` `astc.rs` `floor()` helper).
- **UDK `v868`, UC1 Xbox `StaticMesh` & UT4 `.pak` corpus sweep fixes (`ue3/static_mesh.rs`, `ue3/level.rs`, `convert/map.rs`, `common.rs`, `ue2/static_mesh.rs`, `batch.rs`, `ue45/bulk.rs`, `ue45/sound.rs`, `ue45.rs`, `scripts/sweep.py`)**:
  - **UDK `v868`**: `UStaticMesh` adds a `24`-byte `FkDOPBounds` root bound before `kDOPNodes`/`kDOPTriangles` (`>= 770`), `>= 823` extra flags/bytes (`unk_flag`, `extra_count * 4` below `v829` and `7`-byte `FStaticMeshUnk5` at `>= 829`, `_f74`), `>= 859` field (`_unk859`), conditional `has_ps3_data` (`>= 618 && !is_ut3_xbox360`), and `2 | 4`-byte index elements; `skip_state_frame_ue3` (`>= 691`) shrinks `ProbeMask` to `u32` + `LatentAction` `u16`; `FBspSurf` (`>= 674`) grows from `56` to `60` bytes (`+ iLightmassIndex`). `local_search_dirs` walks `Content/` + sibling `Engine/Content/` trees so maps resolve stock packages, and `is_ue45_umap` (8-byte header peek) keeps non-negative-version UE3 `.umap` files (`Engine/Content/Maps/Templates/Template_*.umap`) routed to the legacy map loader (UDK corpus sweep per 2026-12-08 sweep report: `PASS (warnings)`, `234/0/0/0/49` packages, `671` static meshes, `20` maps / `40` map matrix rows `28/12/0/0`, `722` renders, `0` failures).
  - **UC1 Xbox (`v119/lic=28..=30`)**: `UStaticMesh` writes binary `FStaticMeshMaterial` (`u8 flag + CompactIndex material`) rather than UE2 `>= 118` tagged struct arrays (excluded from `tagged_struct_arrays` in `common.rs` while keeping standalone structs as tagged lists, and read natively in `materials_from_props`), plus `24` quantization floats (`VectorBase` + `VectorScale`) after `_bounds2` (UC1 corpus sweep per 2026-12-08 sweep report: `116/116` static meshes `94/22/0/0`, `207` renders, `0` failures; remaining UC1 failures are `16` console `.uax` XACT `.xwb`/`.xsb` stubs and `System/MenuLevel.lin` with no world BSP).
  - **UT4 `.pak` empty `SoundWave` stubs**: `ue45::bulk::read_bulk_status` distinguishes missing external `.ubulk` files (`MissingExternalFile`) from empty bulk slots so `batch.rs` (`run_archives_inner` & `fn item`, matching typed `ParseError::EmptyAsset`) keeps missing `.ubulk` errors as failures while recording stripped `SoundWave` stubs as `"nothing-to-convert"` + a saved-empty note, and `scripts/sweep.py` marks matching per-asset saved-empty archive rows `skipped` (UT4 corpus sweep per 2026-12-08 sweep report: `PASS (warnings)`, `6251/0/0/0/7103`, `0` failures).



## Skinned FBX export: full skin weights into UE 5.9 (2026-12-08)

- **Why FBX for characters**: UE 5.9 Interchange glTF import reads only `JOINTS_0`/`WEIGHTS_0`, so a vertex keeps at most 4 bones. FBX has no per-vertex cap. A scan of released games found 7 meshes carry more than 4 influences (UT2004 `NecrisM` up to 7, `Scene3_Malcom` up to 7, `scene3_alien_mesh`; UC2 `Torg_Body`, `Nephtys_Body`, `HUD_WpSwitch`; Unreal II `FlyingSnake`).
- **Cluster `Transform` is stored in bone space**: the FBX SDK API presents `FbxCluster::GetTransformMatrix` as the mesh's global bind matrix, but the file stores `inverse(TransformLink) * MeshGlobal` (the inverse bind matrix when the mesh sits at the origin). Blender's exporter writes it that way and both Blender's importer (`mesh_matrix = tx_bone @ tx_mesh`) and ufbx (`mesh_node_to_bone`) read it that way. Writing identity there puts the mesh at the bone's inverse in Blender (character lying down, off by up to 1.7 m).
- **Blender cannot import ASCII FBX** (`ASCII FBX files are not supported`). Write binary FBX 7.4: 13-byte node headers (`u32` end offset, property count, property bytes, `u8` name length), a 13-byte null record after children (and after a property-less, child-less node that is not last), zlib arrays (`encoding 1`), the fixed `FileId`/`CreationTime` pair, and Blender's footer (`encode_bin.py`). UE 5.9 and Blender 5.3 both read it.
- **UE2 skeletal meshes have no stored normals**: write the same smooth fallback normals glTF uses (`has_placeholder_normals` / `smooth_vertex_normals`) or shading comes out flat-dark.
- **Weights are written as stored**: UE2 sums run 0.991–1.0; glTF renormalizes, FBX keeps the source values and UE renormalizes on import.
- **UE 5.9 import (FBX SDK path, default) keeps everything**: `scripts/ue_fbx_skin_dump.py` + `scripts/fbx_skin_compare.py` on 10 characters (UT2004 NecrisM, Scene3_Malcom, scene3_alien_mesh, MercFemaleA; UC2 Torg_Body, Nephtys_Body, HUD_WpSwitch; Unreal II FlyingSnake; UT3 TwinSouls; one more UE3 character): every vertex found, 0 influences lost (116 vertices with 5–7 bones kept all of them), max weight difference 1.5e-5 (UE stores 16-bit weights), bone heads within 0.00002 cm. UE maps the file back to the original Unreal coordinates exactly (`(x, z, y)` swap, no mirror).
- **UE import warnings are cosmetic here**: "No smoothing group information" (normals are imported from the file) and "BindPose Matrix generation acquired 2 different Matrices from FbxCluster vs FbxPose" (raised by the FBX SDK path; the imported bind pose still matches to 0.00002 cm).
- **Blender check**: `scripts/blender-fbx-check.py` imports the FBX and the glTF of the same character and compares positions (≤1 µm), bone heads (≤2 µm) and weights; all 10 pass.

## FBX skeletal animations into UE 5.9 (2026-12-08)

- **Unreal reads the frame rate from `TimeMode` only**: `FbxTime::GetFrameRate(TimeMode)`. A custom mode (14) comes in at a wrong rate (12 fps here) whatever `CustomFrameRate` says, and every take then fails "Animation length ... is not compatible with import frame-rate". Write a standard mode: 24=11, 25=10, 30=6, 48=5, 50=4, 60=3, 72=16, 96=15, 100=2, 120=1, 1000=12.
- **One rate per file**: Interchange imports every take of a file at the file's rate. Source rates vary a lot inside one character (UT2004/UC2: 1.875–60 fps; UT3: 30 plus single takes at 35, 45 and 51 fps). So `convert --to fbx` writes `<Name>_Anims/<Seq>.fbx` (skeleton, bind pose, one take) per animation, at the lowest standard rate the take's keys divide. Import them with Interchange "import only animations" and the character's Skeleton.
- **Rates no standard mode fits** (35, 45, 51 fps): resampling cannot be exact because the source keys fall between grid points. The error is first order in the step: UT3 `Dbl_Jump_Idle_Up_Rif` at 45 fps is 13.6° worst at 30 fps, 3.4° at 120 and 0.45° at 1000. These files keep the take's own rate in custom mode. `unreal_import_rates.json` lists the rate, and the Interchange animation pipeline's `CustomBoneAnimationSampleRate` (int) set to it imports every key exactly.
- **Bake keys to every frame (slerp)**: Unreal samples the FBX curves at each frame. Sparse UE2 keys would otherwise be blended as linear Euler between far-apart keys rather than the engine's quaternion slerp.
- **Takes must be whole frames, at least 1/30 s**: a sub-frame length is rejected (unless "Snap to closest frame boundary"), and a one-pose take shorter than 1/30 s trips `ensure(Transforms.Num() == BakeKeyCount)`. Round the stop up to a frame, minimum `ceil(rate / 30)` frames.
- **FBX SDK gimbal snap**: when a bone's local rotation has Euler XYZ Y within about 0.08° of ±90 (1 − |sin Y| < 1e-6), the SDK snaps Y to exactly 90° and folds the rest into X, which bends the bone by up to that angle. `RotationOrder` (with `RotationActive`) and `PreRotation` do not help, because the SDK decomposes the whole local rotation. Toes and forearms that bind at 90° hit this: 5 of 763 animations, at most 1.1 mm. UE 5.9's experimental ufbx reader avoids nothing here; it dropped 15 of MercFemaleA's 89 animations and bent others by up to a metre. `scripts/fbx_anim_compare.py` re-evaluates such samples with the snap and reports them under `fbx_sdk_gimbal_snap`.
- **Blender import**: actions come in as `Armature|<take>|BaseLayer`, and the importer shifts keys by `anim_offset` (default 1 frame); pass `anim_offset=0.0` to compare. The scene fps comes from the file. Bones an action does not key keep the last pose set, so reset the pose before each action.
- **Euler keys**: extract Y with `atan2(-m20, hypot(m00, m10))`; `asin` gives 89.98 at 90°. Pick between the two equivalent triples, each unwrapped by whole turns, whichever is nearest the previous key, so linear keys never spin the long way.
- **Results**: Blender 5.3, all-in-one FBX vs glTF, 8 characters and 763 actions: within 0.02 mm, except the 3 odd-rate takes that file resamples. UE 5.9, per-animation files, 11 characters: all 763 imported, lengths and frame counts match, bones within 0.05 mm apart from the 5 gimbal-snap animations; skin unchanged (0 influences lost, weights within 1.5e-5).

## Mathematical UT2004 character porting (`ut2004_port`, `port-ut2004`, `verify-ut2004`) (2026-12-09)

- **Unreal II body tags and voice registration (2026-12-22)**. The old
  `ut_<tag>` leaves had no skin weights. Hiding a leaf left its parent limb
  visible. The port now points `spine` at `Bip01 Spine1`, the thigh tags at
  the thighs, and the forearm and head tags at their corresponding joints.
  The gun still uses its calibrated helper. A synthetic port test checks
  all six `MESH ATTACHNAME` lines, the voice class, and its `System/<Pkg>.int`
  registration. Roster tests check inherited voice gender and explicit
  `BotUse=0`. In-game dismemberment and voice selection remain unverified.
- **Shared UE2 FK & archetype-matched calibration (`ut2004_port/{pose,calibrate,verify}.rs`)**:
  - UE2 `USkeletalMesh` / `.psk` / `.psa` bind and animation rotations conjugate every non-root bone (`i > 0`) while keeping bone `0` un-conjugated (`fk`), and `ULodMesh` placement applies `(rot(p) - origin) * scale` (`PawnXf`). Solving scale and floor Z directly against live stock UT2004 archetypes (`HumanMaleA.MercMaleD`, `HumanFemaleA.MercFemaleA`, `SkaarjAnims.Skaarj2`, `Jugg.JuggMaleA`, `Bot.BotA`) lands height within `0.0%` and idle floor drift at `0.00 UU`.
  - Cross-rig bone classification (`classify_bone` / `find_joint`) spans Biped (`Bip01 *`), UT3 (`b_*`), UC2 (`nf_b_*`/`sk_b_*`), Mixamo, and UE4/5 (`hand_r`). Biped-only `Bone_weapon` `barrel_dot` checks are gated to `same_rig_family` (`>= 80%` bone name overlap) so non-Biped rigs do not false-fail.
- **Coordinate-independent motion solvers (`ut2004_port/motion.rs`)**:
  - Two-bone analytic IK (`solve_two_bone_ik_in_place`) solves directly in pawn space from FK joint vectors (`B - A`, `C - B`) with shortest-arc swing quaternions (`qswing`), then restores the end effector's original pawn-space orientation so wrists and feet stay level on controls/pedals across Biped, Golem, UT3, and UC2 bone axes.
  - Zero-phase upper-body Gaussian smoothing (`smooth_upper_body_sequence`) explicitly skips root (`bone 0`), pelvis/hips, and all leg bones so planted feet never slide while noisy Unreal II Golem mocap upper-body jitter is smoothed.
- **Per-game UT2004 adapters (`ut2004_port/{adapters,ut99}.rs`)**:
  - **UC1 / UC2**: Unpacks UC1 v119 packages directly in memory from `XBoxGame.umd`; auto-pairs UC2 `*_Body` + `*_Head` onto UT2004's 2-slot layout (`Body=0`, `Head=1`), merges `*_Common` animations, overlays `b_hair*` cable-hair tracks onto `Idle_Rest` for menu display, and emits real left-hand akimbo `#exec MESH ATTACHNAME TAG="bip01 l hand"`. Note on `assets/ue2/anim.rs`: UC2 flex tracks (types 3/5) omit `KeyTime` on uniform-sampled tracks (`key_time.is_empty()` while `key_quat.len() == num_frames`); `build_sequence` must distribute keys across the sequence span rather than collapsing to 1 frame (fixing 305/310 frozen UC2 sequences on `K_Female.ukx`).
  - **Unreal II (`.gem`)**: `assets/golem.rs` already converts Golem Y-up RH into Unreal Z-up IR (current shipped behavior; do not double-rotate); `load_unreal2_source` auto-mounts sibling `*Head.gem` parts onto the body's head bone (`+bind_global[head].t`, 100% head-bone weight — Golem heads are stored in body axes at the head origin), loads companion `*Anims.gem` via `--anim-pkg`, renames `Merc *` onto `Bip01 *` (renaming only the first weapon attach point to `Bone_weapon` to prevent duplicates), and maps full `U2ArmorAnims` parity slots (`Still_FrRp01.LG` for `Idle_Rifle`, `AimFrwd_Fr01.SH` for `Idle_Biggun`, `DuckIdle-DuckBreathe_Fr01.LG`, `Jump_Fr01.LG`/`JumpNone01.FT`/`Land_Fr01.LG`, `Dodge*_Fr01.LG`, `Flip*01.LG`, `Turn_Fr01.LG`, `Swim_Fr01.LG`). Both Unreal II Golem and UT3 meshes face `+Y` in raw mesh space and need `solve_facing_yaw_snap` (`-90°` yaw = `-16384`) to match UT2004's `+X` forward pawn axis.
  - **UT3 (`.upk`/`.xxx`)**: Resolves missing diffuse textures from sibling same-prefix `.upk` packages (e.g. `CH_Krall_Male.upk` for `CH_Krall_Cine.upk`), merges external UT3 `AnimSet` packages via `--anim-pkg` (requiring `>= 4` overlapping skeleton bones), maps full `UT3HumanAnims`/`UT3KrallAnims` slots (`Idle_Ready_Rif`, `Crouch_Idle_Ready_Rif`, `Jump_Idle_Up/Down/Land_Rif`, `Dbl_Jump_Idle_Up_Rif` for dodges/double-jumps, `Run_*_Rif`, `Crouch_*_Rif`), appends UT2004's 16 required alias leaf bones onto native `b_*` rigs without touching weights, and initializes unkeyed PhysX cloth/hair tracks to `.psk` bind translation so UE2 ActorX never collapses them to `(0,0,0)`.
  - **UT99 / UE1 (`.u`)**: Handles both Bonus Pack 4 `SkeletalMesh` and `LodMesh`/`Mesh` vertex-animated characters. For vertex meshes, rotates vertices by the inverse of the donor UT2004 rig's `legacy_placement.rotation` (e.g. `yaw = -16384`) before height/sole alignment and anatomical bone-segment skinning, preserves the donor's `legacy_placement`, and links the stock UT2004 `MeshAnimation` (`#exec MESH DEFAULTANIM`) without mutating stock animations in memory (`resolve_ue2_slots_from_search` also resolves external `MeshAnimation` automatically so `unrealizer render` and viewer previews animate linked characters). Word-boundary matching is required when filtering deform bones so `"ear"` never filters `"forearm"`.
- **Compile, foot-slide, visual contact sheet, & live retail-3369 soak (`port-ut2004 --compile`, `scripts/verify_ut2004_sandbox_matrix.py`, MCP tools; 2026-12-09 build snapshot)**:
  - `--compile` validates `System/` on the target UT2004 folder, invokes `games::ut2004::compile_package` (`ucc make` + binary `FMeshMaterial.TextureIndex` sequential slot patcher), and runs `verify_package_against_install` on the built `.u` binary (`8` package checks without `--upl` including `foot_slide`, `9` with `--upl`; `--strict` fails if post-compile verification errors or fails). `foot_slide` measures median planted stance-foot backward ground speed during `RunF` against UT2004's `440 UU/s` pawn run speed (stock `MercMaleD = 462 UU/s`, `MercFemaleA = 357 UU/s`), reporting the residual `|planted_speed - 440|` as slide; all 6 ported test characters pass `foot_slide` (`328–440 UU/s` planted foot speed; `0–112 UU/s` slide residual).
  - `scripts/verify_ut2004_sandbox_matrix.py` automates all 6 ports (`UT99 Soldier`, `UT99 PS2 Male`, `UC1/UE2 Fem`, `UC2 Lauren`, `U2 MarineLight`, `UT3 Krall`) in a marker-guarded sandbox, renders a 6x3 compiled-`.u` contact sheet (`Idle_Rifle`, `RunF`, `Vehicle_Driving`), and boots a live retail-3369 UT2004 dedicated server (`wine UCC.exe server` + `UnrealizerPortProbe` mutator, noting `xUtil.PlayerRecord.Portrait` and `.Species` are already object/class refs, not strings, and Steam Linux ships lowercase `maps/`). Measured 2026-12-09 sandbox soak: `6/6 PASS` (`UT99SoldierSB`, `UT99PS2MaleSB`, `UC1FemSB`, `UC2LaurenSB`, `U2MarineSB`, `UT3KrallSB`) with zero roster locks, zero `DynamicLoadObject` errors, and live `xPawn.Setup` + animation playback verified. Both `unrealizer_verify_ut2004` (read-only) and `unrealizer_port_ut2004` (write, `--compile` gated by `--allow-install`) are exposed via MCP (31 tools total as of 2026-12-09).
- **PS2 UT99 skeletal reference rigging, native PS2 ActorX `.PSK`/`.PSA` support, & symmetric `Vehicle_Driving` IK (`assets/psk.rs`, `ut2004_port/{ut99,motion,port}.rs`) (2026-12-09)**:
  - **2000-era PS2 ActorX `.PSK` wedge material slots (`assets/psk.rs`)**: In the 2000-era PS2 UT99 ActorX skeletal sample set (`ut_ps2_male.PSK`, `ut_ps2_fem_soldier.PSK`, etc., `5` `MATT0000` entries), every `FACE0000` record writes `material_index = 0` while the real per-slot material ID lives on each `VTXW0000` wedge (`wedge.mat_index`), with `MATT[0]` and `MATT[1]` both referencing `texture_index = 0` and `MATT[2..=4]` referencing `texture_index = 1..=3` (4 UT99 slots `0..3`: chest, legs, arms/pauldrons, head/face). When all faces report `0` and wedges carry non-zero material indices, `read_psk` remaps each face via `MATT0000[wedge.mat_index].texture_index` and deduplicates `mesh.materials` in `texture_index` order so all 4 UT99 skin slots resolve cleanly.
  - **PS2-to-PC UT99 skeleton, artist weight & `.PSA` animation transfer (`ut2004_port/ut99.rs`)**: When porting PC UT99 `BotPack.u` vertex meshes (`Soldier`, `SGirl`, `Commando`, `FCommando`, `Boss`), `transfer_ps2_rig_to_pc_ut99` automatically locates Epic's matching PS2 UT99 `.PSK` + `.PSA` pair (`ut_ps2_male`, `ut_ps2_fem_soldier`, `ut_ps2_male_commando`, `ut_ps2_fem_commando`) and transfers the native 47/51-bone PS2 skeleton, artist skin weights, and full 66–68 clip PS2 `.PSA` animation library (mapped to 31 UT2004 core slots -> 98–100 sequences) onto the PC vertex mesh instead of falling back to generic UT2004 Biped retargeting (non-BotPack UE1 meshes like `UPak.u :: marine` still use `fit_and_retarget_ut99_biped`). Key mathematical findings:
    - Naive single-frame `LBS^-1(StillSmFr[0])` unposing bakes a ~25° forward spine hunch and ~19 UU head drop into the PC bind pose because PC `StillSmFr[0]` leans forward relative to PS2 `StillSmFr[0]`.
    - Because PC and PS2 `Soldier`, `SGirl`, `Commando`, and `FCommando` share the exact same 4-slot UV texture atlas (median UV distance `0.0062–0.0066`), matching each welded PC vertex via exact **2D UV-triangle barycentric correspondence** (`closest_pt_uv_tri`) with multi-frame 3D trajectory + Left/Right hemisphere tie-breaking maps body vertices directly onto PS2's upright symmetric bind surface (0.0° hunch, pixel-for-pixel pose parity with native PS2 renders across `Idle_Rifle`, `RunF`, `Vehicle_Driving`), while PC-only extras (`duv >= 0.035`, e.g. Commando antenna / SGirl ponytail) and non-shared-atlas `Boss` (`Taunt1/Taunt1` upright open-arm primary pose) are placed rigidly via per-bone **Horn unit-quaternion Procrustes** (`fit_rigid_horn`, 4x4 Jacobi eigensolver, guaranteed `det(R) = +1`).
    - On ~300-vertex PC meshes, collapsing PS2 leaf/prop weights (`Finger*`/`Nub`/`Hand -> Forearm`, `Toe* -> Foot`, and `Bone_L/R_shoulder -> Bip01 L/R UpperArm`, which is a `Clavicle` sibling of `UpperArm` on PS2 rigs) plus a skeleton-tree adjacency guard (`tree_dist >= 4 || L-vs-R`, preserving `Spine2 <-> UpperArm` at `tree_dist == 3`) eliminates wrist paddles, trailing-boot fins, shoulder-pauldron detachment under `Vehicle_Driving` IK, and cross-hand bleed while retaining the full PS2 skeleton for UT2004 weapon sockets.
  - **PS2 UT99 artist region boundaries & standalone Biped fallback (`ut2004_port/ut99.rs`)**: Parsing `ut_ps2_male.PSK` (499v, 47b, H=265.8) and `ut_ps2_fem_soldier.PSK` (513v, 51b, H=250.0) provides artist-authored region boundaries for standalone UE1 `LodMesh` characters without a PS2 counterpart (`UPak.u :: marine`, custom mods): `Head >= 0.87 H`, `Spine2 0.74..0.87 H`, `Spine1 0.64..0.74 H`, `Pelvis 0.51..0.64 H` (`|lat| <= 0.10 H`), and arms outside `|lat| >= 0.122 H` below the armpit with hands at `z >= 0.41 H` (plus a connected-tip pass for forward-pointing fingertips in `Wave[0]` and a topological arm-to-leg edge barrier preventing arm-to-leg/hip triangles). `load_ut99_source` also natively loads PS2 `.PSK` + `.PSA` files with case-insensitive Linux `.psa`/`.utx` discovery (`Soldierskins.utx`) and 31-slot UT99-to-UT2004 sequence aliasing (`UT99SoldierSB` & `UT99PS2MaleSB`: both 100 sequences, `0.00 UU` idle floor delta, `4.4%` of height `Idle_Rifle` right-hand delta, `328 UU/s` planted run speed / `112 UU/s` slide residual `PASS`, and `6/6 PASS` live retail-3369 soak).
  - **Symmetric `Vehicle_Driving` IK without wrist droop (`ut2004_port/{motion,port}.rs`)**: Starting `synthesize_vehicle_driving` from symmetric bind pose (`None` instead of twisted `Idle_Rifle`), computing `seat_fwd_hint` from the midpoint of both stock feet `0.5 * (lfoot + rfoot) - pelvis` (instead of `rfoot` alone, which skewed the forward axis ~22° right and pushed the right hand across the chest), keeping neutral wrist orientation along forearms (`preserve_end_orient = false` for hands while keeping feet level on pedals), and giving hunched rigs (`head_fwd > sh_fwd + 4 UU`, e.g. UT3 Krall) lower seated knees (`foot_drop = -0.50 * leg_len`) and forward/below-jaw steering targets removed downward wrist droop and snout/hand overlap on the 6x3 compiled-`.u` contact sheet across UC2 Lauren, U2 MarineLight, and UT3 Krall.
- **UT2004 port follow-ups: seated pose, Boss rig transfer, roster matrix (`ut2004_port/{motion,ut99}.rs`, `scripts/verify_ut2004_sandbox_matrix.py`) (2026-12-10)**:
  - The synthesized `Vehicle_Driving` pose used a fixed pedal target (`0.62 L` forward, `0.50 L` down), which put feet ~35% of height away from stock `MercMaleD`: the `vehicles` check FAILed on every IK-synthesized port (PS2/PC UT99, UC2, Unreal II, UT3), including the 2026-12-09 commits. Using the height-scaled stock seated foot as the IK target and the stock knee as the bend direction brings all of them to WARN (7-10% mean joint delta); only UT3 Krall still FAILs (hands pushed ahead of the snout on purpose).
  - `transfer_boss_via_ut3_rig` set `character.mesh.skeleton` but not `character.skeleton`, so the written `.psa` had one `root` bone and the compiled Boss stood frozen. Set `character.skeleton` + `sync_mesh_skeleton()` like the other transfer paths.
  - PC Boss vs UT3 `XanMk1` is nearly front/back symmetric in coarse shape, so the yaw fit picked 249 deg (Boss faced backwards, arms swapped). Every PC BotPack mesh fits PS2 space at 72-73 deg (Soldier, SGirl, Commando, FCommando) and the UT3 rig faces the same way as PS2 (left hand +X, toes +Z in glTF), so the search is limited to 90 deg around 72 deg; Boss now fits at 68 deg and faces forward.
  - `verify_ut2004_sandbox_matrix.py --ut99-roster` adds PC SGirl, Commando, FCommando and Boss (probe holds up to 16 targets); 2026-12-10 run: `10/10 PASS` live retail-3369 soak. Still open: `weapons` FAIL (right hand 15-24% of height off stock `Idle_Rifle`) on U2 MarineLight, UT3 Krall, SGirl and FCommando.
- **UT99 Boss via the UT3 Xan Mk I rig (`port-ut2004 --from ut3 --head`, `games/ut2004.rs`) (2026-12-10)**:
  - Owner review: the PC `BotPack.u :: Boss` transfer onto the PS2 `ut_ps2_male` skeleton (UT3 XanMk1 weights mapped bone-by-bone, Horn fit at ~4.3% of height) was "an absolute mess". Removed that path (`transfer_boss_via_ut3_rig`). PC Boss UVs do not match the UT3 MasterMesh (median nearest-UV distance 0.022) and no PC vertex frame matches its bind pose (best median 2% of height, frame 364), so vertex-level weight copying from the PC mesh is not exact.
  - Working route: port the owner's hand-rigged UT3 `SK_CH_XanMk1_MasterMesh` (445 verts, 52 bones, `CH_UT.upk` from "UT99 Robots for UT3" v1.1) through the UT3 adapter with `CH_AnimHuman.upk`. It keeps every UT3 weight, appends the 16 UT2004 alias bones, and maps 45 core slots from 313 UT3 sequences. Side-by-side renders (UT3 sequence vs compiled UT2004 slot: idle, four runs, crouch, jump up/land, swim, IK seat) match pose for pose.
  - Texturing: the MasterMesh's single material is a placeholder (UT3 composites skins at runtime). The real parts are `SK_CH_XanMk1_Torso` (375 verts, `MBody01` texture) and `SK_CH_XanMk1_Head` (70 verts, `MHead01` texture), which add up to the 445-vert MasterMesh with the same skeleton. Owner review of a body-texture-only head: "change it so he's textured correctly". `port-ut2004 --from ut3` now takes `--head` (`load_ut3_source_with_head`, reusing `merge_head_closure_into_body`), so Torso + Head give `BodySkin` + `FaceSkin` and the visor/face matches the UT3 renders.
  - A one-material mesh wrote a `.upl` record without `FaceSkin`, and the live soak failed with `face=False`. `games/ut2004.rs` now reuses the body skin as `FaceSkin` when there is only one slot.
- **Weapon grip alignment (`ut2004_port/{motion,port}.rs::align_weapon_hold`) (2026-12-10)**:
  - PS2 UT99 female (SGirl, FCommando), Unreal II MarineLight, UT3 Krall and the UT3 Xan Mk I Boss failed `weapons` (right hand 13-24% of height away from stock `Idle_Rifle`); renders showed hands on hips or hanging instead of a rifle grip.
  - When `weapons` FAILs, the port now re-grips the six weapon-stance clips (`Idle_Rifle`, `Idle_Biggun`, `Rifle_Aimed`, `Biggun_Aimed`, `Rifle_Burst`, `Biggun_Burst`, where stock has them): at frame 0 each hand's offset to the stock grip is measured relative to the shoulder and scaled by arm length, then added every frame with two-bone arm IK (elbow plane and hand orientation kept). A first try with pelvis-relative, height-scaled targets over-reached (FCommando's arm stuck straight out, Boss's hands at head height). Result: no `weapons` FAIL left (WARN 6-12% on SGirl, FCommando, Krall, UC2 Lauren), `11/11 PASS` live soak.
- **Hunched-rig seated grip (`motion.rs::synthesize_vehicle_driving`) (2026-12-10)**: UT3 Krall failed `vehicles` (hands 22-23% of height off stock) because hunched rigs pushed hands ahead of the snout plus 0.88-0.96 arm length. Hunched rigs now use the stock wheel grip (pelvis-relative, same mapping as the feet) pushed forward only enough to clear the head by 6 uu. Krall hands 9-11%, `vehicles` WARN 8.0%; matrix has zero FAILs, `11/11 PASS` live soak.
- **`--keep-source-grip` for the Xan Mk I Boss (2026-12-10)**: owner review of old vs new grip preferred Xan's own UT3 rifle hold. UT3 `b_*ShoulderPad` bones hang off `b_*Clav`, not the upper arm, so the grip IK lifts the arm while the pad mesh stays put and the shoulders look shrugged and squashed. `port-ut2004 --keep-source-grip` (`PortOptions::align_weapon_hold = false`) skips the re-grip; the Boss recipe and matrix case use it. Krall's small pads don't show the problem.
- **Missing stock core slots filled (`port.rs::fill_core_slots`) (2026-12-10)**: portcheck's timing item listed missing core anims on every port (UT99: TurnL/R, Rifle/Biggun Aimed+Burst, Crouch_Aimed/Burst, WallDodge*, DoubleJump*, Weapon_Switch, Hit*; UT3: Crouch_Aimed/Burst + Hit*). The port now fills each from the character's own nearest clip (`CORE_SLOT_FILLS`: UT99 TurnLg, Cockgun, GutHit/HeadHit/LeftHit/RightHit, Flip, Dodge*; UT3 crouch_idle_ready_rif; UC2 Aim_Straight_Rif, Dbl_Jump_*_Up_Rif, Hitreaction); aim poses hold frame 0. UT3 has no hit reactions, so Hit* is a synthesized 0.4 s upper-spine flinch (`motion.rs::synthesize_hit_flinch`, labelled in port notes). Left open: UC2 Lauren has no swim clips.
- **Footstep notifies need `#exec ANIM NOTIFY` AFTER `ANIM DIGEST` (2026-12-10)**: placed between `ANIM IMPORT` and `ANIM DIGEST`, `#exec ANIM NOTIFY ANIM=.. SEQ=.. TIME=0..1 FUNCTION=PlayFootStepLeft` compiles without error but stores nothing (digest rebuilds the sequences). After DIGEST it works (same as the UT3 pack's `build_ut3_packages.py`); the built .u then carries `PlayFootStepLeft/Right`. `games/ut2004.rs::character_files` now writes every IR notify that way, and `detect_footstep_notifies` returns seconds like every IR notify (was 0..1). Pinned portcheck: timing PASS on 10 of 11 (only UC2 Lauren: no swim clips).
- **Stock timing parity (`port.rs` step 5f, `motion.rs::{planted_foot_speed,retime_sequence}`) (2026-12-10)**: locomotion loops (Run/Walk/Crouch F/B/L/R) are retimed so planted-foot speed equals the matched stock clip's (same 32-sample lower-foot median as portcheck), and gameplay one-shots (Weapon_Switch, *_Burst, Jump_Takeoff/Land, Dodge*, DoubleJump*, WallDodge*, TurnL/R, Hit*) to stock length; poses per frame are unchanged. Frame counts are normalized to what the PSA writer emits first, and the writer's `ceil(t*rate)` now has a 1e-3 tolerance (retimed last keys landed a hair past a whole frame and added a frame). With portcheck pinned to each port's own stock baseline: 0 sliding loops and 0 off-length one-shots on all 11; left: UC2 Lauren has no swim clips.
- **portcheck reference choice**: unpinned, portcheck picks the "closest" stock body by bone names, gender and height, which can land on an odd set (UT99 SGirl -> XanRobots.XanM02, Soldier -> Bot.BotA), and stock sets disagree on lengths (Crouch_Burst 0.15 s vs 0.53 s). portcheck now takes an optional `[reference]` table (`Pkg.Mesh`/`Pkg` -> stock `Pkg.Mesh`) to measure against the same stock character the port was built on.
- **Weapon hold = stock, frame by frame (`motion.rs::align_weapon_hold`, rewritten 2026-12-10)**: the earlier frame-0 offset grip still left portcheck's weapons item at FAIL (gun hand 13-22% of height off, support hand 9-42%), because portcheck samples every hold clip (Idle/Aimed/Burst for Rifle and Biggun, plus Crouch_Aimed) at t=0 and t=0.5. The pass now runs on all eight hold clips whenever a stock clip exists: per frame, the matching stock frame gives the gun hand relative to the pelvis and the support hand relative to the gun hand, scaled by Idle_Rest body height, reached with arm IK whose pole points at the stock elbow (without that, UC2 Lauren and FCommando kept splayed source elbows). Pinned portcheck: gun hand 2-4%, support hand 4% on all ports (REVIEW, since gun direction on non-Biped rigs needs renders); Xan Boss keeps his source grip by owner choice (`--keep-source-grip`, FAIL by design).
- **Seat height and player sex (2026-12-10, found in portcheck's Blender sheets)**: every synthesized or source `Vehicle_Driving` floated well above the stock seat (UT99, UT3, U2, UC2), because the pelvis-relative `vehicles` check can't see absolute height and the synth only lowered the root by at most 10 UU. `motion.rs::seat_pelvis_height` now moves each port's seated clip so the pelvis sits at stock's seated height above the floor (height-scaled), for synthesized and source seats alike; renders now sit on the seat. Separately, the generic `.upl` writer only marked `Sex=Female` when a name contained "Female", so UT99 SGirl/FCommando and UC1 "Fem" were male (wrong voices/stock baseline). `verify::guess_female` is now shared by the stock-archetype pick and the `.upl` patch (adds "fcommando").
- **portcheck render showed white parts**: its Blender sheets only textured slots 0/1 (BodySkin/FaceSkin), so multi-skin UT99 meshes and the U2 head rendered white though they are textured in game. Fixed in ut2004-port-check (unset slots use the mesh's own material).
- **Team skins, four colours from each game's own art (`ut2004_port/team.rs`) (2026-12-11)**: UT2004 `SpeciesType.SetTeamSkin` swaps only `Skins[0]` to `<BodySkin>_<team>` and, with `TeamFace=1`, `Skins[1]` to `<FaceSkin>_<team>`. UT99 ships `<skin>T_0..3` and Unreal II `_Red/_Blue/_Green/_Gold` (used as is). UT3 (`_VRed_`/`_VBlue_`) and UT2004/UC1 (`_0`/`_1`) ship only red and blue: measured on UT99's `Blkt1T_0..3` and `cmdo4t_0..3`, green and gold are the red painting with only the hue changed (same S and V; blue alone is repainted, e.g. Blkt1 blue V 0.27 vs 0.19), so green/gold = red hue-rotated inside the red-vs-blue region; vs UT99's real green/gold that gives 5-10/255 mean error (deriving from blue: 10-24). UC2 bakes `TeamSkinShader.psh` with its `TeamInfo.uc` colours (red 200,0,0; blue 0,0,200; green 0,255,0; gold 255,255,0). UT99 Commando's team parts are slots 3/4 (`cmdo3t_*`, `cmdo4t_*`), so team slots are moved to skins 0/1. Steam Linux keeps UT99 skin packages mixed-case (`Soldierskins.utx`, `commandoskins.utx`): the sandbox matrix had silently ported Soldier and Commando without their skin package.
- **Swim from stock onto another skeleton (`motion.rs::retarget_stock_clip`) (2026-12-11)**: UC2 has no swim clips. Copying stock's segment directions per frame gives 0-0.36 deg off stock. UC2's `nf_b_spine01` hangs off `nf_b_top`, not `nf_b_hips`, so the spine must take the pelvis's orientation change itself (else the chest keeps standing roll and the head tucks); spine bones turn about their own origins, so the pelvis-to-head direction needs ~8 passes to converge.
- **Release packs vs Unrealizer ports (`scripts/release_lineup.py`, `docs/ut2004-port-lineup.md`) (2026-12-11)**: 9 pairs, measured items: ports better 24, release 7, same 23. Release packs still have the better seat pose (Vehicle_Driving 2.8-5.1% of height vs ports 6.9-8.0%).
- **Seat pose to stock, frame by frame (`motion.rs::align_vehicle_seat`) (2026-12-11)**: ports sat 6.9-8.1% of height off stock in `Vehicle_Driving` (knees worst) because the IK synth only ran when the core `vehicles` check FAILed (WARN kept the old pose), hands used a generic wheel heuristic, and the knee was only a bend direction. `align_vehicle_seat` now runs on every seated clip: stock frame count and rate, targets = stock joints minus stock pelvis times `subj_h/stock_h` (Idle_Rest heights, same as `portcheck`), per leg a 21-step search between "thigh at stock knee" and "foot on stock foot" for the lowest knee+foot error, hands on stock's grip with the elbow pole at stock's elbow (hunched rigs pushed only to clear the snout). Digitigrade legs (Krall: `LegUpper > Leg > LegCannon > Foot`) aim the thigh at stock's knee and solve knee+hock two-bone IK to the foot (knees 14% -> 6%). Result: 0.3-2.5% on 8 ports, Krall 5.4%; every port beats its release pack (2.8-12.3%); lineup ports better 26 / release 1 / same 27; retail soak 11/11.
- **Footing to stock, phase-free (`motion.rs::match_stock_floor_track`, port step 5e2) (2026-12-11)**: `portcheck` ground compares each idle/walk/run/turn clip's lowest skinned point (0.2th percentile vertex, stride 3, 16 even samples) and its mean against the pinned stock clip. Matching stock's lowest point frame by frame at the same clip fraction fixed ground but broke the core `foot_slide` check on U2 (RunF planted speed 321 -> 83 UU/s): stock and port cycles are not in phase, so the planted frames moved. The phase-free version keeps the clip's own bob: per keyframe `dz = rmin + k*(lo - smin) - lo` with `k = (rmean - rmin)/(smean - smin)` clamped 0..3, applied to the root before timing (step 5f) so planted-foot speed sees the final footing. Ground at most 1.9 UU on all ports (packs 2.2-8.8) (Xan RunF 6.9 -> 1.9), U2 foot_slide back to 321 UU/s. Ports use stock species sounds (no `.uax` of their own); `release_lineup.py` now ranks same-status items by the measured gap and marks port sound as stock.
- **Xan Boss on the stock grip (2026-12-11)**: owner picked "the closer to stock 1%" over Xan's own UT3 rifle hold (`--keep-source-grip`, chosen 2026-12-10 because the shoulder pads ride up). Weapon hold 0-1% of height (was 23%/30%; pack 15%/22%). Lineup: ports better 38, release 0, same 16; matrix has zero FAIL lines; soak 11/11.
- **Ports had no gameplay attach tags (2026-12-11)**: UT2004 attaches the third-person gun with `AttachToBone(ThirdPersonActor, 'righthand')` (`xPawn.GetWeaponBoneFor`), places headshots from `GetBoneCoords(HeadBone='head')` and blood/gibs/speed trails on `spine`, `lthigh`... Our ports emitted none (only UC2's `bip01 l hand`), so `AttachToBone` failed and the gun fell back to the root. Live probe on stock pawns: each tag's frame equals a Biped bone exactly (`righthand`=Bone_weapon, `head`=Bip01 Head, `spine`=bip01 Spine, `lthigh`/`rthigh`=L/R **Calf**, `lfarm`/`rfarm`=Forearm, `lfoot`/`rfoot`=Foot, `lshoulder`/`rshoulder`=**Clavicle**). Fix: `motion.rs::add_stock_sockets` adds `ut_<tag>` leaf bones with stock's frame at Idle_Rifle frame 0 and emits `ATTACHNAME` (righthand with stock's `YAW=128 PITCH=64 ROLL=64`). 11/11 ports now attach all 12 tags; gun frame 0.0 degrees from stock.
- **Live bone readout trap (2026-12-11)**: `GetBoneCoords` right after `PlayAnim`+`FreezeAnimAt` in the same tick returns the stale skeleton (stock MercMaleD read a one-foot-raised pose). Hold the pawn (`SetPhysics(PHYS_None)`, `bPhysicsAnimUpdate=false`, `bDoTorsoTwist=false`, `SetCollision(false,false,false)` so it doesn't block the next spawn) and read a timer tick later. `ucc make` also skips a package whose `.u` exists: delete the probe `.u` before rebuilding.
- **Between-key error (2026-12-11)**: weapon residuals were ~1e-7 at clip start but 2-4% mid-clip because the solved clip kept the source frame count while stock's sample fell between keys. Output stock's frame count and rate on stock-matched clips.
- **Compiled read-back (`verify.rs::compare_compiled_to_ir`) (2026-12-11)**: `ucc` `ANIM IMPORT COMPRESS=1` + `ANIM DIGEST USERAWINFO` moves a joint at most 0.07-0.22 UU and 0.09-0.38 degrees vs the written PSA (worst on long clips). That is the floor for any port.
- **Seat whole-body (2026-12-11)**: tilting the pelvis (search 12 deg pitch, 6 roll; spine held) before the leg solve cuts seat error where leg proportions differ: Marine 0.9 to 0.2%, Lauren UT99 1.7 to 0.8%, Blake 2.5 to 1.8%.
- **Port voices (`ut2004_port/voice.rs`, `port-ut2004 --voice <spec.json>`, `scripts/port_voice_spec.py`) (2026-12-11)**: a voice spec lists sounds (WAV or `package`+`object`), the `xVoicePack` defaultproperties (`@Name` = a spec sound) and effort sounds per `ESoundType`. The port gets `<Pkg>Voice`, `<Pkg>SoundGroup` (extends the species' stock group, Rand-switch `GetSound`/`GetHitSound`/`GetDeathSound` overrides so unlisted efforts stay stock) and `<Pkg>Species` (extends the port's stock species), sounds imported into the port's own `.u` under a group named for the role. Every clip is levelled to the median active RMS (50 ms windows above -50 dBFS, `portcheck`'s measure) of stock clips in its role, measured from the install each run, with a 3 ms look-ahead limiter at -0.3 dBFS.
  - The `.upl` key is `Voice="Pkg.Class"` (parsed into `PlayerRecord.VoiceClassName`). `VoiceClass=` is silently ignored and the port falls back to the species voice.
  - A class that names a stock sound (`Sound'NewDeath.FemaleMerc.fm_death02'`) needs `#exec OBJ LOAD FILE=NewDeath.uax` in that class, or `ucc make` stops with "Can't find Sound".
  - `SpeciesType.LoadResources` gives the voice class to the PRI only; a probe pawn with no PRI has none, so read `rec.VoiceClassName` and `DynamicLoadObject` it to check it loads.
  - Pack classes reuse one sound in two roles (UT99 Boss death also its drown). File it under the stronger role (voice > death > pain > jump > dodge > land > gasp > drown > body) so its level target and `portcheck` role are right.
  - A failed port leaves its source folder in the sandbox `EditPackages`, so the next port's `ucc make` fails on the old error. Fix the first failure before reading later ones.
  - U2's voice packs have no acknowledgements (`AckSound` empty in the U2 pack too); that is faithful, not a gap.

## Port effects and ragdolls in the live client (2026-12-11)

- Character effect code (UC2 `UC2MotionEffects`, `UC2ColdBreath`, `UC2RaidenBodyFX`, UT3 `UT3CharFXController`) only spawns where the game draws. A `ucc server` soak never shows it; use the OldUnreal 3374 Linux client (`~/Games/ut2004-3374/System/ut2004-bin`) on Xvfb.
- `ut2004-bin` finds its folders and writes `UT2004.log`, `UT2004.ini` and `cdkey` next to the real path of the binary, so a sandbox of symlinks to the install writes into the install. Copy `System/` (51 MB without `.u`) and link the rest.
- Karma ragdolls: `KarmaData/*.ka` is XML. Each `<ASSET id>` names its bones as `<MODEL id="bone" geometry="shape">`; `<GEOMETRY>` ids are shapes and can be shared (UC2 `armLower`), so they are not bones.
- A ragdoll whose bones the mesh lacks closes retail UT2004 on death: `Assertion failed: inst->KPhysRootIndex != INDEX_NONE` in `KSkeletal.cpp` (UC2 skeleton with stock `Male2`), or `((McdModelID)body->model)->mData` in `KDynStep.cpp` one tick later (UT3 skeleton with `Bot2`). The log first says "Not All Physics Parts Have Graphics Bones (skeleton 'X')".
- `SPECIES_Merc.GetRagSkelName` only returns the female skeleton for mesh names with "Gitty"/"Ophelia" (and `SpeciesType` for "Female"); a port mesh named `<Pkg>Mesh` gets `Male2` even when female. Set `Ragdoll=` in the record.
- UC2's team art for Raiden is `<stem>_Team_Diffuse`, not `<stem>_Team` (Necris).
- UT99 `TournamentPlayer.FootStepping` plays one of `Footstep1-3` (`BotPack.FemaleSounds.(All).stone02/04/05` for every class) at random on any floor, radius 1000; the UT99 pack did not carry it over.
- UT3 `UT3FootstepCadence` clears `SoundFootsteps[]` and plays steps itself from the run rhythm; `SoundFootsteps[0]=None` on a UT3 pawn is by design.
- Raiden's lightning shell (`K_Male.Raiden_FX`, `bAnimByOwner`) pulses on 0.5-1.5 s and off 1.5-2.5 s; check with `Actor.LastRenderTime`, not a single screenshot.
- UT2004 keeps about 4 Karma ragdolls; a fifth death drops the oldest to a plain dying pose (`Physics != PHYS_KarmaRagdoll`). Test ragdolls one death at a time.
- `.ka` joints and shapes are in engine bone space. ActorX `.psk` files are Y-mirrored against it (ucc's import mirrors them back): mirror the psk bones (`S R S`, `S = diag(1,-1,1)`; positions `(x,-y,z)`) before comparing or fitting. Checked: UC2 `RagDolls.ka` `Anubis` against the Raiden port's mirrored bones matches every `POS2` and `PRIMARY_AXIS2 = rel * PRIMARY_AXIS1` within 0.1 degrees (orthogonal axes within 5); unmirrored, every off-axis offset has the wrong sign.
- UE3 `PhysicsAsset` (cooked UT3): `BodySetup` / `ConstraintSetup` are object arrays of `RB_BodySetup` (`BoneName`, `AggGeom` with `SphereElems` / `SphylElems` / `BoxElems`, each `TM` + `Radius` / `Length` / `X,Y,Z`) and `RB_ConstraintSetup` (`ConstraintBone1` = child, `ConstraintBone2` = parent, `Pos1/2`, `PriAxis1/2`, `SecAxis1/2`, `bSwingLimited`, `bTwistLimited`, `Swing1/2LimitAngle`, `TwistLimitAngle` in degrees; defaults left out: axes X/Y, limits 45). Shapes are in Unreal units; `Pos1/2` already x0.02 (Karma units at scale 1). Each `TM` row in the tagged struct is stored W first (W, X, Y, Z): read straight, a Krall leg capsule sits at the bone origin with a garbage axis; rotated, it lies along the bone 14.25 UU out. (`static_mesh.rs::box_hull` reads `KBoxElem.TM` straight and may have the same problem.)
- UT3 Krall's PhysicsAsset has 32 bodies, 11 of them `b_cloth_*` flaps (boxes, 90-degree swing); every UT3 animation leaves those bones still because UT3 moved them with physics.
- UC1's own `Human.ka` (Xbox disc) differs from UT2004's: `Female`/`Female2` at scale 0.0096 (15 parts, no ponytail), `Male`/`Male2` at 0.0086.
- Unreal II ragdolls: a `GemRagdoll` object (`SolidCount`, `JointCount`) in e.g. `Meshes/Characters/Player/PlayerRagdoll.gem`; data = solids x 128 B then joints x 160 B. Solid words: 0 type (0 none, 1 box, 4 capsule), 1 flags, 2 id (1-based), 3-5 position, 6-9 rotation (x,y,z,w), 10-12 scale, 13 mass (relative: 100 pelvis, 90 / 75 torso, 25 / 20 / 16.7 leg), 14-16 half sizes (capsule: x and y radius, half length along local Z). Joint words: 0 type (3 hinge), 1 flags, 2 id, 3-5 position and 6-9 rotation in the child (hinge axis = rotated X), 10-12 scale, 13 / 14 low / high limit in degrees (relative to the bind pose), 15-16 FLT_MAX, 27 child id, 28 parent id. No names in the file, and ids start anywhere (1, 145): subtract the first solid's id. Every U2 ragdoll (player, 5 Merc, 3 Skaarj: 66 or 75 solids) is one biped template, so each solid's role comes from the joint tree alone: root -> pelvis -> spine; spine's children spine1, L thigh, R thigh, then any tail; spine1 -> spine2 -> neck; neck's children head, L clavicle, R clavicle; head's first child its nub, then any ponytail; clavicle -> upperarm -> forearm -> hand (fingers); thigh -> calf -> foot -> toe0. Skaarj add a tail (5 solids) and a ponytail. Matching by index breaks on Skaarj. Golem bone-local `(x,y,z)` is `(x,-z,y)` in the port's `.psk` and `(x,z,y)` in engine space. Read with the right-hand rule in engine space, the knee's 11.5-degree rest bend falls inside its 0-90 limit. Marines (`MarineLight*Body.gem`) have no `Ragdoll` in U2; their skeleton is the player's (`PlayerGame.gem`) bone for bone (head offset 9.49 vs 7.50).
- A UT2004 ragdoll whose physics bones have a non-physics bone between them (U2: pelvis -> `Spine` -> spine1 -> `Spine2` -> neck) folds over on death: the head ends 17 UU from the pelvis instead of 33, lying along the legs, the same with hinges or cones and with or without self-collision. Keeping the in-between bones as `dynamics_only` bodies with their own joints fixes it (32.6 of 32.9). Stock `Male2` keeps every spine bone as a part for the same reason.
- Unreal II bone axes are not one fixed permutation per game: the U2 pack re-bases bones per animation set, so Skaarj knees bent backwards with the Marine's map. Map each bone separately, `L_b = T_b^T * M * G_b` (`G_b` the Golem world bind frame from the ragdoll's skeleton `GemBoneHierarchy`, `T_b` the port's engine-space world frame, `M` the best signed permutation Golem world -> engine world found from bone directions); a mirror (`det < 0`) negates the part TM's Y row and keeps the limits, otherwise hinge limits become `(-high, -low)`. Check: turn each knee and elbow hinge to the middle of its limits and compare the foot / hand motion against stock `Male2` fitted to the same mesh (`scripts/check_ragdoll_bends.py`; symmetric limits have no wrong way). Marine, Hawk and Skaarj match stock.
- Unreal II body variants name their own head: the body `GemBlueprint` (e.g. `MarineLight_HawkDefault`) has `AttachBlueprint` (import ref -> `zMarineLightHeadDefaultHawk`), `AttachNode` `Merc Head`, `AttachAxes` `zxy`, `OriginScale`, `OriginTranslateY`. The head file's first blueprint is the wrong head for most variants; helmet variants point into `*Helm.gem`.
- U2's own ragdolls: separate files for Player, MercFemLight/Medium, MercJapHeavy/Light/Medium; embedded in `SkaarjHeavy/Light/Medium.gem`; none for Marines, MercFemHeavy or story characters. `Biped/*AnimsRagdoll.gem` hold scripts, not ragdolls. Neban's skeleton (`NeBan *` bones, coat flaps) fits none of them nor any stock ragdoll.
- U2XMP's A (blue) and B (red) class meshes share one UV layout: `<Cls>B_<Part>_Red` and `<Cls>A_<Part>_Blue` are each other's team skins.

## Bots playing the U2 ports (2026-12-11)

- A skeletizing death (`DamageType.bSkeletize`, e.g. link gun kills) runs `xPawn.PlayDying` -> `LinkMesh(SkeletonMesh)` (the species' stock skeleton, from `SpeciesType.Setup`), then `BodyEffect.Destroyed` -> `PlayDyingAnimation` ragdolls that skeleton with `RagdollOverride`. A port's own ragdoll names bones the stock skeleton lacks: `Not All Physics Parts Have Graphics Bones` then `Assertion failed: inst->KPhysRootIndex != INDEX_NONE` (`KSkeletal.cpp`). The probe's `DamTypeShockBeam` deaths never hit it; a bot match did. Ports now set `P.SkeletonMesh = None` in the species `Setup` when `RagdollOverride` is their own (`voice.rs`); with no skeleton mesh the death keeps the body and only overlays the material.
- `xPawn` plays a directional jump set on every jump: `Jump{F,B,L,R}_{Takeoff,Mid,Land}` (stock `HumanMaleA` has all 12). A port without them logs `PlayAnim: Sequence 'JumpF_Mid' not found` and freezes mid-air. `port-ut2004` now retargets every stock clip the port still lacks after its own clips and stand-ins (taunts, gestures, idles too; not `Vehicle*`, which step 5d seats). portcheck lists the 12 as core.
- A U2XMP class mesh uses stock Biped bone names, so the record leaves `Ragdoll=` empty and gets the species default (`Male2`); its deaths ragdoll fine.
- `scripts/verify_ut2004_fx_client.py --bots ROUNDS` runs a team match of bots as the ports (local player spectates) and photographs each one; `--death <DamageType>` picks the probe's kill type.
- Unreal II Golem meshes reached the IR wound the other way from UE2 meshes (the loader's Y/Z swap is a mirror). Blender, the photo renderer (`cull_mode: None`) and the OldUnreal 3374 GL client draw both sides, so every check passed; retail UT2004 (D3D, Steam/Proton) culls back faces and drew 30 of 36 U2 ports inside out. The Golem port adapter now reverses each triangle. Measure winding by the signed enclosed volume in corner order against a stock mesh (stock about -0.14 of the bounding box; flipped U2 ports +0.05 to +0.10); the U2 pack's own meshes and U2XMP match stock. portcheck's `faces` item does this. The Steam `UT2004.exe` hangs under plain wine without the Steam client, so the D3D client cannot run offscreen here.

## Unreal II ports moving like stock (2026-12-11)

Owner playtest of the U2 pack: "stiff, waddling, some facing sideways". Four causes, all in how Unreal II clips fill UT2004 slots:

- Unreal II dodge and wall-dodge clips are 2-frame held poses (U2 blends poses in code). In UT2004 they play as a freeze. Measure: limb sweep (box each pose joint sweeps relative to the pelvis, summed, over reach) under a quarter of stock's where stock's is over 1.5.
- U2 locomotion loops are authored for other ground speeds: matching stock's foot speed retimed `RunB` 2.2-8x, `WalkF` 2.3x, `WalkL/R` 0.6x, and one-shots were squeezed (`Jump_Takeoff` 3.3x, `Weapon_Switch` 2x). Past about 1.5x a loop reads as a waddle.
- U2 strafe clips turn the whole trunk 40-65 degrees (U2 twists the chest toward the aim in code; UT2004 does not), so a strafing port runs sideways-on.
- Heavy armour (`MercHeavy *` bones) and Skaarj (`Skaarj *` bones) got no facing turn and no `Bip01` rename: the rename only knew the `Merc ` prefix, and the idle-based quarter-turn snap fails on a bladed idle stance. They moved sideways and had no `Bip01 Spine` for the fire channel.

Fixes in `ut2004_port`:

- Facing comes from the forward run first (`solve_facing_yaw_from_gait`): the planted foot of `RunF` slides straight back, whatever the stance. The idle snap is the fallback.
- `rename_golem_merc_to_bip01` takes the prefix from the root bone's own name.
- For `SourceGame::Unreal2` and `Ue2Generic` (U2XMP), a source clip that cannot fit its UT2004 slot (`motion::unfit_for_stock_slot`: held pose, trunk turned over 35 degrees, stride needing under 0.67x or over 1.5x speed, timed one-shot under half or over twice stock's length) is set aside and stock's clip is retargeted onto the skeleton instead; if stock cannot be retargeted the source clip stays. The port report lists each swap and why.
- A stock loop moved onto a short-legged body (heavy armour) still needs 1.6-3.4x speed to keep its feet planted. Its retime is the full `k` up to 1.25x, then `sqrt(k)`, capped at 1.5x (and the mirror below 1): past a quarter, half the gap goes to step rate and half to foot slide. portcheck's `timing` item reports the slide; that is the trade, not a bug.
- `load_port_source` labelled every non-UC1 UE2 package (U2XMP is v126 licensee 0) as `SourceGame::Uc1`; it now says `Ue2Generic`, which is what the clip test keys on.

Measuring facing (hard-won):

- Knee line and hip-origin facing are both unreliable. Stock UT2004's left hip sits 26 degrees ahead of its right in every clip, so compare a clip's trunk yaw with the same skeleton's own `RunF`, never with zero or with another skeleton.
- A perspective three-quarter shot makes a straight row look turned. Film facing from far away with a narrow lens (1500 UU, about 24 degrees) from the front, the side and above.

Test tooling:

- `scripts/verify_ut2004_fx_client.py --lineup ANIMS.txt --names A,B,...` stands stock Natron and Sphinx beside the named ports in open air on `CTF-FaceClassic`, loops each listed animation on all of them (2.4 s each, name on screen), three passes (front, side, top-down), and films it to `lineup.mp4`. The local player is a spectator (a pawn falls or gets shot). The client log is block-buffered, so the probe quits the game itself when done.
- `--bots N --record SECONDS` films a bot match, holding the camera on each bot.

## Unreal II ports in real movement (2026-12-12, in progress)

Clip checks on standing pawns passed while the game looked wrong. A live
test (`verify_ut2004_fx_client.py --walk`) spawns stock Natron beside the
ports as real pawns (AIController, PHYS_Walking, treadmill) and logs bone
sockets every frame. What it showed on build 4:

- Neban (`NeBan *` bones) and Aida (`Aida2` root) keep no `Bip01`,
  `Bip01 Head`, `Bip01 Spine1/2` names, so xPawn's `SetTwistLook` and head
  turn do nothing: the upper body never twists or aims (stiff).
- Heavy armour and Skaarj (renamed to Bip01) twist the right way but bend
  the wrong way for aim pitch (look up leans the shoulders down): their
  spine bones' local axes differ from the stock biped's, and UT2004 turns
  those bones in bone-local space.
- Neban's hips and shoulders sit about 90 degrees off stock in every move;
  its source has no forward run, so the gait facing solve never runs and the
  idle snap rounds to no turn.
- Heavy armour's body runs turned 60-75 degrees from stock in RunF/RunL/RunR.
- The "unfit clip" rule swapped most Unreal II run, walk and crouch clips
  for stock UT2004 clips; the owner wants Unreal II's own motion 1:1.
- Unreal II picks walk/run clips by speed from `WalkingAnims[i].MinSpeed`
  (`AnimationControllerBase.GetWalkingAnimType`, U2.u) and plays them
  through the Golem agent (`MeshAgent*` natives); slot names in GlmLib.dll:
  SlotRunFrwd=RunFrwd, SlotRunBack=RunBack_Fr, SlotRunLeft/Rght=RunLeft/Rght_Fr,
  SlotWalkFrwd=WalkFrwd_Fr, SlotCrouchMove=DuckWalk_Fr, SlotTurn=Turn_Fr,
  SlotAimUp/Dn=AimUp_Fr/AimDn_Fr.

## Movie mode: Matinee and camera paths (2026-12-11)

- UE2 `SceneManager.Actions` is an object array of `ActionMoveCamera` / `ActionPause`. Action i's path runs from action i-1's `IntPoint` to its own; Bezier control points are `prev + prev.StartControlPoint` and `point + EndControlPoint` (defaults (800,800,0) / (-800,-800,0)), with action i's `PathStyle`. `bConstantPathVelocity` makes `Duration = length / PathVelocity`. Scene time advances by `dt * GameSpeed * SceneSpeed`.
- Sub actions run Waiting -> Running -> Ending -> Expired from `Delay` for `Duration`; a range `Min` of 0 means "start from the current value". `SubActionFade` drives the screen flash, `SubActionCameraShake` adds a random offset each frame.
- Stock UT2004 flybys (CTF-Face3 `flyby`, 26 actions, 116 s; DM-Inferno `flyby`, 45 actions, 77.6 s) have no `SubActionOrientation` at all: the authored `InterpolationPoint` rotations are the aim. Defaulting to orientation None leaves the camera staring one way for the whole flyby; default to Interpolate.
- Rotator pitch is stored wrapped (65536 per turn): 351 degrees means looking 9 degrees down. Normalise to -180..180 before clamping, or the camera reads as looking straight up.
- UE1 has no Matinee. `SpecialEvent` state `PlayerPath` sets `PHYS_Interpolating`, `PhysRate = 1`, `PhysAlpha = 0` and targets the `InterpolationPoint` with `Position == 0` and the event's tag; points link by `Position` +-1, and the last links back to 0. `RateModifier`, `FovModifier`, `GameSpeedModifier`, `bSkipNextPath`, `bEndOfPath` live on each point (`InterpolationPoint.uc`); the motion itself is native. Unrealizer takes each leg as `1 / RateModifier` seconds (rate lerped across the leg) on a Catmull-Rom curve; the Unreal Wiki says the real curve is pulled towards the points without touching them, so timing and shape are close, not exact. `CityIntro.unr` tag `Path`: 64 points, about 95 s, ending on the UT logo.
- Photo mode's CPU post (bloom 200 ms, tonemap 90 ms, DoF 87 ms per 1080p frame) was the movie bottleneck, not the GPU; row-parallel box blur, bloom and tonemap took the cinematic look from 2.2 to 5.2 frames a second with identical output.

## Movie mode: acting, weapons, sound (2026-12-11)

- **UE2 character meshes are drawn at `MeshScale`, not raw size.** UT2004 `.ukx`
  skeletal meshes are about 220-240 units tall raw; the `ULodMesh` `MeshScale`
  (0.36 for JuggMaleA, 0.44 for MercFemaleA) brings them to about 86-97 units,
  matching a pawn's 44-unit collision half-height (player starts sit 47 units above
  the floor). Stand-alone views and exports keep raw size; anything placed in a map
  (movies, scenes) must apply it. Unrealizer keeps it in `Skin::game_scale`.
- **`*_3rd` weapon meshes are built to the raw character size**: held on the raw
  character they look right; give them the character's scale, not their own.
- **`righthand` is an attach alias.** UT2004 characters have no bone named
  `righthand`; the weapon bone is `Bone_weapon` (child of `Bip01 R Hand`). Its X
  axis runs down the forearm, so a `*_3rd` mesh needs a quarter-turn pitch
  (rotation about Y by +90°) to lie in the grip with the barrel forward.
- **`Gesture_Taunt02` turns the character around** (a back-to-camera taunt); use
  `gesture_cheer` for a victory beat that faces the camera.
- `Weapons.ukx` holds `Minigun_3rd` (muzzle bone "Bone Flash"), `ShockRifle_3rd`,
  `LinkGun_3rd`, `RocketLauncher_3rd`, `Flak_3rd`, `AssaultRifle_3rd`,
  `Sniper_3rd`. Fire sounds are in `Sounds/WeaponSounds.uax` (`BMiniGunFire`,
  `BShockRifleFire`, `BLinkGunFire`, `BRocketLauncherFire`, `BFlakCannonFire`,
  `BAssaultRifleFire`, `BSniperRifleFire`); footsteps are `PlayerSounds.uax`
  `BFootstepRock1-6`. Each stock map's music is `Music/KR-<MapName>.ogg`.
- UT2004 GroundSpeed is 440 u/s; walking and crouching move at 40% of it.
- Duel staging in multi-level maps: a straight clear line between two player
  starts can still cross a pit, so check the floor only along the stretch each
  fighter actually walks.

## Loose 1995-97 dev models: `.3d` + `.mac` + PCX skins (2026-12-11)

- Epic's 1995-96 model folders name the pair `DATAnn.3D` / `ANIVnn.3D` (also `DATA_WOM` / `ANIV_WOM`, `DATA_DRG`); the bytes are the usual `_d.3d` / `_a.3d` layout. Frames carry 4-16 bytes of padding after `vertex_count * 4`.
- The import script next to them (`.mac`, same words as later `#exec` lines) holds everything else: `MESH IMPORT MESH= ANIVFILE= DATAFILE=`, `MESH ORIGIN X Y Z YAW PITCH ROLL` (256 per turn), `MESH SEQUENCE SEQ= STARTFRAME= NUMFRAMES=`, `MESHMAP NEW MESHMAP= MESH=` (the meshmap name differs from the mesh: `PWoman` / `Woman`), `MESHMAP SCALE`, `TEXTURE IMPORT NAME= FILE= PALETTE= FLAGS=` and `MESHMAP SETTEXTURE NUM= TEXTURE=`. `NUM` is the polygon's texture byte in the data file (Woman uses 5 and 8). Paths are DOS (`\UNREAL\MODELS\X.PCX`); only the file name matters, matched without case.
- Skins are 8-bit RLE PCX with the 256-colour palette in the last 769 bytes (`0x0C` marker). `PALETTE=Other` borrows that skin's palette; `FLAGS=2` is masked (index 0 see-through).
- Placement is `RotOrigin * ((raw - MeshOrigin) * MeshScale)` on the raw packed integers, the same as a compiled package. Checked: `Marine_d.3d` with UPak's own `#exec` lines (`Z=-5 YAW=200`, scale 0.28 / 0.28 / 0.57) lands on the `UPak.u` `marine` LodMesh (bounds within 0.05, same signed volume). `read_vertex_mesh` positions are the integers over (8, 8, 4) and its triangles are wound the other way from the package reader's.
- `YAW=64` is the rule for Epic's own models from 1995 through retail; a placed mesh faces +X. The viewer's front is +Y (where UE2 rigged characters face), so scripted loose models are turned a quarter for display only; exports stay in engine space like package exports.
- Three May 1997 alpha `_a.3d` files (`queen`, `pupae`, `heart`, plus props) write `vertex_count * 3` as the frame size but store 4 bytes per vertex.
- Source gaps, not reader bugs: `GUN1.PCX`, `tap_d.3D` and a `Fireball1` texture import are missing from the sample set; `QUAD.MAC` names an animation file for a different mesh (440-byte frames, 137 vertices); `flag2` / `flag3` are truncated.

## Pre-release UE1 meshes: `v35` and `v45` (2026-12-11)

Mesh-bearing pre-release UE1 packages (v35-v55):

| Version | Mesh packages | Status |
|---|---|---|
| `v35` | `UnrealI.u` (257 Mesh), `Engine.u` (19) | new layout below; all read |
| `v42` | `UnrealI.u` (322), one smaller package (1) | already read: retail `UMesh` layout |
| `v45` | `UnrealI.u` (329) | read after the state-frame fix below |
| `Unrealfile` | `Unreal.ucx`, `*.unr`, `Unreal.gfx` | not a `0x9E2A83C1` package; read since the section below |

- **`UObject` state frame (`v < 47`)**: `UObject` serialization reads the
  `FStateFrame` when `(Flags & RF_HasStack)` is set or the package version is below 47, and below `v51` it is
  `OldClass` (compact), `iOldNode` (`i32`, only if `OldClass != 0`), `v<52` extra class
  (compact), `ProbeMask` (`u64`). Unrealizer applied this only below `v45`, so every `v45`
  export (meshes and textures alike) misparsed. `skip_state_frame` now uses the legacy
  frame for `v < 47`; `v45` `UnrealI.u` went from 0 textures / 0 meshes to 329 meshes,
  882 PNGs, 417 sounds in one `batch`.
- **`v35` `UMesh` (gated `v < 42`; no `v36..41` mesh samples exist)**: after
  `UPrimitive` (`FBox` + 16-byte `FPlane` at `v <= 40`) come the older per-object databases
  inlined as plain compact-count `TArray`s, no lazy skip offsets:
  `Verts` (`u32` packed X11/Y11/Z10, `FrameVerts * AnimFrames`), `Tris` (16 bytes:
  `u16 iVertex[3], u8 Type, u8 Color, u8 Tex[3][2], u8 TextureNum, u8 Flags`),
  `AnimSeqs` (`FName, u16 StartFrame, u16 NumFrames, u16 StartNotify, u16 NumNotifys, f32 Rate`),
  `Connects` (8 bytes), a per-frame `FBox` array (`AnimFrames` x 25, replaces the
  retail bounding box/sphere pair and `BoundingBoxes`/`BoundingSpheres`), `VertLinks` (`i32`),
  `Textures` (object refs, 16 slots), `Notifys` (`f32 Time, FName Function`), then the retail
  scalars (`FrameVerts, AnimFrames, AndFlags, OrFlags, Scale, Origin, RotOrigin, CurPoly, CurVertex`).
  `Type` follows the older mesh-triangle flag values (2 transparent, 3 masked); `Type 8` is the `.3d`
  weapon placeholder triangle and is dropped.
- **Skins**: `GetTexture(TextureNum, Owner)` uses the actor's `Skin` for slot 0 and
  `Textures[TextureNum]` otherwise. Some `v35` meshes leave the used slot empty and relied on
  the class `Skin` (Chameleon, Manta, Tentacle; Warlord/Pupae second slot), so those render
  untextured from the mesh alone. All 259 `v35` textures decode.
- **Name collisions**: `v35` packages give a Class, Mesh, Palette and Texture the same name
  (`Krall`, `BigMan1`). `Package::texture_by_name` now prefers an export whose class ends in
  `Texture`, so mesh skins resolve to the texture, not the palette or class.

## Early UE3 skeletal meshes (package v180..=183, licensee 0) (2026-12-11)

Layouts below were worked out from sample bytes of five skeletal meshes stamped v180..=183 (two of them attachment meshes).

- Package tables are UE2-shaped (still routed as `Ue2` via `is_early_ue3_proto()`), but objects serialize UE3-style: `TArray`/`FString` counts, `FName` (`NAME_INDEX` = `INT`, no number) and `UObject*` are all plain int32. No `NetIndex` before the property list (that is v322).
- `FPropertyTag` is still the UE2 packed form (info byte: type bits 0-3, size class 4-6, array/bool bit 7; struct name for structs; packed array index). Payloads follow UE3 rules: `ArrayProperty` = int32 count + items; structs are tagged except `Vector`/`Rotator`/`Color` (binary). `props::read_tag` maps the UE2 tag onto `PropTag`, so the UE3 material/anim readers work unchanged.
- The only version gate in the skeletal mesh body is `< 180` (an extra `URB_BodySetup*` after `Bounds`). Native tail: `Bounds` (7 floats), `Materials`, `Origin`, `RotOrigin`, `RefSkeleton` (`FMeshBone` with the full 32-byte `VJointPos`, i.e. `< 224`; non-root W flip like later UE3), `SkeletalDepth`, `LODModels`.
- `FStaticLODModel`: `Sections` (9 x u16, `TotalWedges` not serialized, + `TArray<u16>`), `FRawIndexBuffer` (`TArray<u16>` + u32 Size), `SoftVertices` (40 B), `RigidVertices` (33 B), `ShadowIndices`, `ActiveBoneIndices`, `ShadowTriangleDoubleSided`, `Edges` (16 B), then `TLazyArray` (int32 seek + array) `Influences` (8 B), `Wedges` (10 B), `Faces` (8 B: 3 wedges + material), `Points`. Geometry is built from the raw arrays (float weights, global bones).
- `RotOrigin` is still applied like UE2: the ActorX bodies carry `yaw -16384, roll 16384` and lie on their back without it, so it goes into `legacy_placement`. The head and jetpack attachment meshes store `RotOrigin = 0`, so they render in their raw orientation.
- `UTexture2D`: tags, `SourceArt` `TLazyArray<BYTE>`, then `SizeX`, `SizeY`, `Format` (int32 `EPixelFormat`, same ordinals as later UE3 for A8R8G8B8/G8/DXT1/3/5), `NumMips`, per mip `TLazyArray<BYTE>` + `SizeX` + `SizeY`.
- `UAnimSequence`: tags (`SequenceName`, `SequenceLength`, `NumFrames`, `RateScale`), then `TLazyArray<FRawAnimSequenceTrack>` (`PosKeys`, `RotKeys`, `KeyTimes` in seconds); no compressed stream. One sample AnimSet animates 3 finger bones the mesh lacks, so early-UE3 AnimSets are accepted when the root track matches.
- Result: all 5 meshes convert/render with textures; the two animated sets carry 84 and 160 animations; the other meshes ship no AnimSet.

## Viewer facing, posed stills and loose PSK (2026-12-11)

- **UE1 package vertex meshes face +X** once `RotOrigin` is baked (the `lod_mesh` reader does this), like scripted loose models. The viewer's front is +Y, so the viewer turns them a quarter for display only (`loaders::turn_vertex_mesh`); exports stay in engine space. Checked on pre-release `v35` `UnrealI.u` (Krall, Female, Male, Nali, Queen, Skaarjw, Slith, Warlord, BigMan, Cow) and `UPak.u` `marine`: all face the camera now.
- **UE1 skeletal meshes keep no placement** (`ue1/mesh.rs` skips `RotOrigin`), so early Unreal II-era skeletal meshes open showing their backs. Not changed: `legacy_placement` feeds the UT2004 port path.
- **Coda (UDK demo game) cast**: `MarekFull`, `GenFull`, `LouFull`, `VivianFull` are stored lying down (`b_Hips` bind rotation differs from stock UT3 by a quarter turn; `RotOrigin` is yaw only, `Origin.z = -56.5`). Every animation keys `b_Hips` absolutely, so any move stands them up. The other "cast" names (Conor, Brezerker, Boomer, Klipsch, Regal, Silhouette, SteelTear) are swords and axes, and `Mule_M` is a horse.
- **`render --anim` framed the reference pose**, so a posed body far from it (Coda) rendered as an empty frame. `photo::apply_pose` now bakes the pose into the still's mesh (`Scene::bake_pose`), so framing, floor and shadows follow the posed body.
- **Loose `.psk` files** were offered by the viewer's file dialog and browser but had no loader (`bad package tag`). `assets::psk::load_psk_character` (mesh + the same-named `.psa`) now serves both `convert` and the viewer; a lone `.psa` opens its `.psk` or says which file it needs. No textures: a `.psk` names materials only.

## 1997 alpha "Unrealfile" container: file versions 23 to 30 (2026-12-11)

The May to September 1997 alpha builds save every package (`Unreal.ucx`, `Unreal.gfx`,
`Unreal.tab`, `*.unr`, `*.utx`) in the pre-`0x9E2A83C1` "Unrealfile" container. The layout was worked out from the sample bytes (file versions 23, 25, 27 and 30). Reader: `package/unrealfile.rs` (container, hooked into `Package::parse`) and
`assets/ue1/unrealfile.rs` (`Mesh`, `Texture`).

**Container** (little-endian, no compact indices):

| Part | Layout |
|---|---|
| Summary | `char Tag[32]` = `"Unrealfile\x1A"` NUL-padded, `i32 Version`, `i32 NumObjects`, `i32 NumNames`, `u32 NamesOffset`, `u32 ObjectsOffset`, `u32 NumDependencies`, then that many NUL-terminated file names (always 0 in the samples) |
| Name entry | NUL-terminated string (max 32), `u32 Flags` |
| Object entry | `u16 Name`, `u16 Package` (**version >= 25 only**: the object's package, e.g. `UnGame`), `u16 Class`, `u32 Flags`, `u32 HeaderOffset`; if `HeaderOffset != 0`: `u32 CRC` (0 from v25), `u32 DataOffset`, `u32 HeaderSize`, `u32 DataSize`; if the class is `Class`: 14 more bytes (`u32 ParentClass`, `u16 PackageName`, `u32 ClassFlags`, `u32 ResThisHeaderSize`) |

- A name reference is a `u16` (0 = None, else index + 1). An object reference is a `u32`
  (0 = null, else index + 1) into the one object table.
- There is no separate import table: an entry with `HeaderOffset == 0` is an import, found by
  name and class in an already loaded file. Only the latest-layout `UnRender.ucx`, `UnRenTab.ucx` and
  `SBase.utx` have any; every other sample (maps included) carries its own copy of each class,
  mesh and texture it uses.
- The class is stored by name, not by reference.
- Every object is two byte ranges: a **header** (`SerializeHeader`: execution stack, then the
  class's scalar fields and object references) and **data** (`SerializeData`: the element array
  of a `UDatabase` class). They are not adjacent; a database's data usually sits just before
  its header. The object table is the last thing in the file and ends exactly at EOF in all 75
  samples.
- `Package` mapping: exports are the non-import objects in file order (`serial_offset` =
  header offset, `serial_size` = header + data size); each distinct class name becomes a
  synthetic `Class` import so `export_class_name` works; `header.tag` is `"Unre"`, generation
  UE1, `header.version` the file version. Object readers re-parse the table from the raw bytes
  (`Unrealfile::parse`) to get the header/data split.

**Object headers grew between builds without a reliable version bump** (a latest-layout `v25`
`SBase.utx` carries the `v27`/`v30` headers), so the readers pick the layout by header size and
read fields from the end of the header, where the order never changed:

| Layout | File version | `UDatabase` header | `Mesh` header | `Texture` header |
|---|---|---|---|---|
| Earliest alphas | 23 | 24: stack 16 (`u32 Link.Class`, `u32 Script`, `u64 ProbeMask`), `i32 Num`, `i32 Max` | 143 | 138 |
| Mid-1997 variant | 23 | 24 | 149 | 154 |
| Early `v25` | 25 | 26: 18-byte stack, `Num`, `Max` | 151 | 164 |
| Latest | 25, 27, 30 | 36: `Num`, `Max`, 8 zero, `ProbeMask`, `Num`, `Max`, 4 zero | 169 | 183 |

- **`Mesh` header tail** (86 bytes in the 143-byte header, else 92): eight object refs `Verts` (`MeshVerts`),
  `Tris` (`MeshTris`), `AnimSeqs` (`MeshAnimSeqs`), `Connects`, `Bounds`, `VertLinks`,
  `Textures` (`Array` of 16 refs), `Notifys`; then `i32 FrameVerts`, `i32 AnimFrames`,
  `u32 AndFlags`, `u32 OrFlags`, `FVector Scale`, `FVector Origin`, `FRotation RotOrigin`
  (**3 x `u16` in the 143-byte header, 3 x `i32` in all later ones**), `i32 CurPoly`, `i32 CurVertex`. Before the tail:
  the stack and `UPrimitive`'s `FBoundingBox` (`Min`, `Max`, `u8 IsValid`) plus a 16-byte sphere.
- **Database records** are the same in every build and the same as the arrays `v35`
  inlines: `MeshVerts` `u32` (X11/Y11/Z10), `MeshTris` 16 bytes, `MeshAnimSeqs` 14 bytes
  (`u16 Name, u16 StartFrame, u16 NumFrames, u16 StartNotify, u16 NumNotifys, f32 Rate`),
  `MeshVertConnects` 8, `Bounds` 25, `MeshAnimNotifys` 6 (`f32 Time, u16 Function`),
  `Palette` 4 (`R, G, B, RemapIndex`). The element count is `DataSize / record size`.
- **`Texture` header tail** (78 bytes): `u8 UBits, u8 VBits, i32 USize, i32 VSize,
  i32 ColorBytes` (0 in v23 and the early `v25` layout, 1 in the latest layout; always 8-bit indices), `u32 CameraCaps`,
  `FColor MipZero, MinColor, MaxColor`, `u32 MipOffset[12]`. The `Palette` ref is at byte 24
  (138-byte header, right after `Num, Max`), 40 (154), 42 (164) or 48 (183), after the four
  sub-texture refs (`BumpMap, DetailTexture, MacroTexture, AnimNext`) the later layouts added.
- **Mips share one data block.** `MipOffset[i]` is the byte offset of mip `i`
  (`max(USize >> i, 1) x max(VSize >> i, 1)`). v23 and the latest layout store the smallest mip first
  (mip 0 last); the early `v25` layout stores mip 0 first. v23 ends at 1x1 and marks unused slots `0xFFFFFFFF`;
  later builds always fill 12 slots, repeating 1x1.

**Skins**: `UMesh::GetTexture(Count, Owner)` returns the actor's `Skin` for slot 0 and
`Textures[Count]` otherwise, so creature skins sit in slot 1 and a few stray slot-0 triangles
(1 of 497 on Krall, 2 of 676 on the Skaarj) have no texture of their own.

**Results** (`tests/ue1_unrealfile.rs` reads every `Mesh` and `Texture` object of every
Unrealfile in the sample set; maps and texture packages carry their own copies, so the totals
count duplicates): all 75 files read, 1,964 meshes and 2,728 textures.

- Offscreen renders of all 24 creature/player meshes of the earliest-layout `Unreal.ucx` and all 34 of
  the latest are upright, intact and skinned, except `Queen` and `Turret` in the earliest and `Turret` in
  the latest, whose `Textures` slots are empty (the skin came from the actor class).
- In the earliest layout most characters are a single reference frame (`Male`, `Female`, `Merc`, `Nali`,
  `Cow`...); `Skaarj` (335 frames), `Krall` (428), `BigMan` (411), `Titan` (305), `Gasbag`,
  `Manta`, `Tentacle`, `Woman` and `Dragon` are animated. In the latest layout all are (`Female` 498).
- **Not read**: levels (`Level`/`Model` BSP objects; `convert <map>.unr` reports it and
  `batch` marks the map failed, while `--asset <Mesh>` works on a map), `Sound`, `Font`, scripts
  and class default properties (so class `Skin` fallbacks are not resolved), and the procedural
  `FireTexture`/`WaterTexture` objects of the latest layout. `.gfx` and `.tab` files open when named but
  are not picked up by folder walks (`.ucx` is).


## 1995 "Unreal Resource" container: the monster tech demo models (2026-12-11)

The Sept-Dec 1995 demos and editor betas save `.UNR` files that begin and end with the text
`Unreal Resource\0`. It is neither a `0x9E2A83C1` package nor the 1997 `Unrealfile` (that one
is header-first with length-prefixed names; this one is trailer-first with 16-byte names, so
the two share nothing but the idea). A later container revision (`RES_FILE_VERSION 9`,
tag `Unreal Resource\x1A`) is a wider descendant: same section markers and type numbers,
`DWORD` counts and a bigger trailer. Every 1995 file is version 1. Reader:
`assets/ue1/unreal_resource.rs`.

**What each 1995 build holds**:

| Build | File | Resources | Models | Rest |
|---|---|---|---|---|
| Monster tech demo (1995-09-27) | `UNREAL.UNR` | 102 | **Dragon, Woman, Gargoyle, Wizard** (+ mesh maps `RedDragon`, `PWoman`, `Gargoyle`, `JWizard`, 7 skins) | level `TestLev`, 10 classes (`Root`, `Camera`, `Pawn`, `Light`, `Player`, `Monster`, `Woman`, `Dragon`, `Gargoyle`, `Wizard`), 8 other textures |
| | `GRAPHICS.UNR` | 19 | none | `Default` palette, 9 textures (editor icons, 3 font sheets), 3 fonts, 5 lookup buffers |
| Editor pre-alpha (1995-11-23) | `UNREAL.UNR`, `BIGLEVEL.UNR` | 196 each | none | one level, 3 classes, 8 textures |
| | `GRAPHICS.UNR` | 21 | none | palette, 10 textures, 4 fonts |
| Dec 5 1995 demo | 4 level files | 150-378 | none | one level each, 3 classes, 20-29 textures |
| | graphics file | 21 | none | same as November's |

The November build ships `DRAGON.MAC`, `WOMAN.MAC`, `GARG.MAC`, `WIZARD.MAC`, but not the
`\UNREAL\MODELS\*.3D` and `.PCX` files they import, so the September demo is the only 1995
build with the creatures in it. Those macros match the September binary field for field
(origins, `YAW=64`, scales, texture slots), which is how the layout below was confirmed.

**Layout** (all little-endian; back to front):

- File: `"Unreal Resource\0"`, `[REFERENCED NAMES]` (`char[16]` + `u16` each),
  `[IMPORTED RESOURCES]`, `[EXPORTED RESOURCE DATA]` (blobs), `[EXPORTED RESOURCE HEADERS]`
  (type-specific headers, back to back in table order), `[EXPORTED RESOURCE TABLE]`,
  `[SUMMARY]` + 72-byte trailer.
- Trailer: `u16 version (1), resources, imports, names; u32 names_offset, imports_offset,
  headers_offset, table_offset; 32 zero bytes; "Unreal Resource\0"`.
- Table entry, 54 bytes: `char name[16]; u16 index; u8 type; u8 0xFF; 6 zero; u32 header_size;
  8 zero; u32 data_offset; u32 data_size; 8 zero`. Resources refer to each other by `index`.
- Type numbers follow the later revision's resource-type enum (5 Texture, 6 Font, 7 Palette, 10 Class, 14 Mesh,
  17 BspNodes, 20 Polys, 21 Model, 22 Level, 32 MeshMap ...); 15, gone in the later revision, is the
  integer vector list (next to `FVECTORS` = 16).
- **Texture**, 68-byte header: `u16 width, height`, rest unused here. Data is
  `width * height` palette indices; no mips and no palette of its own. All textures use the
  one `Default` palette in `GRAPHICS.UNR` (256 x `r, g, b, 0`; `PCX ... REMAP=ON` remapped
  skins to it at import), so the reader takes the palette from the file itself or from the
  `GRAPHICS.UNR` beside it, and falls back to greys.
- **Mesh**, 122-byte header: `u16 tris, max_tris, verts, max_verts, frames, max_frames, seqs,
  max_seqs (96)`; 8 zero; `i32 origin[3]`; `u16 pitch, yaw, roll`; `i16 bound[8]` (min xyz 0,
  max xyz 0, raw packed units); 64 unused (uninitialised in Wizard). Data:
  `max_tris` x 16-byte triangle (identical to the `.3d` polygon: `u16 v[3], u8 type, u8 color,
  u8 uv[3][2], u8 texture, u8 flags`), then `max_frames * max_verts` x `u32` packed
  X11/Y11/Z10, then one 16-byte bound per frame, then `max_seqs` x 40 bytes
  (`u16 number, start, frames, rate`, 32 unused). So a mesh is the `.3d` pair plus the import
  script baked in, and is read by rebuilding the pair in memory.
- **MeshMap**, 24-byte header: `u16 mesh index, u16 slots (16), u16 0xFFFF, u16 0,
  f32 scale[3], u32 0`; data `u16 texture index[16]` (`0xFFFF` empty). Scale and skins live
  here, origin and rotation in the mesh; placement is the usual
  `RotOrigin * ((raw - Origin) * Scale)`.
- Sequences have numbers, not names (the name table holds only `Untitled`): 1 = frames 0-15,
  2 = frames 16-31, which November's macros call `Walk` and `Fly`. They cover 32 of the
  Dragon's 135 frames, so the reader adds an `All` sequence over every frame.
- Triangle `type` 1 (flat, texture slot 0, `color` set: 42 on the Wizard, 6 on the Dragon)
  has no skin and renders plain; `color` on textured triangles is a modeller's group number,
  not a palette index.
- Type 3 is masked (claws, teeth, wing edges, hair). Measured over the skins: type 3
  triangles sample the background fill 7-34% of the time, type 0 about 3% or less. The fill is
  palette index 0 (black) on some skins and the palette's reserved bright-cyan run 240-245
  on others, so the reader clears both, only for type 3 triangles (they get their own
  material slot). Which index the 1995 renderer keyed on is not known; this is inferred.

Not read: the level (`Level`/`Model`/`BspNodes`/`Polys` ...), classes, fonts and buffers are
listed only.

## UE1-era rigged meshes face away; UT4 Damien's folder (2026-12-12)

- Rigged meshes in early Unreal II-era UE2 packages are stored
  facing -Y. Their `RotOrigin` is the stock yaw -16384 (Tosc: -15360), but the early reader keeps no placement,
  so the viewer showed all 17 characters from behind. The viewer now gives UE1 rigged meshes a half turn
  for display only (`from_character_turned`); exports and `legacy_placement` are unchanged.
- UT4's Damien mesh sits in a misspelled folder:
  `UnrealTournament/Content/EpicInternal/Teams/BlackLegion/Char_DamianPA/BL_DamienPA_SKELMESH.uasset`.

## UE2 package version 106 skeletal meshes: legacy mesh `Version` 1 (2026-12-12)

- **What**: five early UE2 characters were saved at package version 106 (licensee 0), before others were re-saved at 117. Their `ULodMesh.InternalVersion` is **1**; every UT2003+ mesh is 2 or more. The gates are on that mesh version, not on the package version. Layouts were worked out from sample bytes and checked byte for byte: all five mesh exports and all four `MeshAnimation` exports parse to their exact last byte.
- **Gates (`crates/unrealizer-core/src/assets/ue2/mesh.rs`)**, all `InternalVersion < 2`:
  1. `ULodMesh`: a dummy `TArray<FMeshTri>` (20 bytes each, empty here) sits between `Verts` and the texture list.
  2. `ULodMesh`: a `TArray<u16> CollapsePointThus` (one per point) sits between `RotOrigin` and `FaceLevel`.
  3. `USkeletalMesh`: after `TagCoords` come `TArray<FLODMeshSection>` smooth sections, the same for static sections (9 `u16` = 18 bytes each) and a `TArray<u16>` collapse remap. There are **no** `LODModels`, no `DefaultRefMesh` reference and no raw `TLazyArray`s.
  4. Geometry is the mesh's own data: `Points` (float `FVector`s), `ULodMesh.Wedges` (`u16` point + float UV, 10 bytes), `ULodMesh.Faces` (3 `u16` wedges + `u16` material, 8 bytes), in stored order, no mirror.
  5. Weights come from `MultiBlends` + `Weights`: entry `m` of `MultiBlends` lists the points with `m + 1` influences and where their run starts in `Weights` (`u16 BoneWeight`, `u16 BoneIndex`). Single-influence points weigh 1.0 whatever is stored; the rest weigh `BoneWeight / 65535`; a bone index outside the skeleton becomes bone 0 with weight 0; only the first 7 entries are used.
- **No new animation gate**: `UMeshAnimation` at v106 already read through the existing `FMeshAnimNotify` (`NotifyObject` from 112) and `FMeshAnimSeq` (`Bookmark` float from 115) gates. `AuthenticationKey` (120) and the collision tail (124/125) are absent, so the mesh ends right after the collapse remap.
- **Results**: two of the meshes are byte-identical (2561 render vertices, 1425 points, 2686 faces, 68 bones, 52 animations, 4 materials); the other three are near-copies (2036/2038/2038 vertices, 2502 faces, 68 bones, 40 animations, 6 materials). Every material resolves from `../Textures`. The four v117 packages produce the same glTF buffers and JSON as before the change.
- **Tests**: a v106 mesh integration test under `crates/unrealizer-core/tests/` (skips when the sample data is absent) and `assets::ue2::mesh::tests::unwinds_legacy_weights`.

## Early UE2 rigged meshes: where the skins and the pose really are (2026-12-12)

- **v83 licensee 763 textures keep a blank base mip.** A compressed skin has `Format` 6 (UE1 numbering, DXT3)
  with a full-size mip that is all zero bytes; the pixels are in `CompMips` (`bHasComp`, `CompFormat` 7 = DXT5).
  Other builds keep a 1x1 stub there. The reader now falls back to `CompMips` when every normal mip is a stub
  **or all zero** (`assets/texture.rs`). Before this, such skins decoded to transparent black.
- **A mesh may import its skin from the game's script package.** Placeholder bodies point every slot at one
  grey texture that is an import, not an export. `finish_ue1_skins` now also searches the packages the slot
  imports name when the class gives no skins.
- **Skins set only by the class script.** Some critters (v94 licensee 14) and early bodies have null texture
  slots in the mesh; the owning class's `ScriptText` sets them with `#exec MESHMAP SETTEXTURE NUM=` or in
  code (`Skins[0] = Texture'Name';`). `apply_script_skins` reads the script that imports the mesh
  (`#exec MESH MODELIMPORT MESH=`) and fills only the slots still empty. A later `SETTEXTURE` for the same
  `NUM` wins over an earlier one.
- **Loose `.psk` beside a `Classes` folder (v69 source trees).** The `MATT0000` record's `TextureIndex` is the
  mesh texture slot, not the material's position; two materials can share a slot. The skin for a slot is in
  the `.uc` that imports the model (`MODELIMPORT ... MODELFILE=models\X.psk`), as `SETTEXTURE NUM=` plus
  `TEXTURE IMPORT NAME= FILE=`; the image may sit in a `Models` or a `Textures` folder
  (`ue1::psk_script_skins`).
- **v94 licensee 14 `ecaSkin`: damaged parent links.** In 14 of the 48 bodies the best LOD has one to four bones
  whose parent index is `index + 1` (a loop with their own child), for example the pelvis under the spine.
  The stored inverse binds were made from that damaged tree, so they are no guide either. The lower LODs and
  sibling bodies hold the same bones in the same order with correct links: copying the link from a skin with
  identical bone names makes the bind match the stored inverse binds on all healthy bones and stops the
  animated body from flying apart (`eca.rs` `repair_parents`). The menu copies of those bodies have a single
  LOD; the repair takes the link from any skin in the package with the same bone list.
- **`ecaMesh` already faces front.** It keeps its placement (yaw), so the viewer's display half turn for
  UE1-era rigged meshes must skip it; with the turn every body showed its back.
- **A loose `.psk` from a Y-up tool lies on its back** (head along Y, toes along Z) until an import script
  turns it. The viewer stands such a model up for display only (`stand_up_turn`: head bone above the root,
  toes forward); export is untouched.
- **Truly unassigned slots (no texture to find):**
  - v83/763: one placeholder body has a material that asks for texture slot 9 of a five-slot mesh, and one
    armoured body has a null third slot (73 faces, flags 0x124) that its script never sets (`NUM=0`, `NUM=1`
    only).
  - v94/14: two bodies have a third section (25 and 248 triangles). The skin package holds exactly one body
    and two head textures per body, and the class package imports exactly those.
  - v117/25: a ragdoll test body is imported by a test class with no `SETTEXTURE`; the build's skin package
    holds three textures, none for it.
  - A placeholder body in v83/763 has no `MESH DEFAULTANIM` and no animation set of its own. The reader's
    fallback used to borrow the set with the most matching bone names (87 of 89), which threw its loose
    parts about; it now takes a set only when it drives every bone, so this body has no animations.

## Pre-release UE1 vertex meshes: skins, placement, playback (2026-12-12)

- **Empty texture slots**: the engine never left a triangle untextured. Retail `UMesh::GetTexture` returns `Textures(n)` when `n != 0` and it is set, else the owner's `Skin`, else `Textures(0)`; the earliest 1997 renderer drew a missing slot with the engine default texture. `fill_empty_slots` (`assets/ue1/lod_mesh.rs`) fills empty slots from slot 0, and for Unrealfile containers and package versions below 42 it also spreads the *only* skin of a mesh over its empty slots (early meshes put the skin in slot 1 and left stray one-triangle "weapon" polys on slot 0). A mesh with two or more skins and an empty slot 0 keeps those strays plain.
- **Class defaults carry no skin in these builds**: the binary default-actor block of an Unrealfile class holds only the editor sprite and the `Mesh` reference; a version-35 class's tagged list has `Mesh` but no `Skin`. Skins come from the mesh's own slots only.
- **A missing skin is usually missing from the build**: the class `TextBuffer` (Unrealfile) or script text (version 35) still holds the `#exec` lines, so the intended texture name is known. When no `Texture` object of that name exists in any package of the build and no PCX of that name sits in the source tree, the mesh stays plain. A version-35 mesh whose script has no `TEXTURE IMPORT`/`SETTEXTURE` line at all has 16 empty slots by design.
- **Frame 0 is a pose, not a rest stance**: several creatures look "on their side" at frame 0 because frame 0 is the first frame of an attack or death run (a crawler rearing to bite, a floater flattened). The mesh `RotOrigin` equals the script's `MESH ORIGIN ... YAW= ROLL=` line and matches retail; later sequences (`Crawl`, `Float`) stand normally. Check a movement sequence before touching placement.
- **Stale origin in the last Unrealfile build**: two meshes there were re-exported (hundreds of frames) while their script still declares only `All`/`Still` over one frame and an origin without the roll the next build adds (`Roll=-64`, `Y=-300`). The file is self-consistent, so that build drew them lying down too; nothing in the file gives the later values, so they are left as stored.
- **Rotation order**: `RotOrigin` applies roll, then pitch, then yaw (`YAW=64 ROLL=-64` sends X to +Y, Y to +Z, Z to +X).
- **Vertex-animation playback**: the viewer turns each `IrMorphSequence` into an animation (`MorphRun` in `unrealizer-viewer/src/anim.rs`): frames blend pairwise at the sequence rate (15 fps when the rate is 0), the last frame holds, and normals are rebuilt per weld group (vertices sharing a bind position). `render --anim <Seq> --time T` works for every vertex mesh.
- **Loose models, where the script lives**: a source tree keeps the `#exec` import lines in class-script text bundles in a `Classes` folder beside `Models` (a `.u` there is plain text when its first 256 bytes hold no NUL). `MACRO PLAY FILE=` in a `.mac` runs other scripts; a script made only of those lists them and names the meshes they import. A model no script imports pairs with `X.pcx`, or with the only PCX whose name starts with `X` (four letters or more); two candidates means no pairing.
- **Flat (type 1) triangles**: the 1997 source comments the type "draw it black and flat-shaded" yet the renderer ignores it. The modeller's note says the texture byte is a palette index, but that palette is not in the 1995 demo container, and in the 1996 gun models the byte just counts up per triangle. No colour can be read from the file, so flat triangles stay plain.
- **Cyan fill**: 1995 Unreal Resource skins fill the space between UV islands with palette indices 240..=245. Masked slots clear them; opaque slots now pad them with the nearest skin texel (`pad_fill`), which removes the cyan specks at island edges.
- **A data/anim pair that cannot load**: one pickup script imports a data file with 137 vertices and an anim file with 110 vertices per frame (and short of its own header by 80 bytes). The packaged mesh of the same name has 108 vertices: the anim file belongs to a newer model than the data file. The error is correct.

## UE3/UE4 character gaps: rest pose, instance parameters, level materials, morphs (2026-12-12)

- Early UE3 (package v180..=183) heads are separate meshes on the body's full skeleton with a
  zero `RotOrigin`; the engine attaches them to the body component, so they inherit the body's
  placement. A mesh with no tilt of its own takes the placement of the same-package mesh that
  has the identical bone list. A three-bone attachment in its own package (a backpack) has no
  such partner and no script in the tree says where it mounts; it is left as stored.
- A part skinned to a few bones of a full-body skeleton (head, boots) must be framed by its
  vertices: bone positions triple the bounds and the part ends up a dot in the frame. The viewer
  uses vertex-only bounds when the geometry spans less than half the vertices+bones extent.
- Some cooked UE3 characters store the reference pose lying on the back: the first skinned child
  of the root (hips) sits a quarter turn from where every animation puts it (333 of 333
  animations agree within 60 degrees of their mean; IK helper roots carry no skin and do not
  move). The loader turns such a bone by the nearest whole quarter turn when the mean animated
  start rotation is within 30 degrees of it and at least 75% of the animations start near the
  mean, then re-binds the vertices. Stock UT3 characters are untouched (their bind already
  matches their animations).
- UE3 `MaterialInstanceConstant` texture parameters may be one letter (`D`, `C`, `N`, `S`, `T`,
  `TM`, `SP`, `O`). Names alone cannot place them; the base `Material` can: walk each input
  (`DiffuseColor`, `Normal`, `OpacityMask`/`Opacity`) to the `TextureSampleParameter*`
  expressions it reaches and match the instance's parameter names against those. An input may
  reach several samples (`DiffuseColor` reaches the colour mask `C` before the skin `D`): prefer
  the sample whose texture is named for the channel, then the parameter named for it (`D`,
  `Diffuse`), then graph order.
- An opacity parameter nobody set keeps its default, the engine's `WireframeTexture`. Cooked
  packages carry their own copy of it (an export, not an import), so it must be recognised by
  name; used as an opacity map it erases the whole head.
- UT3 cinematic and decoration characters are ordinary packages (`CH_*_Cine`, `CH_MiningBot`,
  `LT_Deco`), not map-only. The cinematic female has no AnimSet in her own package; maps that
  use her carry one, and opening the mesh from such a map attaches its sequences.
- Uncooked UE4 `MorphTarget` (file version < 4.20 layout): tagged properties (`BaseSkelMesh`),
  the object GUID flag, two strip-flag bytes, `i32` LOD count, then per LOD
  `TArray<FMorphTargetDelta>` (position delta `FVector`, tangent-Z delta `FVector`, or 4 packed
  bytes before file version 348, `u32` render-vertex index) and `i32` base vertex count. Morph
  targets are separate exports of the mesh package, linked by `BaseSkelMesh`.
- Uncooked UE4 animations live anywhere under `Content`; the link is the `Skeleton` import.
  Scanning the first 256 KiB of each `.uasset` for the NUL-terminated class name `AnimSequence`
  and the skeleton's package path finds them without parsing (126 of them for one skeleton).
  Convert and render bake the first eight; `--anim` names others.
- Cooked UE4 cinematic meshes can name no material at all (import table: skeleton and physics
  asset only). The level holds them: `SkeletalMeshComponent.OverrideMaterials`, one entry per
  slot. For such a mesh the CLI searches the archive's `.umap` files (raw byte search for the
  mesh's `/Game/...` path first, then a parse of the matching level; levels over 512 MiB and
  anything past 2 GiB in total are skipped).
- A cooked package file can carry a suffix its object does not (`<Name>_2.uasset` holding the
  export `<Name>`, imported by others as `.../<Name>`). When a package path is missing, a file
  beside it named `<Name>_*` that holds an export called `<Name>` is the one.
- A UE4 base material with several emissive colour parameters ("Red Emissive Color", "Blue
  Emissive Color") picks one at run time through a mask; applying either as a constant glow
  paints the whole character. With more than one such parameter none is used.
- Texture names: `*_color_map_NNN` is a base colour, `*_Cavity` and `*AO` (no underscore) are
  occlusion; none of them may win the "first unnamed texture" diffuse guess.
- Layered UE4 materials (`MatLayerBlend_*` function calls blended by `*_MaterialMask01`
  channels) have no base-colour texture: their packages import only normal maps and masks, and
  the colours are constants inside the layer functions. Such slots export untextured; that is
  what the files hold.
- UE4 animations saved before file version 4.13 store one 2-byte curve id per `FloatCurves`
  entry after the tagged properties. When the curve structs themselves cannot be read the
  array must still report its length (first `i32` of the payload), or every cinematic
  sequence with facial curves fails with a wild element count further on.

## Unreal II ports: movement, stances & facing fixes (2026-12-12)

- Stock clips moved onto a body by the delta retarget took stock's change
  from its bladed standing pose (hips +26, shoulders +61 right of the run)
  and applied it on the body's own standing pose. Unreal II heavy armour and
  Skaarj stand bladed left, so every moved clip ran 70 degrees off. The
  standing pose is now turned to stock's facing first: the hips and every
  bone they hang from by the hip line's difference (Unreal II thighs hang
  from the root, not the pelvis), the rest by the shoulder line's.
- Facing for bodies with no forward run: eye bones sit in front of the head
  (`solve_facing_yaw_from_eyes`); agrees with the run on Kai, fixes Neban
  and Tosc (both stood a quarter turn sideways).
- Story bodies with their own bone prefix (`Aida2` over `Aida Pelvis`,
  `NeBan ROOT` over `NeBan Pelvis`) now become Bip01; a lone chest becomes
  `Bip01 Spine`, `HeadBase` becomes `Bip01 Head`. Live: Aida twists and
  aims exactly like Natron. `SetTwistLook` is native; the bone names are
  xPawn defaults plus hard-coded `Bip01 Spine1` (upper-body blend) and
  `bip01 Spine`/`Spine2` (de-res lifters).
- Aim-pitch on heavy/Skaarj only looked inverted in the shoulder-roll
  metric because they stand bladed the other way; the head moves the same
  way as stock's. Not a bug.
- Unreal II keeps its own source clips (`keep_own_clips = keep_source_clips || is_unreal2`), skipping the `0.6–1.65x` stride fallback and stock substitution so held/dodgy clips stay native while `"body turned"` strafes route to `twist_trunk_back` and `"stance turned"` idles route to `turn_whole_clip`. (For `--game ue2` with `--keep-source-clips` off, strides outside `0.6–1.65x` or turned stances still fall back to stock retargeting.)
- Tools: `verify_ut2004_fx_client.py --walk [--phases ..] [--windows]`
  (live movement beside stock, POSE log lines), `examples/pawn_facing.rs`
  (per-clip hip/shoulder facing of a built package), `UNREALIZER_DEBUG_TURN=1`
  (facing and turn debug from the port).

## Unreal II port: Blender audit gate, rifle stance, energy shaders (2026-12-12)

- **Blender audit** (`scripts/blender_u2_port_audit.py`, all ports via `scripts/u2_blender_audit_all.py`): original .gem and built UT2004 package side by side; rest pose fitted (similarity), per-vertex skin weights compared through nearest vertices, joint bend angles (independent of facing) compared frame by frame on every shared clip, and each key joint turned 40 deg in both rigs to compare the skin that follows. Bone names match on the word after the rig prefix (`Aida L Hand`, `MercHeavy L Hand`, `Bip01 L Hand`). Earlier reported Blender run on the first 28 ports passed within 0.05 mean weight delta and under 2 deg on shared own clips (MercJapMedium extras within 4 deg at the pelvis); full 36-port (`30` `.gem` + `6` U2XMP) verification now runs via `examples/u2_frame_audit.rs`, `scripts/u2_360_inspect.py`, and `scripts/verify_ut2004_fx_client.py --walk`. Spine/neck/head rotate overlaps under 1 are the head, which is a separate gem in the original.
- **Upper-body smoothing hurt Unreal II**: the automatic zero-phase smoothing softened every Unreal II clip (arms up to 37 deg off the original). Now opt-in only (`smooth_upper_body`).
- **Stock UT2004 rifle stance is side-on**: in Rifle_Burst/Idle_Rifle stock's shoulder line runs nearly along the gun (left shoulder ~10% of height ahead of the shoulder mid). Unreal II bodies stand 17-50 deg squarer (its engine turned the chest to the aim), so hands put where stock's are cross the arms over the chest. The port now turns the chest (spread over the spine, every frame) until the shoulder line matches stock's before placing the hands (`shoulder_yaw_deg`, `twist_trunk_back`).
- **`pawn_hands` axes**: X ahead, Y right, Z up (an earlier note had X lateral). In Blender after glTF import UT2004 pawns face -Y.
- **Unreal II energy fields**: `MattT.utx` shaders `<skin>OpacityFallback` blend the skin where its team mask (`<Skin-no-underscores>_Mask` or `<skin>Mask`) is white, with a panned `OpacityBase` gradient. The heavy Merc woman's helmet dome and front panel are such energy; drawn solid in UT2004 they were a purple blob. The port moves those triangles to a copy of the skin imported `DXT=5 ALPHA=1` (bAlphaTexture) at alpha 110 (alpha 50 with the colour at 0.72 since Golem round 8). Plain DXT5 imports do not alpha-blend, which is why other U2 skins (whose alpha is a spec/team mask) draw solid.
- **Unreal II 360° & 36-port frame-by-frame audit fixes (`u2_frame_audit`: `3,024` clips / `80,696` evaluated frames, `84/84` UT2004 slots across all `36` ports, 2026-12-12)**:
  - **Story rig bind-pose mismatch (`Aida`, `Hawkins`, `Isaak`, `Neban`)**: `ArmorAnims`/`MercFemAnims` store T-pose delta keys against `Merc*` bind frames. Applying them onto A-posed (`Hawkins`, `Isaak`), 1212-UU (`Aida`), or alien (`Neban`) skeletons twisted shoulders/arms into the chest and shrank `Neban`'s `LProbe01` bone. Keeping `anims = None` preserves each story character's native `.gem` clips and fills missing UT2004 slots via world-space stock retargeting.
  - **`RunL`/`RunR` `legs turned` short-circuit**: checking `hip_yaw_deg` before `trunk_yaw_deg` in `unfit_for_stock_slot` prevented `twist_trunk_back` from firing on `Skaarj`/`MarineHeavy` strafes when `keep_own_clips` was on; checking trunk yaw first (25° threshold) twists their chests straight forward.
  - **Female/story `Idle_Rest` turn**: comparing `stance turned` against straight-ahead (`run_f` trunk yaw) with a 45° cutoff keeps forward-facing female/Tosc idles straight instead of rotating them toward `MercFemaleA`'s +50° bladed idle stance.
  - **Crouch grounding & `DeathR` fill**: adding `Crouch*` to `STOCK_FOOTING_CLIPS` grounds floating/sunken crouches (`Aida`, `Neban`, `Tosc`), and running `fill_core_slots` after the stock-retarget pass fills `DeathR` for `Tosc` from its retargeted death clips.
  - **Story Biped normalization & `U2_SLOTS` filtering**: normalizing compact `Bip01 L/R <Part>` and `Dummy LFoot`/`Dummy RFoot` names (`Neban`) unlocks shared-bone delta retargeting (`retarget_stock_clip_delta`), preventing coat/leg folding; preferring standing idles (`IdleWait-IdleWait01`, `Listen02_Front`, `CommanderIdle01`, `ToscIdle01`), rejecting crouching/hurt/behind-arms substrings (`duck`, `crouch`, `sit`, `backarms`, `stance02`, `hurt`), and banning ambiguous substring matches on short directional tokens (`WalkL` vs `FastwalkLookBack01`) keeps `Hawkins`, `Kai`, `Neban`, and `Tosc` on standing poses; cross-filling `Specific_1`/`PThrust`/`AssSmack`/`ThroatCut` completes all 84/84 UT2004 slots on Skaarj/Tosc.
  - **Straight-armed humans, `Tosc` `WalkF` facing & `Kai` seated arms**: using `WalkF` when `RunF` is absent and guarding `solve_facing_yaw_from_eyes` against 180° opposition to `solve_facing_yaw_snap` fixes `Tosc`'s carapace eye-bone flip; routing upright straight-armed humans (`Hawkins`, `Isaak`, `Aida`) through world-space `retarget_stock_clip` avoids subtracting `MercMaleD`'s raised combat idle off hanging arms; clamping `align_vehicle_seat` hands below shoulders, keeping elbow poles downward (`pole[2] <= -4.0`), and extending short `ht` reaches (`< 0.65 * arm_len` -> `0.72 * arm_len`) fixes `Kai`'s short-torso/long-arm `Vehicle_Driving` grip.

## Cross-Game UT2004 Parity & Viewer Menu Ergonomics (2026-12-13)

- **UE3 `UAnimSet` translation policy (`ue3/anim.rs`, `bAnimRotationOnly`)**: UE3 `UAnimSet` stores `bAnimRotationOnly` (default `true`), `UseTranslationBoneNames`, and `ForceMeshTranslationBoneNames` (read via `PropertyTag`s in `parse_animations`, matching UEViewer). `apply_trans_policy` fills a track with the skeleton's bind translation if the bone is in `ForceMeshTranslationBoneNames` (any bone, root included), or if it is non-root, `bAnimRotationOnly` is `true`, and the bone is not in `UseTranslationBoneNames` (when `bAnimRotationOnly` is `false`, only the force list snaps). Without enforcing this policy, `UT3WeldingRobotSB` inherited foreign `b_Neck` translations across `83` frames (`bone_detach` anomaly in `u2_frame_audit`).
- **UC2 `*_Common` donor child-bone translation clamping (`ut2004_port/adapters.rs`)**: Foreign `*_Common` / `Rifle_Aimed` donor clips carry donor bone translation offsets on regular child bones (`lefthand` on `UC2SecurityBot1SB`, `spine1` on `UC2brockSB`). Locking non-root, non-pelvis, non-IK child tracks (with bind length `> 2.0`) back to bind translation when any frame shifts length by more than `2.0 UU` and `> 15%` eliminates `bone_detach` stretch without breaking pelvis or IK motion.
- **UC2 & UT99 quaternion continuity & coarse loops (`calibrate.rs`, `motion.rs`, `port.rs`)**:
  - Coarse 2–12 frame loops (e.g. UC2 `RightToe` / `sk_b_toes_L` push-offs stepping `> 100°` per key) smooth cleanly via 2x midpoint slerp/lerp upsampling (`upsample_coarse_loops`), which preserves exact clip duration (`2x num_frames`, `2x rate`, notifies stored in seconds stay valid) while cutting per-frame rotation jumps in half.
  - Looping sequences with single-frame uneven spikes/whips (such as `UT3 SwimF` `b_LeftArmRoll` or `UC2RaptorSB Idle_Rest` `b_hair_A_06`) heal via midpoint slerp followed by a sign-continuity re-pass; non-loop one-shots restrict whip healing to rebounding arcs (`span < 0.72 * (d_prev + d_next)`) so real fast swings stay crisp.
  - Near-collinear shoulder-to-wrist vectors in `hold_pole_side` precess rapidly around the singularity (`UT99SoldierSB Crouch_Aimed` `Bip01 L UpperArm`). Rate limiting activates only when `dot(cur, prev) < 0.85`: below `l = 0.05 * |axis|` the previous pole is reused, near-collinear flips (`l < 0.25 * |axis|`, `dot < 0`) hold `alpha = 0`, bent flips use `alpha = 0.15`, and non-bent/non-flip `dot < 0.85` blends clamp `l / (0.25 * max(|axis|, 1.0))` to `0..=0.35` (`0.15..=0.35` when clearly bent).
- **UT3 `Texture2DComposite` crowd & `<None>` material fallbacks (`ut2004_port/adapters.rs`)**: Cooked `UT3` crowd packs (`CH_Krall_Crowd`, `CH_TwinSould_Crowd`) and FaceFX materials (`MI_Bishop_FaceFx`) use `Texture2DComposite` stubs with 0 cooked mips; resolving neutral non-team (`!_vred/_vblue/_vgreen`) `T_CH_<Family>_M(Body|Head)<NN>_D01_*` textures restores all 7 missing crowd/cinematic character skins, with the `<None>` neckstump fallback prefix gated to `twinsoul`/`twinsould`/`rteam` characters (while a later last-resort fallback copies an already-loaded non-eye texture onto remaining `<None>` slots).
- **UT99 quadruped barrel retargeting (`ut2004_port/ut99.rs`, `TCowMesh`)**: Horizontal quadrupeds (`TCowMesh` — overall footprint `min >= 0.65H` and torso/belly band `0.24H..0.52H` with `band_max >= 0.60H`, `band_min >= 0.35H`, and `>= 12` central belly vertices) keep the barrel torso, flanks, head, and dorsal turret locked rigidly on `REG_CORE` while blending only lower hooves (`z < z0 + 0.19H`, `|lat| <= 0.30H`) to leg bones — eliminating diagonal belly polygon tearing without triggering on yaw-skewed standing humanoids. Note: full mesh height `h` includes `TCowMesh`'s dorsal rocket launcher (`band_x/h = 0.473`, `band_y/h = 0.802`).
- **egui 0.37 nested `CloseOnClickOutside` menus & `color_picker_color32` (`unrealizer-viewer`)**: Putting shading, backdrop, and model-lighting lists inline inside `View` pushed `View > UI Scale` off short/zoomed viewports (`#122`). Moving them into nested `ui.menu_button` submenus inside `ScrollArea::vertical().max_height(content_height - 48)` keeps every toggle and `UI Scale` reachable up to 250% on 720p. Replacing standalone `color_edit_button_srgb` popups inside submenus with an inline `Custom backdrop…` submenu hosting `color_picker_color32` prevents `CloseOnClickOutside` from treating color-picker clicks as outside clicks and lets drags defer disk writes until pointer release.

## Modern UE4/UE5 Readers (Phase 1, 2026-12-13)

- **UE 5.6+ IoStore AES-CTR (`archive/iostore.rs`, `archive/aes_key.rs`)**: `ENC_AES_CTR` (`encryption_method == 2`) stores `header_iv_count` (`EncryptionIVCount` at header offset `104..108`) IVs in `EncryptionIVs` immediately after the block table (`block_count` per-block IVs plus one directory-index IV when `FLAG_INDEXED` is set). When `flags & FLAG_ENCRYPTED != 0` and `encryption_method == ENC_NONE`, containers conservatively fall back to AES-ECB. IoStore v12 `EncryptedTocSections` (`flags & (ENCRYPTED | SIGNED | PATCH)` or CTR) remains explicitly `Unsupported`.
- **ACL stripped-keyframe & database-split clips (`assets/ue45/acl.rs`, `anim.rs`)**: In `compressed_tracks` `misc_packed`, bit `8` (`has_database`) and bit `10` (`has_stripped_keyframes`) widen `stripped_segment_header_t` to 20 bytes (`local_frames <= 32`) carrying sparse `tier0_mask` bitsets for temporal NLERP/LERP interpolation of stripped keyframes. `UAnimationCompressionLibraryDatabase` (`0xAC11_DB01`) holds medium/low-importance tier-1/tier-2 bulk chunks resolved via `decode_acl_tracks_with_db` / `read_anim_sequence_with_db_cache`.
- **Nanite-only UE5 `StaticMesh` (`assets/ue45/nanite.rs`)**: When cooked `LODResources` are stripped (`Nanite::FResources` present without fallback LODs), decoding walks `PageStreamingStates` (`num_root_pages` from `RootData`, remainder from `.ubulk` `StreamablePages`), builds a topological dependency order (`page_resolution_order` via `page_dependencies`), decodes leaf clusters (`edge_length < 0.0` and `!b_voxel`) using UE5.0–5.3 bitstreams/`FUVRange_Old` or UE5.4+ `LMHStreamReader`/`FUVRange`, and resolves intra-page and parent-page vertex refs. Hostile/corrupt containers are bounded by `NANITE_MAX_PAGES` (`65_536`), non-overlapping `(bulk_offset, bulk_size)` page slices per source buffer, `NANITE_MAX_TOTAL_CLUSTERS` (`262_144`), `NANITE_MAX_TOTAL_VERTICES` (`16_777_216`), and `NANITE_MAX_TOTAL_DEP_EDGES` (`4_194_304`).
- **Uncooked UE4/UE5 meshes (`assets/ue45/skeletal_mesh.rs`, `static_mesh.rs`, `bulk.rs`)**:
  - Uncooked skeletal meshes decode `FSoftVertex` / `SoftVertices` (`1 <= skel_ver < 12` pre-split editor sections and `skel_ver >= 12` `FSkeletalMeshModel` LODs via `read_skeletal_mesh_model_lod0` + `assemble_soft_lod`) with UE5.4+ `skip_class_serialization_control`.
  - Uncooked static meshes decode `SourceModels` (`FRawMesh` v0/v1 through UE4.21, inline `FMeshDescription` in UE4.22–4.27 with holed `TBitArray` slots, and UE5 `FStaticMeshDescriptionBulkData` stored in `FPackageTrailer` / `FCompressedBuffer` with deduplicated `FName` tables capped at `MAX_FNAME_CLONED_BYTES` = 64 MiB), falling back to cached editor `RenderData` when present.
- **Uncooked `FTextureSource`, `TextureCube`, and `Texture2DArray` (`assets/ue45/texture.rs`, `ir/texture.rs`)**: Supports UE5 editor `FTextureSource` inside `FEditorBulkData` / `FPackageTrailer` / `FCompressedBuffer` and `TSCF_UEDELTA`, PNG-compressed or raw uncompressed source pixel formats (`TSF_G16`, `RGBA16`, `RGBA16F`, `RGBA32F`, `BGRE8`, `RGBA8`, `BGRA8`, `G8`), and multi-layer `IrTexture` (`TextureKind::Tex2D`, `Cube`, `Array2D` preserving `mips` as layer 0 and storing all faces/slices in `layers`, capped at `MAX_COOKED_SLICES` = 2048).
- **Modern UE5 `USoundWave` (`assets/ue45/sound.rs`, `codecs/audio.rs`)**: Handles UE5 `EClassSerializationControlExtension`, `ESoundWaveFlag` (`SOUNDWAVE_COOKED_FLAG`, `SOUNDWAVE_HAS_OWNER_LOADING_BEHAVIOR_FLAG`), UE5.4+ `PlatformCuePoints`, `FStreamedAudioChunk` `CHUNK_HAS_SEEK_OFFSET` (`SeekOffsetInAudioFrames`) and `"SEEK"` seek-table stripping, and `FEditorBulkData` + `FPackageTrailer` payloads. `OGG`, `PCM`, `WAV`, and `ADPCM` decode/convert to WAV in pure Rust; `UEOPUS` (reframed to Ogg Opus) and `BINKA` transcode to WAV via external `ffmpeg`; `RADA` extracts as raw `.rada` container only (`to_wav` returns `ParseError::Unsupported`); proprietary UE5 `wFormatTag = 0xFFFF` Oodle Audio Wave returns `ParseError::Unsupported`.

## UE3/UDK External `.tfc` Discovery & `v868` Verification (2026-12-14)

- **Nested UE3/UDK `.tfc` lookup (`crates/unrealizer-core/src/assets/ue3/texture.rs`)**: Cooked UE3/UDK packages often live several folders beneath their `.tfc` texture caches (for example `Content/UT3/Characters/.../*.upk` referencing `CookedPC/Textures.tfc` or a sibling `CookedPCConsole` folder). `collect_tfc_dirs` searches `extra_tfc_dirs` first, resolves relative `source_dir` against the current working directory, and walks `source_dir` plus up to 5 parent directories (`MAX_TFC_ANCESTOR_DEPTH = 6`, nearest first), stopping at any filesystem/drive root or top-level broad root (`home`, `users`, `tmp`, `var`, `mnt`, `media`, `opt`, `usr`, `etc`, case-insensitive). After all direct ancestors, it checks a fixed case-insensitive list of sibling cooked folders in order (`CookedPC`, `CookedPCConsole`, `CookedPS3`, `CookedXenon`, `CookedPCServer`), resolving lazily only when a mip uses `BulkPayload::External`.
- **UDK 2015-02 `v868` verification**: Real UDK `v868` packages (`CH_LIAM_Cathode.upk`, `CH_IronGuard_Male.upk`, `WP_LinkGun.upk`, `A_Character_Footsteps.upk`) convert characters, weapons (`v806+` `FMultisizeIndexContainer`), textures, and `SoundNodeWave` `.ogg` audio cleanly, matching the refreshed `Title::Udk` catalog entry (`.upk`, `.udk`, `.umap`, `.u`).

## Classic Console Extras (`v0.3.28`, 2026-12-14)

- **Xbox XACT `.xwb`/`.xsb` audio banks (`assets/xact.rs`, `codecs/audio.rs`)**: Original Xbox Unreal Championship / UC2 audio ships in XACT WaveBanks (`WBND` v2 and v3, PCM and Xbox IMA ADPCM) paired with SoundBanks (`SDBK`) such as `Everything.xsb` that map cue names to wave indices. Xbox IMA ADPCM decodes 36-byte mono / 72-byte stereo blocks (4-byte predictor/index header + 64 output samples per channel, including the predictor) to 16-bit PCM WAV; `SDBK` cue resolution bounds candidate track-reference visits at `MAX_CUE_VISITS = 262_144`.
- **Dreamcast PVRT & `.DAT` maps (`codecs/texture/pvr.rs`, `assets/linear.rs`)**: UT99 Dreamcast `PVRT` textures include `YUV422` (twiddled `[U, Y0]` / `[V, Y1]` UYVY pairs decoded with full-range luma and PowerVR integer coefficients) and paletted `PAL4`/`PAL8` formats (an inline palette at the start of the PVRT payload followed by twiddled 4-bit/8-bit indices). Dreamcast linear `.DAT` maps recover placed actors alongside BSP geometry.
- **PS2 & UC1 `.lin` containers (`assets/linear.rs`, `convert/map.rs`, `export_texture.rs`)**: UT99 PS2 `.lin` packages recover inline `P8` mip data directly through the palette decoder, resolving package tables and palettes from sibling `common.lin` when needed; UC1 Xbox `.lin` maps recover placed `StaticMeshActor` transforms alongside BSP geometry.
- **UC2 Xbox `XPR1` textures, static meshes, and `.xpr`-external anims (`assets/ue2/xpr.rs`, `static_mesh.rs`, `ue2/anim.rs`)**: UC2 Xbox `XPR1` archives dispatch DXT1/DXT3/DXT5 mips directly to block decoders and apply Morton unswizzling to uncompressed formats such as `A8R8G8B8`, capping cumulative decoded bytes at `MAX_TOTAL_DECODED_BYTES = 512 MiB`. `XboxStaticMeshes/*.usx` resolve external vertex streams from companion `.xpr` bundles and external indices from per-section push buffers; `assets/ue2/anim.rs` surfaces `.xpr`-external animation streams as `Uc2ExternalAnimation` so callers can skip them gracefully.

## Vertex Animation to Skeletal Animation (`convert/vertex_to_skeletal`, 2026-12-14)

- **Reference-guided & blind Anatomically-Constrained SSDR (`crates/unrealizer-core/src/convert/vertex_to_skeletal/`, `--bake-skeletal`, `--ref-rig`, `--max-bones`)**:
  - Converts any UE1 vertex-animated mesh (`LodMesh`, `Mesh`, loose `.3d`/`.mac`, 1995 `UNREAL.UNR`) into a rigged `IrCharacter` (`IrSkeleton` + normalized skin weights + per-sequence `IrAnimSequence` bone tracks + optional `SpecialVerts` `Bone_weapon` track) across three presets (`game-ready`, `high-fidelity`, `lossless`), supporting both Mode 1 (reference rig transfer via UV-barycentric / 3D surface correspondence + per-frame PC motion fitting) and Mode 2 (blind automatic `Biped` / `General` MST rigging).
  - **IR quaternion convention**: Unrealizer's readers and exporters (`gltf.rs`, `fbx.rs`, `psk.rs`, `psa.rs`, `ut2004_port/pose.rs`) key child conjugation strictly on `bone_index > 0` (`bone == 0` unconjugated, `bone > 0` conjugated); `tracks.rs` must key on `b > 0` (not `parent >= 0`) so multi-root or reordered rigs never invert rotations.
  - **glTF 2.0 `Lossless` morph space**: glTF applies morph targets *before* linear blend skinning (`P_final = LBS(P_bind + delta_pre)`), so residual morphs must invert the blended per-vertex linear rotation matrix `A = sum_b w_b R_b` (`delta_pre = A^{-1} (P_src - P_lbs)`), absorb frame-0 residuals into the bind mesh, and preserve `morph_sequences` so `export/gltf.rs` drives the morph channels alongside skeletal tracks.
  - **Measured UT99 PC ↔ PS2 benchmark (`bench_ut99_ps2_reference_pairs`, `bench_ut99_blind_and_generalization`, 0 flips, 0 cross-limb leaks)**:
    - Mode 1 (PS2 ref-guided): `HighFidelity` `0.137–0.231 UU` mean / `0.354–0.623 UU` P95 (48–49 bones, 0 morphs); `GameReady` `0.437–0.626 UU` mean with `1.26%–1.98% H` joint accuracy; `Lossless` `0.000 UU` max error.
    - Mode 2 (blind auto, 10/10 archetypes classified: 7 `Biped` + `TNali`/`TCowMesh`/`SkaarjTrooper` `General`): `HighFidelity` `0.117–0.226 UU` mean across all 10 characters and creatures; `Lossless` `0.000 UU`. Blender 5.3.1 glTF import verified on baked `Soldier` (48-bone armature, 69 actions, animated skinning).

## Cross-Engine Precision Character Porting (UE1–UE5, `v0.3.30`, 2026-12-15)

- **Stock UT2004 animated LBS envelope (`convert/precision_retarget/gate.rs`)**: Even unmodified retail `HumanFemaleA.ukx` (`MercFemaleA`) exhibits `max_edge_stretch = 3.500`, `258` raw triangle flips, `anim_p99_edge_stretch = 1.9590`, `anim_flipped_area_ratio = 1.0007%`, and `37.07°` loop seam across `Idle_Rifle`/`RunF`/`Vehicle_Driving` (160° elbow / 95° hip bends). Quality gates must therefore separate strict bind-pose geometry (`bind_max_edge_stretch <= 1.001`, `bind_flip_count == 0`, `seam_tear <= 1e-4`, `cross_limb == 0`) from stock-calibrated animated P99 stretch (`<= 4.0`) and flipped bind-area ratio (`<= 0.03`), while failing closed (`invalid_data_count > 0`) on non-finite, out-of-bounds, or weld-failure inputs.
- **Cross-generation quaternion convention (`SkeletonConvention::{LegacyUnreal, Standard}`)**: UE1–UE3 (`LegacyUnreal`) store `bone_index == 0` unconjugated and `bone_index > 0` conjugated, whereas UE4/UE5 (`Standard`) store all bones unconjugated. Converting UE4/UE5 skeletons to `LegacyUnreal` via lossless `b > 0` conjugation keeps `eval_world_bind_transforms`, `rebind_mesh_to_skeleton`, and `.psk`/`.psa` export consistent across all 5 engine generations.
- **UE4/UE5 character loading quirks (`ut2004_port/precision.rs`)**: Unversioned UE4.18 cooked characters (e.g. `CodeVein/SK_Inner_Female1.uasset`) require thread-local `UeVersion` fallback probing guarded by geometry/skeleton sanity checks (`!vertices.is_empty() && !bones.is_empty() && finite bounds`), and UE5 skeletal meshes with non-unit ancestor `bind_scale` (e.g. `female_common.uasset` `Lilith_Body` `[2,2,2]`) require topological bind-scale baking before Horn alignment and skinning transfer.
- **Mode B2 analytical 2-bone limb IK & `ut_righthand` alignment (`motion_fit.rs`, `precision.rs`, `verify.rs`)**: Constant-bone-length orientation retargeting alone leaves `6.4–11.0%H` hand/foot drift on non-Biped rigs (`lauren_body`, `SK_CH_Krall_Crowd_02`). Solving analytical 2-bone limb IK (reach clamped to `[min(|L1-L2|+1e-3, (L1+L2)*0.998), (L1+L2)*0.999]` with pole hints and digitigrade `LegCannon` preservation) for weapon holds and vehicle seats cuts weapon error to `0.0%H` and vehicle error to `0.6–4.3%H` across all 5 engines; including `"ut_righthand"` first in `verify.rs` `WEAPON_NAMES` and `ensure_weapon_grip_bone` keeps `barrel_dot = 1.000` consistent between `evaluate_precision_port`, `verify_character_against_stock`, and `#exec MESH ATTACHNAME`.

## Animation 1:1 Parity Across UE1–UE5 (`v0.3.32`, 2026-12-16)

- **glTF Rotation Normalization, Hemisphere Continuity & Adaptive SLERP Oversampling (`export/anim_resample.rs`, `export/gltf.rs`)**:
  - glTF 2.0 `LINEAR` rotation channels normalize linearly interpolated quaternions (NLERP), which drifts from exact Unreal SLERP on large inter-key rotations (`> 30°`) and flips the long way around when adjacent keys sit on opposite hemispheres (`q · q' < 0`).
  - `oversample_rotation_track` normalizes every key (replacing zero/non-finite quaternions with identity), aligns hemisphere signs (`q_i · q_{i-1} >= 0`), and subdivides any interval exceeding `MAX_ROTATION_STEP_RAD = 15°` via exact SLERP before writing glTF `VEC4` rotation accessors.
- **Bind Scale, Animated `ScaleKeys`, and Float/Morph Curves (`ir/animation.rs`, `assets/ue45/{anim.rs, acl.rs, anim_curves.rs}`, `assets/golem.rs`, `export/{gltf.rs, fbx.rs, curve_resample.rs}`, `viewer/src/{anim.rs, loaders.rs}`)**:
  - `IrBoneTrack.scales` carries per-key bone scales from UE4/UE5 raw/compressed `ScaleKeys`, ACL (`has_scale`, with additive ACL clips where `default_scale[0] == 0.0` converted `delta -> 1.0 + delta` so bones never collapse to zero scale), and Unreal II Golem (`s_mask`/`s_keys`).
  - glTF emits `node.scale`, includes bind scale in `InverseBindMatrices`, and writes `"scale"` animation channels (preserving explicit `[1, 1, 1]` tracks whenever `bind_scale` is non-identity); FBX writes `Lcl Scaling` bind and curve nodes while keeping `euler_xyz_near` unscaled.
  - `IrAnimSequence.curves` decodes UE4/UE5 raw `FRichCurve` and cooked `UniformIndexable`, `UniformlySampled`, and `CompressedRichCurve` (`Constant`, `Linear`, `Cubic` Hermite, with `MAX_RESAMPLE_STEPS = 4096` OOM cap and pre-step hold insertion when mixing `Constant` and smooth morph curves). Matching morph curves export to glTF `"weights"` channels; auxiliary curves export to `animation.extras.unrealizer_curves`.
- **Full IR Migration to `SkeletonConvention::Standard` (`assets/*`, `export/{gltf.rs, fbx.rs, psk.rs, psa.rs}`, `viewer/src/{anim.rs, scene.rs}`, `convert/rest_pose.rs`, `convert/vertex_to_skeletal/*`, `ut2004_port/{pose.rs, calibrate.rs, motion.rs, precision.rs, ut99.rs}`)**:
  - Every bone `0..N` in IR now stores its standard, unconjugated, right-acting local Hamilton quaternion in LH Z-up Unreal space. `IrSkeleton::local_bind_matrices()` and `global_bind_matrices()` are now accurate across all 5 engine generations and multi-root skeletons (`parent < 0` on `i > 0`).
  - ActorX/UE1–UE3 child conjugation is isolated strictly at format I/O boundaries (keyed on bone index `i > 0` in UE1/UE2/ECA/PSK/PSA readers, UE3 `AnimSequence` `ue3/anim.rs`, and PSK/PSA writers); UE3 `USkeletalMesh` and UE4/UE5 skeletons/animations enter IR directly without artificial conjugation, and glTF/FBX apply one uniform `[-x, -z, -y, w]` map for every bone and socket.
  - Session-reported 2026-12-16 pre- vs post-migration verification: `0.000e+00` quaternion delta and byte-identical FBX and glTF `.bin` across 154 real exported files (UE2, UE3, Unreal II Golem, UE5).
- **Per-Asset Physical Unit Scaling & UE2 `MeshScale` (`ir/scale.rs`, `export/{gltf.rs, fbx.rs}`, `cli`, `viewer/src/photo/cinematic.rs`)**:
  - Single source of truth in `unrealizer_core::ir::scale`: UE1/UE2 `0.01905` m/UU (`16 UU = 1 ft`), UT99 PS2 tall (`> 200 UU`) `0.0065` m/UU, UE3 `0.02` m/UU (`1 UU = 2 cm`), UE4/UE5 `0.01` m/UU (`1 UU = 1 cm`).
  - `ExportScaleMode::Physical` (default, `--scale physical|raw`) applies `meters_per_uu * effective_mesh_scale(legacy_placement)` to positions, morph deltas, bone bind translations, animation translations, sockets, level actors, and light positions/ranges (never normals, rotations, or bone scales), keeping `fbx_scale_to_cm == gltf_scale_to_m * 100.0` with `UnitScaleFactor = 1.0`.
  - Session-reported 2026-12-16 real-world verification: `HumanFemaleA.ukx` (`MercFemaleB`) exports at `1.824 m` and `CH_Krall_Cine.upk` (`SK_CH_Krall_Crowd_02`) at `1.945 m`; headless Blender 5.3.1 `blender-fbx-anim-check.py` matches animated glTF vs FBX to `4e-06 m` (`ok: true`).

## Unreal II Golem agents: runtime animation layer (2026-12-16)

- Unreal II characters are animated by Golem *mesh agents*, not by playing clips directly. Keyframes alone never reproduce Unreal II motion; ports must bake the agent rules (clip choice, start frame, rate, blend/hold, layer masks, look solvers) into target clips.
- Agent source is plaintext GAL inside `*Agent.gem` (`GemAgent` object, `TextLength` bytes) next to the anim sets in `Meshes/Characters/Biped/` and others; story rigs (Aida) embed their own `GemAgent`. Compiled form is `GemScripts`: Script 48 B (`u32 name, u16 itemCount, u16 firstItem, f32 fps, f32 frames`), Item 32 B (`u32 ability, +8 u16 thread, u16 paramCount, +12 u32 firstParam, +16 flags` bit0 disabled), Param 16 B (`u32 name, u16 type, u16 count, u32 firstValue`), Value 4 B; names index the LGEM string table.
- Key Armor (male biped) values: run 16 f @ 21 fps × rate 0.89, blend 0.2; walk 32 f @ 30 fps; idle = random `AimFrwd_Fr0{1,2,3}_<wpn>` held 2–5 s; turn `Turn_Fr01_SS` at rate 0.5; Upper mask = Spine1 50% / Spine2 75% / rest of Spine1 subtree 100%; aim `NodeLook2` Spine1 .5 ±20°, Spine2 .75 ±45°, Neck 1 ±80/85°, Head track ±35/75°; 2-frame dodge/land clips are one held pose eased in (dodge blend 0.4 s + hold 0.4 s; land 0.1/0.1 s); hits are ragdoll-driven, no hit clip.
- **MarineMedium RunF is 18.69 fps.** The Steam Unreal II install has no `.ukx` character sequences. In `ArmorAnims.gem`, `ArmorAnimsRunFrwd02.SS` has `FrameCount=16` and `PlayRate=30`. Its direct `RunFrwd02_SS` script is also 30 fps. In `ArmorAnimsAgent.gem`, the selected `A_S_RunFrwd` wrapper is **21 fps**, 16 frames, with `StartFrame=5` and `RateMultiplier=1`. GAL `A_S_Run` sets `rate 0.89`. The shipped `GlmLib.dll` confirms the clock choice. `CScript::EntScriptGetFrameRate` (RVA 0xEE6B0) reads script +8. `AExecChildScript::AbilityInit` (0x15F8C0) stores multiplier and start. `AbilityEval` (0x15DEF0) multiplies the caller's current frame, adds start, wraps against child frame count and sets the child frame directly. The child does not advance a separate 30 Hz clock here. The 16-key cycle takes 0.856073 s. Direct Aida `A_Run` uses 30 × 1.15 = 34.5 fps.
- **Skaarj lateral motion**. Healthy `A_S_Run` selects `A_S_Run03Back` only for Backward. Both strafes select `A_S_Run03Frwd` → `RunFrwd05_SM` at frame 5, 21 fps, blend 0.4 s, notify phases 0.37 and 0.87. The lateral condition executes `set AnimUpper {}`. `A_S_Walk` selects direction-specific wrappers, but both `A_S_WalkLeft` and `A_S_WalkRght` execute `WalkFrwd01_SM` at frame 12, 30 fps, blend 0.3 s. The set contains two scripts named `WalkFrwd01_SM`, referencing different frame objects. The reader takes the first and reports the resolved object. Neither the GAL branches nor their active child items apply a fixed yaw. A runtime travel-angle correction remains unverified. No ±90° rotation was baked.
- **Turn and look inputs**. The `Engine.u` Pawn class default for `MinIsTurningRate` is 1000. `U2.u` sends `Turning` from `bIsTurning` and `bTurningLeft`, then bins `Abs(DesiredRotation.Yaw - Rotation.Yaw) & 65535` at 8192, 16384 and 24576 into GE0/45/90/135. Armor's four unarmed wrappers select the same turn per side. The right side uses multiplier −1. GlmLib describes NodeLook2 parameters in pitch/yaw order and older NodeLook parameters in roll/pitch/yaw order. MercFem uses the older solver. Aida's own head tracking includes her eyes.
- **Runtime selection**. Armor `A_S_Still` requests three equally weighted aim variants with `keepchance 2 5`. Aida `A_Still` requests `IdleWaitBreathe01a/02a/03a` at 3/1/1 with `keepchance 3 5`. The human `U_N_Default` comment says `syncchannel` matches only the starting frame. Ambient runs explicitly repeat `rate 0.89`. The export includes raw upper layers to avoid applying the baked spine mask twice.
- **PSA read-back**. MarineMedium, SkaarjLight and Aida with MercFem passed the fixed-action gate on 107, 96 and 95 measured slots respectively. Across 9,479 frames, maximum original-joint errors were 0.000360 UU and 0.000055° or less. The test excludes new attachment leaves, stock fills and synthesized flinches. It measures model-space motion before mesh placement and game compression. In-game socket visibility remains untested.
- **3374 runtime binding.** The director loads a class by the mesh object's short name, including its `Mesh` suffix, and checks the complete UPL mesh and species paths. Rebuilding `U2AnimRuntime.u` on each port keeps the per-mesh sources together despite UCC skipping existing binaries. The [standalone check](../stages/04-animation/output/2026-12-16-golem-runtime.md) resolved the mutator cache and played weighted idle and raw burst layers on all three characters. MercFem exports both a raw held dodge and an authored flip. Only an envelope-bearing fallback should redirect to the raw pose.
- Full detail and offsets: U2 pack `docs/findings.md` (2026-12-16 section).

### Golem round 5 outcome: 1:1 U2 parity still not reached (2026-12-16 17:28)
- **Result:** owner review of the live UT2004 films says the motion still isn't original Unreal II. Treat the Golem bake + U2AnimRuntime as an attempt, not a solution.
- **Lesson: data parity is not visual parity.** The parity gate compared the exported PSA against the agent-driven source using the same `Rig` code on both sides, so shared bugs cancel. Claude also flagged that it passes on an empty or all-deviation slot map. A real gate needs an independent reference, either U2's own renderer/viewer playback or golden hand-computed poses, and it needs in-engine screen comparison.
- **Gun placement:** the palm-centred socket on the bake path places the third-person weapon at the right hip, one-handed, while the baked arms are in U2's two-hand rifle pose. U2's real attach bone and offset were not yet known at round 5 (resolved in rounds 6 and 9 below).
- **Skaarj strafes:** GAL lateral runs only do `set AnimUpper {}`. No yaw constant exists, so the twist must come from U2 runtime code (U2Pawn / Golem controller), not the agent file.
- **Filming:** in the walk probe, every character, including stock Natron, reads phys=2 with Jump*_Land during treadmill run phases. That's a probe artifact and makes run-phase stills unreliable for judging locomotion.
- **Remaining paths to try:** (1) find U2's third-person weapon attach in script/native data; (2) decompile U2 Pawn/Golem animation-controller script to copy the runtime rules exactly, instead of inferring them from GAL; (3) build a same-camera U2-vs-UT2004 side-by-side film using U2 itself (or Unrealizer's U2 viewer) as the reference.

### Golem round 6: gun grip, borrowed clips and the walk test (2026-12-19)
- **Unreal II hangs third-person guns on `handpointR02`** (+Y barrel, +Z up, -X right) and animates that bone apart from the hand. A UT2004 `righthand` leaf under it keeps the authored aim in every clip. Aida has no `handpointR02`, so hers hangs from `Bip01 R Hand`.
- **UT2004 multiplies an attachment's `RelativeLocation` by the character's `MESH SCALE`.** A port with another scale than stock moves every gun. The bake now rescales bones and keys so the port has the stock value. With the stock alias rotation `(128,64,64)`, the barrel points along the socket's -Z and up is +Y.
- **Golem clips store each bone's change from the bind pose they were animated on.** Playing another family's clips on Aida added MercFem's changes to Aida's straighter resting arms, so the two-handed aim splayed. Rebase: `q' = Bdonor * Bown^-1 * q`, with body travel scaled by the leg length ratio. The anim file only imports its hierarchy by name. The object itself is in the body file, such as `MercFemLight/MercFemLightBody.gem` or `SkaarjHeavy/SkaarjHeavy.gem`.
- **Known gap:** the rebase uses one hierarchy per companion file. HeavyArmor has 130 clips on one hierarchy and 17 on another. The two binds are nearly identical.
- **The walk test was broken in rounds 3 to 6.** `SetLocation` on a walking pawn clears its `Base`, so each treadmill snap-back made every character (stock Natron too) fall, land and fall again. The `phys=2` lines in round 5 were this. `verify_ut2004_fx_client.py` now restores `Base` with `SetBase`, looks for level ground first, and logs the clips on channels 12 (legs) and 13 (whole body). Walk films made before this mostly show falling.
- **Unreal II draws the gun hold as its own arm layer, all the time.** The GAL plays legs and body on `AnimAll`. `U_N_Default` plays a second clip on `AnimUpper` whenever the character stands, walks, turns, runs, jumps or lands. The base walk and turn clips have hanging arms, so a port that leaves the layer out lowers the gun. Our runtime only drew it during runs. The rules now carry `Holds` rows for Stand, Walk, Run, Crouch and CrouchWalk.
- **Real players always get `AmbientAlert`.** `U2Weapon.PawnAgentEvent` sends it for any human player or alert pawn; `Ambient` and `AmbientLowered` are for calm NPCs. Runs use `AmbientAlertRun`, the only hold with `syncchannel AnimAll`. Crouch walking uses `U_N_LG_DuckWalkFire`. Skaarj clips hold the gun themselves, and only a still crouch adds `U_N_LG_DuckAmbientA`.
- **Turns depend on the weapon size.** Our bake took the empty-handed `A_S_Turn*None_GE0`. With a rifle or heavy weapon U2 plays `A_S_TurnLeftLarge` / `A_S_TurnRghtLarge`. ArmorAnims plays the left clip for both directions. `A_D_Still` has no turn branch in any of the four agents, so a crouched character pivots without stepping.
- **HeavyArmor was left out of this round.** See round 7 below.
- **Foot slide comes from the speed difference between the games.** `Engine.u` `LicenseePawn` defaults are `GroundSpeed=263`, `WalkingPct=0.3`, `CollisionHeight=54`. Scaled to UT2004's height of 44, 263 UU/s is about 214. The baked `RunF` clips plant their feet at 199 to 221 UU/s. UT2004 pawns run at 440, so the clips at their authored speed slide about 219 to 241 UU/s. Playing them faster would fix the feet and break the original timing. `U2DeathMatch` sets `SpeedRatio=1.8`; whether Unreal II speeds up its run clips there is unverified.

### Golem round 7: HeavyArmor's own holds and whole-body shots (2026-12-19)
- **HeavyArmor has its own agent rules.** `HeavyArmorAnimsAgent.gem` maps every weapon to the `LG` hold and uses `SH` only for fire. Standing plays `U_N_LG_AmbientAlert` and running plays `U_N_LG_AmbientAlertRun`, synced to the legs at rate 0.89. Holds blend over 0.3 s.
- **It names a walk hold that isn't in the file.** There is no `U_N_LG_AmbientAlertWalk`. We infer that the arms follow the walk body, so the port has no Walk row. This hasn't been compared with Unreal II itself.
- **Turning and crouching drop the hold.** `A_S_Turning` runs `set AnimUpper {}` with a 0.2 s blend. Crouching without firing does the same. `TurnRule.bClearUpper` carries the turn case; missing crouch rows carry the other.
- **A standing or crouched shot uses the whole body.** `U_Default` forces it with a 0.1 s blend and clears `AnimUpper`. A moving shot stays on the arms at 0.07538 s. The runtime plays the `StillClip` on channel 13 and the same clip on 14 to 18, so the native release test still works.
- **There is no rapid-fire clip.** `U2Weapon` sends `Fire` again for each shot while the trigger is held. The burst slots loop the single shot.
- **The body copy must wait for the arms.** Arms that already hold a gun tween into the shot, but an empty body layer starts at once. The driver keeps the body on the arms' frame until the tween is over.
- **Holds now fade out with their own blend on every character.** Before, a missing row cut the hold at once. On Skaarj this changes the step from a still crouch to a crouch walk (0.3 s).
- **Checked in game (Linux 3374).** Four of four characters pass the probe, three runs in a row. In a separate frame log of a standing burst, the body clip waited at frame 0 until the arms finished their tween (`GetAnimParams` returns a negative frame during a tween), and then both showed the same frame.
- **The heavy slides more than the others.** Its `RunF` plants the foot at 127 UU/s against UT2004's 440 (round 6: Marine 208, Aida 199, Skaarj 221). Keeping U2's timing costs the most here. Owner decision (2026-12-19): "Keep original speed". Ported characters keep Unreal II's step timing and the foot slide is accepted; the run and walk clips are not retimed.
- **The stock-pose checks still fail.** `weapons` (right hand 26.8% of height off stock) is expected, because the U2 hold isn't the stock hold. `vehicles` (left hand 61.5% off) is a real gap in the driving pose. Aida and Skaarj fail it too.
- **Not done:** a hurt, standing, idle HeavyArmor clears its hold in U2. The port keeps it. MarineHeavy is the only heavy character ported so far.

### Golem round 8: the other characters, and see-through parts (2026-12-19)
- **27 of the 36 characters now build with `--golem-bake`** and pass the in-game probe (Linux 3374). Kai, Neban and Tosc are skipped because no shared agent fits their bodies. The six U2XMP classes have no Golem agent. Isaak, Hawkins and DaltonAtlantis borrow the Armor agent; Aida borrows MercFem.
- **Golem materials say which parts are see-through.** Each material level is 320 bytes. Word 0: bit 0 = two-sided, bit 2 = transparent. Word 1, low 16 bits: blend mode (1 = none, 2 and 8 = by the texture's alpha); its top bit is set on every alpha-blended slot we looked at. Word 2 = ARGB tint. Word 17 = texture name index. These meanings are inferred from every character `.gem` file plus the matching `MattT.utx` shaders, not from engine source.
- **Don't guess from the texture's alpha.** Most Unreal II skins keep shininess there, so turning blending on wherever alpha exists would make solid armour see-through. SkaarjLight's hair texture is 91% clear, yet its slot is solid in Unreal II.
- **The bug this fixed:** the port drew `MercJapMediumVisor` solid. MercFemMedium looked headless, and MercJapHeavy and MercJapLight had black face openings. `blend_u2_glass_slots` now marks blended slots. When a solid slot uses the same skin, the blended slot gets its own `<skin>Glass` copy.
- **Six characters change:** MercFemMedium, MercJapHeavy and MercJapLight (visor, median alpha 85 of 255), Aida and ColonistFemale (loose hair), MercFemHeavy (8 plasma faces). The tint in word 2 is not applied.
- **MercFemHeavy's plasma is now alpha 50 with the colour at 0.72**, the values from the earlier U2 pack. At alpha 110 the dome went white under UT2004's lighting and hid her head. The 8 blended faces use the same `<skin>Energy` copy as the rest of the shell. On film her head shows through the dome from the front, side and top, on dark and bright sky.
- **Open: light skins turn white on film.** MercFemHeavy's forehead is tan in the texture (206, 174, 132) but nearly pure white in game, in the open-air lineup and on the CTF-FaceClassic ground. The port sets no glow. The likely cause is UT2004's 2x lighting clipping light skins, but nobody has compared it with Unreal II on screen.
- **Isaak's green lens stays solid.** It is an environment glass without the top bit in word 1.
- **Pale skin on the Merc Fem and colonist women is original.** `MercFemLightHeadsA` is painted that way.

### Golem round 9: stock gun hold, stock side steps (2026-12-19)
- **Why guns floated and swung.** The owner's play test found guns off the hand on Skaarj and guns held left or right while running. There were several causes, all on our side: most in the baked clips, one in how the runtime driver blended shots.
- **Guns now sit where the stock body holds them.** The round 6 `handpointR02` grip gives way to stock's hand pose whenever a UT2004 install is present. Each port copies the stock body of its own kind (Skaarj from Skaarj, men from men, women from women) and reaches the hands there by two-bone IK. `BakeReport.stock_held` says whether this happened. This also replaces round 7's "stock-pose checks still fail" note for the gun.
- **The elbow is a pure hinge on both games' rigs**, about bone +Z, although stock bones run along +X and Golem bones along ±Y. IK that doesn't respect this rolls the upper arm and tears the shoulder. Knees hinge the same way.
- **Stock turns the body to hold a gun.** Its chest is about 40 to 65 degrees round and its hips about 26. The U2 clips stand square, so a stock hold on a U2 body put the arm through the chest. The bake turns the hips first, then spreads the chest turn with U2's own `Sat_WeaponAim` shares: Armor 0.5, 0.75, 1 over Spine1, Spine2, Neck with limits of 20, 45 and 80/85 degrees; Skaarj the same shares with 30, 60 and 115; HeavyArmor the same shares with 180.
- **Don't fade that turn by how upright the body is.** An earlier version did so per frame, and leaning poses lost the chest turn partway through a clip.
- **U2's side runs and side jumps can't carry a stock hold.** They turn the hips about 60 degrees to the side while the gun needs the chest turned right, which twists the waist 82 to 109 degrees. This was the left and right swing. Side steps and side jumps (run, walk, crouch and jump, with their in-air and landing parts) now come from the stock body, on U2's blend times. Forward and back moves and dodges remain U2's.
- **Turn the body before copying the feet.** Heavy armour rests about 59 degrees to the left and Skaarj about 38, so copied joint angles sent a side step forwards. `step_like_stock` first faces the body as stock does, then puts each foot on stock's path, measured from the hips and scaled by leg length. On five test bodies `RunL`/`RunR` feet travel within 10 degrees of sideways and the waist twists 2 to 37 degrees.
- **Stock Skaarj side walks are forward steps.** The stock `WalkL`/`WalkR` feet move forward, not sideways. The port copies that.
- **Which moves match, by motion and not by name.** `scripts/motion_check.py match` compares the paths of the knees, ankles, chest and head about the hips. No stock move is missing. Unreal II has no real twin for side steps, `SwimB`/`SwimL`/`SwimR`, wall dodges and double jumps. Deaths match poorly, but ragdoll replaces most of them.
- **Jerk check.** `scripts/motion_check.py smooth` lists joints whose turning speed jumps more than stock's. A bent-arm jump during a burst is the gun's kick, not a fault: the hand path through it is smooth.
- **Light skins clip to white because the art is brighter than stock's.** Median red of the flesh: stock 99 to 120, Dalton 90, Aida 139, MercFemHeavy 181, MercFemLight 214. UT2004 lights at 2x. Darkening the painted skin would fix it, but that changes the original art, so it is the owner's choice.
- **The second gun needs its own seat.** With two guns, the left one hung off the hand because the port had no left weapon bone. A leaf bone `ut_lefthand` under the left hand, on stock's axes, with `AttachTag` `"Bip01 L Hand"` puts it within about 2 units of stock and nearly parallel.
- **Two Skaarj waits can't carry a stock hold.** The ambient waits `U2_Idle4`/`U2_Idle5` (and their `U2_Biggun` copies) swing the shoulders 140 to 153 degrees at up to 469 degrees a second while stock arms keep the gun still. Every other wait, on all agents, swings under 20. `drop_look_arounds` leaves out armed waits that swing more than 45 degrees.
- **Crouched turns borrow stock's steps.** Unreal II's `A_D_Still` has no crouched turn, so its characters spin on the spot like a statue. `Crouch_TurnL`/`Crouch_TurnR` now use stock's footwork on U2's turn blends, through a fifth `Turns` row with `bCrouched`. They are taken from the port's own `Crouch`, not from `Idle_Rifle`: U2 crouches lower than stock (hips 16 to 40 UU over the lower foot, stock 55 to 63), and a turn measured from the standing pose lifted MercFemLight 35 UU and dropped her again each time.
- **Aida's pointing gesture is stock's.** Her own `point` clip moves the hand about one unit.
- **Each port uses the stock body of its own kind.** All 27 checked: men use `HumanMaleA.MercMaleD`, women `HumanFemaleA.MercFemaleA`, Skaarj `SkaarjAnims.Skaarj2`.
- **Pin the port check to the true stock body.** Without a `[reference]` entry, `portcheck` picked an unlike stock body, and the seat poses and foot heights failed for that reason alone. Pinned (`SkaarjAnims.SkaarjUT2004`, `ThunderCrash.MercFemale2`, `ThunderCrash.JakobM`), all 27 stand within 1.2 UU of stock's floor and 26 pass the vehicle poses; MercFemHeavy gets a 7.0 % warning.
- **What `portcheck` still flags.** The raw gun-hand test reads 10 to 17 % of body height, because it compares bone positions on differently shaped bodies; on film the aim is a median 2 to 4 degrees from stock. "Frozen" taunts on the Armor men, Aida and ColonistFemale are Unreal II's own small gestures. Step timing fails on purpose, since the owner chose U2's speed.
- **In-game results (Linux 3374).** 27 of 27 bind to the runtime. Gibs, ragdolls, skeleton deaths and bot matches ran with no fault traced to the ports. The jump-boot effect was never seen, because the double-jump emitters were empty in the probe.
- **Windows 3369.** Under wine, the retail `UCC.exe` compiles everything and runs a live server: 19 of 27 pass, and the 8 story characters fail only `team_skins`, which they leave out by design. The Steam client is copy protected and won't start outside Steam, so the Windows picture is unchecked. `wine UCC.exe server` also breaks when the install path has a space in it.
- **Loudness against stock.** Deaths, gibs, steps, voice, body and jumps are within 2.5 dB. Pain sounds are about 4 dB quieter (152 of 312 clips are more than 4 dB off) and their peaks leave little room to raise them. 82 clips have no stock role to compare with.
- **Aim height must come from `Pawn.ViewPitch`.** The driver read `Controller.Rotation.Pitch`, which stayed 0 for bots in a live match (7,017 of 7,017 samples) while `ViewPitch` moved, so every port held its gun level. `PlayerController.ProcessMove` and `Bot.UpdatePawnViewPitch` both fill `ViewPitch`, and it replicates, so the one source covers people, bots and remote players. Not filmed with a live human player.
- **Stock tilts the gun half the aim angle.** Aiming 66 degrees up or down tips a stock gun 28 to 37 degrees. U2's own look scales tipped it the full 66, so ports with `bStockArms` halve the pitch on the spine and neck. They now end within 2 degrees of stock and stay within about 3 on the way. Global-pose blending doesn't block the look controllers.
- **The film probe must pitch the controller.** The engine overwrites `SetViewPitch` from the controller on a possessed pawn, so `AimUp`/`AimDown` showed level guns on stock too until the phases pitched the controller.
- **Turning on the spot, stock's gun trails.** In a steady turn the stock gun sits 18 to 24 degrees off the aim; the ports stay within about 4. It is still coming round 1.5 s after the turn ends, so any move filmed right after a turn shows a false gap (10 to 11 degrees in `Fire`).
- **Sandbox ports carry stock portraits.** The Unreal II ones (`U2Tex_Shared.Portraits.*`) only go in with `port_roster.py --release`. The play copy had to be given the `.upl` names and `U2Tex_Shared.utx` by hand.

### Golem round 10 / U2 v1.0 release staging (2026-12-20)
- **Bright painted skin fixed with a monotonic soft-knee curve.** `tone_down_u2_bright_flesh` in `crates/unrealizer-core/src/ut2004_port/adapters.rs` (wired into neutral textures and resolved 4-team skins in `port.rs`) compresses warm flesh pixels above `FLESH_KNEE = 70.0` using per-texture slopes (`MercFemLightHeadsA` 0.36, `MercFemHeavyTorso` 0.44, `AidaFace`/`AidaBody` 0.46, `PlayerTorso` 0.52) and a chromatic-only warm-flesh mask (`w_rg * w_gb * w_sat`), skipping `energy`/`glass` suffixes. Filmed beside stock `Tamika` and `Jakob` in UT2004 3374: Aida, Dalton, MercFemLight, and MercFemHeavy no longer clip to white, and armor/alpha/team stripes stay untouched.
- **4-color team skins on all 36 characters.** Rebuilt the full 36-character roster (`27` Golem-bake + `9` non-Golem: Kai, Neban, Tosc, and the 6 U2XMP classes) with `UNREALIZER_U2_DERIVED_TEAMS=1` and `--release`. Every package exports `_0`, `_1`, `_2`, and `_3` team skins, and a live 8-bot team match of the 8 story characters confirmed red/blue team colors in game with zero errors.
- **Retail 3369 live server probe: 36/36 pass.** Running `wine UCC.exe server` from a no-space temp directory (`/tmp/u2_3369_run`) with `U2AnimRuntime.U2AnimMutator` loaded confirmed all 36 `.upl` records, meshes, and all 4 team skins (`0..3`) resolve cleanly in retail 3369 (`pass=36 fail=0`).
- **Clean release zip staged (not pushed/published).** Assembled `U2Chars_UT2004_v1.0.zip` (112 files, 407.97 MiB, SHA-256 `6860661130a3ee513edd101f8be4fa3e300e6efcf50542770517e3a06d164aa6`) plus `U2Chars_README.txt`, `release_notes_v1.0.md`, and `SHA256SUMS.txt` (all `privacy_scan.py` clean), verified clean unpack + CRC, and synced the 111 game files to the local UT2004 playtest sandbox.
- **Post-playtest fixes & 100-match audit pass (2026-12-20).**
  - Fixed `SkaarjLight` and `Tosc` team-skin slots `>= 2`: `ut2004.rs` sorts >2 teamed slots by triangle count and emits `_0.._3.tga` for all teamed slots; `port.rs` emits `ApplyExtraSkins` + `SetTeamSkin` override even when a character has no custom voice (and avoids duplicating the call inside `Setup()`, which stock `SpeciesType.Setup` already invokes via `SetTeamSkin`).
  - Fixed `KaiU2` arm-overhead spikes in `delta_retarget` (`motion.rs`): when `swing_arms` triggers for divergent `Idle_Rest` arms, skip `su` and all its descendants (`subject_rig.parents`) so forearms, twist bones, hands, and fingers ride in local space.
  - Re-ran all 51 affected matches; **100/100 live bot matches** (5,600 frames, 400 contact sheets across DM, TDM, CTF, BR, DOM, ONS, AS; every character appearing 22–23 times) completed with **0 U2 pack warnings/errors** (the only log warnings in 7 BR matches are UT2004's stock spectator-mode `HudCBombingRun.ShowTeamScorePassA Accessed None 'Team'`).
  - **UTComp 1.8c (`MutUTComp`)** verified live on all 36 characters (3 batches of 12 in TDM) with 0 U2 pack warnings/errors; **audio loudness** gate passed (`773/773` sounds, `37/37` characters within 0.2 dB of stock LUFS, 0 clipping); all 36 `.u` packages contain `Vehicle_Driving`. Windows D3D9 was not checked on the Dec 20 build (no UT2004 Windows reference sandbox present on the secondary build machine).

### U2 v1.0 compression & bloat audit (2026-12-21)
- **DXT1/DXT5 texture alpha flags carried directly on `SlotTexture::Imported` and `team_tgas`.** Replaced filename-based alpha lookup in `crates/unrealizer-core/src/games/ut2004.rs` with `TexAlpha` (`Opaque` -> `DXT=1 ALPHA=0`, `Alpha` -> `DXT=5 ALPHA=1`, `Masked` -> `DXT=5 FLAGS=2`), combining base and team variant flags so neutral replacements, team variants, and 61-char truncated names never silently lose alpha or bloat opaque skins.
- **Safe animation pruning on Golem bakes.** `prune_unused_animations` in `crates/unrealizer-core/src/ut2004_port/golem_bake.rs` (called from `port.rs` only when a stock UT2004 baseline is matched) drops ~650 unused NPC/cutscene clips per Golem character while preserving baked slots, `U2AnimRuntime` rule targets, `U2_*` and `gesture_*` clips, and stock UT2004 names.
- **External sound package validation.** `scripts/port_voice_spec.py` (`Spec.ref`) verifies `<install>/Sounds/<pkg>.uax` exists even with `keep_external`, and `scripts/port_roster.py` fails early when `--release` + `--ut2004` lacks `Sounds/U2CharSounds.uax`, eliminating 450 duplicate embedded sounds from `.u` packages.
- **Final U2 v1.0 release zip result:** dropped from 409.66 MiB to **148.30 MiB** (63.8% smaller; 112 files, SHA-256 `fd6cf873ce5e5867e0bb3706dfeb53693119faf74c596e72b2080a7e318732ed`), verified 36/36 PASS in `verify-ut2004 --strict`, Windows 3369 (Wine) live server, Linux 3374 live server, and in-game Steam playtest.

### Canon review note (2026-12-21, independent read-only review)
- **Round 10 bright-skin fix not confirmed in this tree:** `tone_down_u2_bright_flesh`, `FLESH_KNEE`, and the listed per-texture slopes are absent from the reviewed source tree. Do not cite them as shipped Unrealizer code; treat light-skin clipping (rounds 8 and 9) as unresolved in this tree until the code is located or restored.
- **Superseded zip and earlier rounds:** The round 10 zip (407.97 MiB, SHA-256 `68606611...`) is superseded by the 2026-12-21 zip (148.30 MiB, SHA-256 `fd6cf873...`). Round 9 supersedes the round 6 `handpointR02` grip when a UT2004 install is present and the round 7 stock-pose gun note (26 of 27 vehicle poses passing, 7.0% warning on `MercFemHeavy`); ports intentionally use stock UT2004 gun holds and side steps rather than 1:1 Unreal II parity.
- **Verification scope:** Windows 3369 evidence is a Wine `UCC.exe` server; native Windows D3D9 rendering is not shown as verified. `TexAlpha` rules apply to the character import path (masked weapon textures in `weapon_files` still use `DXT=5` without `FLAGS=2`; base alpha flags carry into team variants, not vice versa). Release sizes, hashes, pass counts, `~650` pruned clips, and `450` duplicate sounds are session-reported.

