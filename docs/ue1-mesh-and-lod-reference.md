# UE1 / UT99 Mesh, LOD, and Skeletal Reference (Primary Sources)

Curated technical reference synthesized from primary Epic Games, Legend Entertainment, and Digital Extremes documentation, cross-checked against `Unrealizer` (`crates/unrealizer-core/`).

---

## 1. UE1 Vertex Mesh (`*_d.3d` and `*_a.3d`) Binary Format

Sources: Bob Berry (`UT99_Model_file_format.pdf`, 1999-02-14), Legend `3ds2unr` documentation (`3ds2unr_documentation.pdf`), and `io_u_vertex_m` (`import_unreal_3d.py` v1.3.5).

### Geometry file (`<BaseName>_d.3d`)
- **Header (`0x00..0x30`, 48 bytes total):**
  - `0x00` (`u16`): `NumPolygons` (triangle count)
  - `0x02` (`u16`): `NumVertices` (unique vertex count)
  - `0x04..0x23` (32 bytes): legacy unused fields (`BogusRot`, `BogusFrame`, `BogusNormX/Y/Z`, `FixScale`, `Unused[3]`); read by importer, safe to zero.
  - `0x24..0x2F` (12 bytes): trailing unused header padding (not referenced by UnrealEd; total header size = 48 bytes, polygons start at `0x30`).
- **Per-triangle record (`0x30 + 16*i`, 16 bytes each):**
  - `+0x00..+0x05` (`u16[3]`): `VertexIndex[3]`
  - `+0x06` (`u8`): `Type` (triangle surface/effect bitfield, see table below)
  - `+0x07` (`u8`): `Color` (legacy flat/Gouraud index, unused in modern imports)
  - `+0x08..+0x0D` (`u8[3][2]`): per-corner byte UV pairs `(U0,V0, U1,V1, U2,V2)` in `[0..255]`
  - `+0x0E` (`u8`): `TextureNum` (maps to `#exec MESHMAP SETTEXTURE MESHMAP=<m> NUM=<n> TEXTURE=<t>`)
  - `+0x0F` (`u8`): `Flags` (unused, zero)

### Triangle `Type` byte (`+0x06`) bitfield
Low nibble (`Type & 0x0F`) selects one mutually exclusive base kind; high nibble (`Type & 0xF0`) adds independent per-triangle effect bits:

