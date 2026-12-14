# UE4 and UE5 games

> **In testing.** This works on the files we've tried, but it hasn't been confirmed perfect. Check the results before you rely on them, and please [report problems](https://github.com/urpackage-org/Unrealizer/issues).

Unrealizer reads cooked UE4 and UE5 games (UT4, and other UE4/UE5 titles) straight from
their archives or loose `.uasset`/`.umap` files and converts meshes, animations,
materials/textures, sounds, and map layouts across the CLI, 3D Print, Character Mixer,
3D Viewer, and Blender add-on.

## Start

```
unrealizer scan <Game>/Content/Paks          # what is inside, and the exact export commands
unrealizer convert --game <Paks> /Game/Weapons/BioRifle/Bio_Rifle_1p --to gltf --anim /Game/Weapons/BioRifle/Animations/Idle_BIO -o out/BioRifle
unrealizer --ue 4.18 export SK_Inner_Female1.uasset -o character.gltf
unrealizer --ue 5.1 --usmap <Mappings.usmap> convert Sphere.uasset --to fbx -o out/Sphere
unrealizer export-mesh  --game <Paks> /Game/Characters/SK_Hero -o SK_Hero.gltf
unrealizer export-texture --game <Paks> /Game/Characters/T_Hero_D -o T_Hero_D.png
unrealizer export-sound --game <Paks> /Game/Sounds/A_Hit -o A_Hit.ogg
unrealizer convert --game <Paks> /Game/Maps/CTF-Face.umap --to gltf -o out/CTF-Face
unrealizer render  --game <Paks> /Game/Characters/SK_Hero -o hero.png
unrealizer print   --game <Paks> /Game/Characters/SK_Hero -o hero.3mf
unrealizer batch <Paks> -o out/             # every mesh, texture, and sound + batch-report.json
unrealizer unpack <Paks> -o files/ [--filter Characters]   # extract raw files
```

Global options (work with every command):

| Option | When |
|---|---|
| `--game <dir\|.pak\|.utoc>` | Read packages from inside a game's archives. Package arguments are then paths inside: `/Game/X`, `Content/X`, or a unique suffix. Auto-detects UT4 archives when `--ue` is omitted. |
| `--aes-key <hex\|base64>` | Encrypted archives. Also `UNREALIZER_AES_KEY`. Unrealizer never guesses or downloads keys. |
| `--ue X.Y` | Version-less cooked files (`FileVersionUE4 = FileVersionUE5 = 0`): `ut4` for UT4 (sets `file_version_ue4 = 513` + UT4 mesh branches; do not use `4.15`), `4.18`, `4.27`, `5.1`, etc. Also `UNREALIZER_UE_VERSION`. |
| `--usmap <file>` | UE5 (and late UE4) games with unversioned properties: the game's mappings, dumped with UE4SS or Dumper-7. Also `UNREALIZER_USMAP`. |

Loose `.uasset`/`.uexp`/`.ubulk` and `.umap` files work without `--game` (resolving `/Game/...` and `/Engine/...` references from any ancestor `Content/` folder).

`export` writes the first skeletal mesh with its embedded rig to the requested glTF path and a companion `.bin`. `convert --to fbx` writes a standalone static or skeletal mesh to `<out-dir>/<Mesh>.fbx` in binary FBX 7.4 with `UnitScaleFactor` 1 (centimetres). For skeletal meshes, the FBX includes the bind pose and all skin weights.

The GUI viewer (`unrealizer-viewer`) browses `.pak`/`.utoc` archives and loose `.uasset`/`.umap` files directly, displays textured meshes and full `.umap` levels, and provides a top-bar **UE4/5** menu for `--ue`, `--aes-key`, and `--usmap`. The Blender add-on (`blender/unrealizer_import`) supports `.uasset`/`.umap` and exposes `--game`, `--ue`, `--usmap`, `--aes-key`, and `--anim` in preferences and the import dialog.

## What converts

| Asset | Notes |
|---|---|
| Archives | `.pak` v1-v11 (AES, zlib/gzip/Oodle/zstd/LZ4), IoStore `.utoc/.ucas` with zen packages — including UE 5.6+ AES-256-CTR (`EncryptionIVs`). `_P` patch paks override base archives using natural patch order. |
| Static meshes | Cooked LOD0 (`read_static_mesh`), UE5.0–5.4+ Nanite leaf cluster decoding (`Nanite::FResources`) when fallback LODs are stripped, and uncooked editor `SourceModels` (`FRawMesh` through UE4.21, `FMeshDescription` / `FStaticMeshDescriptionBulkData` in UE4.22–UE5, plus cached editor `RenderData`) to glTF/FBX with resolved material slots, PBR parameters, and diffuse/normal maps. |
| Skeletal meshes | Cooked LOD0 with reference skeleton, skin weights, and resolved PBR materials/textures (UE4.0-4.12, 4.13-4.18, 4.19-4.23, and 4.24+ layouts), including UT4 hybrid (`4.16/4.15`). Uncooked (editor) saves read across pre-4.13, UE4.13–4.18 (`SoftVertices` / `FSoftVertex`), and UE4.19+/UE5 (`FSkeletalMeshModel` editor LODs + UE5.4+ class serialization control). Supported in `convert`, `mix`, `print`, `render`, `viewer`, and Blender. |
| Animations | Cooked & uncooked `USkeleton` + `UAnimSequence` (`--anim`, repeatable) covering UE4.0-4.27+ track formats (`TransferPerTrackData`, `ACF_*`/`AKF_*`), inline ACL `compressed_tracks` (`AnimBoneCompressionCodec_ACL`, ACL 2.0-2.1 `qvvf`), stripped-keyframe ACL clips (`has_stripped_keyframes`), and database-split ACL packages (`has_database` / `UAnimationCompressionLibraryDatabase`) unified onto glTF/FBX keyframe samplers. |
| Materials & Textures | `Material` and nested `MaterialInstanceConstant` chains resolving base color/normal/emissive/opacity maps, tints, scalars, and blend modes; `Texture2D`, `TextureCube`, `TextureCubeArray`, and `Texture2DArray` (cooked `FTexturePlatformData` + UE5.4+ `bHasCpuCopy` `FSharedImage` fallback + uncooked `FTextureSource` / `FEditorBulkData` / `FPackageTrailer` / `TSCF_UEDELTA` across `G8`, `G16`, `BGRA8`, `BGRE8`, `RGBA8`, `RGBA16`, `RGBA16F`, `RGBA32F`, PNG) to PNG/TGA/EXR. Layered-material masks (`*MaterialMask*`, `*_Var`, `*_Detail`, `*_Shade`, ...) are never used as base colour, so mask-only materials stay untextured. |
| Sounds | Cooked & uncooked `USoundWave` (`FFormatContainer`, `FStreamedAudioChunk` with `SeekOffsetInAudioFrames` and `"SEEK"` stripping, `FEditorBulkData` + `FPackageTrailer`, UE5 `ESoundWaveFlag` & `PlatformCuePoints`) across `OGG`, `PCM`, `WAV`, `BINKA`, `RADA`, `OPUS` (`UEOPUS` -> Ogg Opus), and `ADPCM` to `.wav` or native container files. |
| Maps | `.umap` `StaticMeshComponent`, `InstancedStaticMeshComponent` / `HISM` / `FoliageInstancedStaticMeshComponent`, `SkeletalMeshComponent`, `LandscapeComponent` heightmaps, World Partition `__ExternalActors__` / `_Generated_` cells (plus Zen `PackageId` import resolution), and punctual/sky lights (`KHR_lights_punctual`) with slot deduplication and `MaterialCache`. |

## Not yet

- IoStore v12 `EncryptedTocSections` (`flags & (ENCRYPTED | SIGNED | PATCH)` in v12 headers).
- Several newly added UE5 sub-formats without real public samples in `test-assets/` (such as UE 5.6+ AES-256-CTR IoStore containers, database-split ACL `AnimSequence`s, stripped-keyframe ACL clips, and Nanite fallback-stripped meshes) are verified against deterministic synthetic unit fixtures; please open an issue with sample details if a retail title hits a layout quirk.
- Proprietary UE5.7+ Oodle Audio Wave (`wFormatTag = 0xFFFF`, `EnableUEWavComp`) requires Oodle Audio licensing and returns an `Unsupported` error.

## Checked on

- 48 repak sample paks v1-v11, with and without compression and encryption. Byte-for-byte.
- Real UT4 `.pak` (`UnrealTournament-WindowsNoEditor.pak`): `Bio_Rifle_1p` + `--anim Idle_BIO --anim Shoot_BIO` (18,824 verts, 29,972 tris, 63 bones, 2 anims, 4 materials, 5 textures; imported with 0 errors and deforming meshes in Blender 5.3.0), `Example_Map` (59/60 placements, 14 punctual lights, 8 mats, 6 textures), and `CTF-Face` (2,229/2,334 placements, 101 unique meshes, 147 lights, 73 mats, 63 textures).
- UE5.1 cooked meshes and textures (Clay: Sphere, SM_SkySphere, S_1_Unit_Plane, T_*), with `.usmap`.
- UE4.18 cooked skeletal mesh (Code Vein `SK_Inner_Female1`): 81 bones, skinned glTF, 0 validator errors; loads cleanly in Mixer and Blender add-on tests.
- UE4 map (Bloodstained `m01SIP_000_BG.umap`): 211 placements, 30 lights, 0 skipped.
- Uncooked UE4.12 editor saves from Epic's Infiltrator demo (UE4.26 project, file version 504, no `.uexp`): `SK_Infil1_Proto` (35,185 verts / 62,550 tris / 61 bones), `Infil1_Redshirt_SK` (29,675 / 52,044 / 129), `Infil1_Redshirt_Gun_SK` (42,861 / 70,055 / 129), `DPW_Robot_Export` (36,788 / 56,518 / 74), `CAR_Export` (61,231 / 91,948 / 234), every weight summing to 1, upright renders; 100 of 103 character textures decode (the 3 failures are cubemaps). 2026-12-11.
- Early UE4.8 demos (`ElementalDemo` & `KiteDemo` with `--ue 4.8`): `ElementalDemo` converts 851 packages with 0 failures and `KiteDemo` converts 1,143 packages with 0 failures, alongside `DefaultLitSpriteMaterial.uasset` (`ue4=289`).

Format references: CUE4Parse (Apache-2.0), repak and retoc (MIT/Apache), UAssetAPI (MIT).