| Bits | Value | Meaning | UE1 `EPolyFlags` mapping |
|---|---:|---|---|
| Low nibble | `0` | Normal one-sided | `0` |
| Low nibble | `1` | Normal two-sided | `PF_TwoSided` (`0x00000100`) |
| Low nibble | `2` | Translucent two-sided | `PF_Translucent \| PF_TwoSided` (`0x00000004 \| 0x00000100`) |
| Low nibble | `3` | Masked two-sided | `PF_Masked \| PF_TwoSided` (`0x00000002 \| 0x00000100`) |
| Low nibble | `4` | Modulated two-sided | `PF_Modulated \| PF_TwoSided` (`0x00000040 \| 0x00000100`) |
| Low nibble | `5` | AlphaBlend (labeled `_ALPHABLEND` in `io_u_vertex_m`; not part of Bob Berry's 1999 spec) | Community/v469 convention; note `0x00020000` is `PF_AlphaBlend` in v469/UT2003+ but `PF_CloudWavy` in retail UT99 v436 (`ue1_abi_469_win.h:156-157`) |
| Low nibble | `8` | Weapon attachment placeholder triangle (invisible; defines weapon mount frame) | Not drawn (`None`) |
| High bit `0x10` | `16` | Full bright / unlit | `PF_Unlit` (`0x00400000`) |
| High bit `0x20` | `32` | Flat shaded (suppresses `bMeshCurvy`) | Flat shading (`PF_Flat` / flat normals) |
| High bit `0x40` | `64` | Environment mapped (spherical/chrome reflection) | `PF_Environment` (`0x00000010`) |
| High bit `0x80` | `128` | Disable bilinear texture filtering | `PF_NoSmooth` (`0x00000800`) |

Example: `82 = 2 + 16 + 64` (`0x52`) = translucent two-sided + unlit + environment-mapped (Bob Berry's 1999 PDF printed `84` by arithmetic typo, which actually encodes modulated `4 + 16 + 64`).

### Animation file (`<BaseName>_a.3d`)
- **Header (`0x00..0x04`, 4 bytes):**
  - `0x00` (`u16`): `NumFrames`
  - `0x02` (`u16`): `FrameSize` (bytes per frame; normally `NumVertices * 4` for Unreal packed or `NumVertices * 8` for Ion Storm / Deus Ex int16, though early pre-v35 packages may pad frames up to a power-of-2 boundary).
- **Unreal packed 32-bit vertex (4 bytes/vertex):**
  - Packing formula (`3ds2unr`):
    `word = (int(v.X * 8.0) & 0x7FF) | ((int(v.Y * 8.0) & 0x7FF) << 11) | ((int(v.Z * 4.0) & 0x3FF) << 22)`
  - Unpacking: sign-extend 11-bit `X` (`/ 8.0`), 11-bit `Y` (`/ 8.0`), 10-bit `Z` (`/ 4.0`) — range `[-128.0, +127.875]` on X/Y and `[-128.0, +127.75]` on Z (256×256×256 UE1 bounding box).
- **Ion Storm / Deus Ex 64-bit vertex (8 bytes/vertex):**
  - Signed `i16` X, Y, Z divided by `256.0`, plus 2-byte pad. (`io_u_vertex_m`'s `unsign(u16 / 256)` produces the same signed values as `i16 / 256.0`, with a deliberate Y flip for Blender.)

---

## 2. UE1 Continuous Geomorph LOD (`ULodMesh`)

Source: Erik de Neve, *Unreal Geomorph Level-Of-Detail Notes* (`www.unreal.epicgames.com/data/lodtechnologynotes.htm`, May 19, 1999).

- **Compile-time collapse sequence:** `ucc make` builds a fixed edge/face collapse sequence ("geomorph") evaluating edge length and surface curvature. Smooth morphing shrinks faces asynchronously before removal while adapting UVs.
- **Global engine factor:** `UnMeshRnLod.h` defaults `MeshVertLOD = 430.f` (conservative for Unreal 1 backward compatibility; practical range `150..450`, smaller = more aggressive culling).
- **Distance scaling formula (`ZDISP` and `STRENGTH`):**
  - Fraction of vertices drawn scales with distance `Z` as `1 / (STRENGTH * max(1.0, Z - ZDISP))` (player height is ~60 UU).
- **`#exec MESH IMPORT` LOD flags:**
  - `MLOD=0|1`: disable or enable LOD (`MLOD=0` is the canonical way to preserve full detail, rather than extreme `STRENGTH`/`MINVERTS`).
  - `LODSTYLE` bitmask:
    - `1`: value curvature over edge length.
    - `2`: protect edges of double-sided polygons (e.g., CTF flags).
    - `4`: respect texture seams more (reduces UV stretching).
    - `8`: value edge length over curvature (needed for unwelded / multi-element / open meshes like UT superhealth).
    - `16`: delay collapsing translucent polygons (**caveat:** explicitly documented by Epic as broken in the v224 codebase).
  - `LODFRAME=<n>`: pick a representative animation frame (other than frame 0) when computing collapse order.
  - `LODNOTEX`: ignore texture coordinates at import (saves memory/CPU on pure environment-mapped meshes).
  - `LODOLD`: preserve original vertex order on disk and reorganize at load time (for differential binary patching of older content).
- **`#exec MESH LODPARAMS` parameters:**
  - `STRENGTH` (default `1.0`), `MINVERTS` (floor on retained vertices), `MORPH` (`0.0..1.0`, default `0.3`, useful range `0.25..0.4`), `ZDISP` (distance offset in UU).
- **Console debug commands:** `MLOD <scale>`, `MLMODE 0..4` (`0` full/`MLFIX`, `1` normal, `2` no morph, `3` ignore FOV, `4` no morph + ignore FOV), `MLFIX <0.0..1.0>`.

---

## 3. UT99 Skeletal Animation (`UtSkelAnim`, `PSK`/`PSA`, AMS, `RSkeletalMeshEx`)

Sources: Erik de Neve (`www.unreal.epicgames.com/data/UtSkelAnim.htm`), UDN *Binary Format Specifications* (`UDK _ BinaryFormatSpecifications.PDF`), Simon McVittie (*Advanced Model Support v1.10*), and `RSkeletalMeshEx`.

### `PSK` and `PSA` binary container invariants
- Built from paired `(VChunkHeader, data array)` sections where `VChunkHeader.DataCount` gives element count.
- **Struct packing invariant:** C++ structs assume MSVC 32-bit alignment (`#pragma pack(push, 4)`). Using `#pragma pack(push, 1)` breaks binary compatibility with ActorX and UnrealEd's importer.
- **Version `Typeflag` markers:**
  - `PSK` v1.0: `Typeflag <= 1999801`. Chunk order: `General -> Points (VPoint) -> Wedges (VVertex) -> Faces (VTriangle) -> Materials (VMaterial) -> Bones (VBone) -> Influences (VRawBoneInfluence)`.
  - `PSA` v1.0: `Typeflag >= 2003321` (3ds Max) or `20090127` (Maya). Chunk order: `General -> Bones (FNamedBoneBinary) -> Animations (AnimInfoBinary) -> Raw keys (VQuatAnimKey) -> Scale keys (VScaleAnimKey) -> Curve keys (VBlendCurve, Maya blendshapes)`.
- **Raw keys order (doc-vs-code conflict):** UDN prose describes `VQuatAnimKey` as per-bone tracks of `[numframes]` keys (bone-major), whereas real ActorX/Unrealizer files store raw keys **frame-major**: `key_index = (first_raw_frame + frame) * total_bones + bone` (verified in `Unrealizer` `crates/unrealizer-core/src/assets/psk.rs:644-671`). Follow frame-major order when parsing or emitting `.psa`.
- **Runtime bone matching:** Bones bind strictly by **name** between `USkeletalMesh` (`PSK`) and `UAnimation` (`PSA`). Every bone name in a skeleton must be unique (watch mirrored skeletons). Any `PSK` bone missing from the active `PSA` holds its `VBone` reference pose.

### UT99 `#exec` skeletal import & ActorX material conventions
- `#exec MESH MODELIMPORT MESH=<m> MODELFILE=MODELS\<f>.PSK LODSTYLE=8 X=0 Y=0 Z=0`
- `#exec ANIM IMPORT ANIM=<a> ANIMFILE=MODELS\<f>.PSA IMPORTSEQS=1 COMPRESS=0.9 MAXKEYS=9999999`
- `#exec ANIM DIGEST ANIM=<a> [VERBOSE]` (`ANIM DIGEST` is required to compress tracks into key tracks; static tracks collapse to 1 key; optional `VERBOSE` logs extra detail to `UCC.log`; `#exec ANIM NOTIFY` must appear **after** `ANIM DIGEST`).
- `#exec MESH DEFAULTANIM MESH=<m> ANIM=<a>` (compile-time link; runtime alternative is `LinkSkelAnim(Animation'...')`).
- **Visibility bounds caveat:** Unlike vertex meshes (which bound all frames), UE1 skeletal visibility bounds come from the reference pose scaled outward; animations straying far from root flicker unless overridden with `#exec MESH BOUNDINGBOX MESH=<m> XMIN=.. YMIN=.. ZMIN=.. XMAX=.. YMAX=.. ZMAX=..`.
- **Weapon attachment bone:** Replaces the `.3d` weapon triangle via `#exec MESH WEAPONATTACH MESH=<m> BONE="<name>"` and `#exec MESH WEAPONPOSITION MESH=<m> YAW=.. PITCH=.. ROLL=.. X=.. Y=.. Z=..`.
- **ActorX multi/sub material name tokens:** `skinXX` (`skin00`, `skin01`, ... forces deterministic `MultiSkins` order), `twosided`, `modul`, `mask`, `envir` / `mirro` (environment mapped), `nosmo` (`PF_NoSmooth`), `unlit`, `trans` (translucent).
- **Console debug commands:** `stat anim`, `rend bone` (wireframe bones), `rend blend` (vertex weight count color-coding: green=1, red=2, pink=3, light blue=4, white=5+), `RMODE 1` (wireframe; `rend wire` disabled in retail to prevent cheating).
- **UT99 community skeletal extensions:**
  - *Advanced Model Support v1.10* (`AMS`, requires UT v436+) bundles Epic's UT PS2 Male/Female skeletal animations so custom skeletal characters do not require Bonus Pack 4.
  - `RSkeletalMeshEx` exposes native UT99 C++ bone query/transform helpers (`GetBoneLocation`, `GetBoneRotation`, `BoneExists`, `GetNumBones`, `GetBoneNameByIndex`, `GetBoneIndex`).

---

## 4. UT99 & UT2003/UT2004 Official Character Animation Semantics

### UT99 player animation contract (`Unreal Tournament Animation List.PDF`)
- The authoring guide notes it is important to include **every** listed sequence name (the table's `Replace with` column gives authoring advice on which sequence to reuse/duplicate when skipping unique animation work; it does **not** describe an automatic runtime engine fallback).
- Core required sequences: `RunLgFr`, `WalkLgFr`, `StillLgFr`, `StillSmFr`, `StillFrRp`, 1-frame hit reactions (`HeadHit`, `GutHit`, `LeftHit`, `RightHit`), 1-frame aim poses (`AimDnLg`, `AimUpLg`), `Breath1L`, `DuckWlkL`, 1-frame `JumpLgFr`/`LandLgFr`, `SwimLg`, `TreadLg`, `Wave`, `Victory1`, `Chat1`, 1-frame `DodgeB`/`DodgeF`/`DodgeL`/`DodgeR`, `BackRun`, `StrafeL`, `StrafeR`, repeater deaths (`Dead9`, `Dead9B`), death sequences (`Dead1..Dead4`, `Dead7`, `Dead8`, `Dead11`), and 1-frame resting death poses (`DeathEnd`, `DeathEnd2`, `DeathEnd3`).
- Author-side reuse recommendations from the table: `RunSm -> RunLg -> RunLgFr`, `Breath1 -> Breath1L`, `TurnLg`/`TurnSm` from the first few frames of `WalkLgFr`/`WalkSmFr`.

### Digital Extremes UT2003 / UT2004 all-species skeleton notes (`UT2k3_Skeletons.txt`)
Covers the five official DE rigs (`Alien`, `Bot`, `HumanFemale`, `HumanMale`, `Juggernaught`):
- **Hard-coded upper-spine POV control:** All five skeletons use engine-driven upper-torso spine aiming linked to 1st-person POV across crouches, runs, walks, weapon firing, turning, and weapon idles. Because the engine blends upper/lower channels dynamically, DE intentionally **did not keyframe the Biped COM / root node** on those animations.
- **Unused / questionable sequences:**
  - Explicitly unnecessary in the final game: `*SlideB`, `*SlideF`, `*SlideL`, `*SlideR` (abandoned run-blending experiment).
  - Replaced in UC by `Gesture_Taunt*`: `*idle_taunt01`.
  - Marked `"redundant?"` by DE (verify per target skeleton before omitting): `*RunF_cjs`, `*RunF_new`, `*RunL_new`, `*RunR_new`.
- **Jump & dodge flow:** Jumps are authored continuously and split into `Jump*_Takeoff`, `Jump*_Mid`, and `Jump*_Land`; dodges, double-jumps, and wall-dodges transition into and out of the jump states.
- **Death sequences:** Only visible when Karma ragdoll physics is disabled.
- **DE Max-to-Unreal conversion constants:** Unreal scale = `0.4 × Max` (`Max = 2.5 × Unreal`); `Unreal World Origin = Max + 90° Z`; `360° = 65536` (`90° = 16384`); jump height `60 UU`, double-jump `130 UU`.

---

## 5. Actionable Findings Verified Against `Unrealizer`

Checked directly against `~/Projects/Unrealizer/crates/unrealizer-core/` (2026-12-29):

1. **Missing `.3d` high-nibble flags in `vertex_mesh.rs` (`src/assets/ue1/vertex_mesh.rs:64-75`):**
   - `poly_flags_for_type(tri_type)` currently maps low nibble `1..4`, `8` (weapon triangle), and `0x10` (`PF_UNLIT`), but drops:
     - `0x20` (flat shading / suppress `bMeshCurvy`),
     - `0x40` (`PF_Environment = 0x0000_0010`),
     - `0x80` (`PF_NoSmooth = 0x0000_0800`),
     - and community/OldUnreal low nibble `5` (`_ALPHABLEND`, inferred mapping — verify against OldUnreal/227 `.3d` samples before adopting, since `0x00020000` is `PF_CloudWavy` in retail v436).
2. **Pre-v35/Unrealfile `tri_type` decode hypothesis (`src/assets/ue1/mesh.rs:677-705`):**
   - `read_early_1997_tri()` currently matches exact `tri_type` (`2 => PF_TRANSLUCENT`, `3 => PF_MASKED | PF_TWO_SIDED`) against a 1997 `EMeshTriFlags` enum comment. Whether real pre-v35/Unrealfile meshes also carry the 1999 low/high-nibble bitfield (`1`, `4`, `0x10..0x80`) is a hypothesis — inspect real v35 samples before changing the decoder.
3. **Missing `PF_ENVIRONMENT` and `PF_NO_SMOOTH` in PBR translation (`src/ir/material.rs:198-205`):**
   - `ir/material.rs` defines `PF_MASKED`, `PF_TRANSLUCENT`, `PF_MODULATED`, `PF_TWO_SIDED`, `PF_ALPHA_BLEND`, and `PF_UNLIT`, but lacks `PF_ENVIRONMENT` (`0x0000_0010`, useful for chrome/metallic roughness hints on UE1 env-mapped polys) and `PF_NO_SMOOTH` (`0x0000_0800`, nearest-neighbor sampler hint in glTF/viewer).
4. **Weapon attachment placeholder triangle (`tri_type == 8`):**
   - Both `vertex_mesh.rs:70` and `mesh.rs:689` cleanly discard it from drawable geometry; keeping its triangle vertices/normal as optional metadata would expose native UE1 weapon mount sockets for vertex-mesh characters.
