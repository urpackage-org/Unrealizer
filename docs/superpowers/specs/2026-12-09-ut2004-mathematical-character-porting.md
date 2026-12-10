# Mathematical UT2004 Character Porting Pipeline (UT99, Unreal II, UC1, UC2, UT3)

**Date:** 2026-12-09
**Status:** Phase 1 in implementation (`feat/ut2004-port-core`)
**Scope:** Turn Unrealizer into a self-verifying, mathematically grounded character porting engine from UT99/Unreal 1, Unreal II/U2XMP, UC1, UC2, and UT3 into Unreal Tournament 2004 (`.ukx`, `.utx`, `.uax`, `.u`, `.ka`, `.int`, `.upl`).

---

## 1. Goal & Honesty Contract

Replace five duplicated, game-specific Python porting script stacks with **one shared UT2004 Mathematical Calibration & Verification Engine** inside `unrealizer-core`, fed by **five thin per-game source adapters** and verified automatically against live stock UT2004 baselines (`portcheck` math folded directly into Unrealizer).

### Exact vs. Optimal-Approximation Boundary

Unrealizer never claims a lossy approximation is lossless. Every conversion stage states its exact mathematical category and reports measured residuals:

| Category | Property | Mathematical Guarantee |
|---|---|---|
| **Exact (zero error)** | Axes, handedness, CW `.psk` winding, child FK quaternion transpose (`quat_to_mat.T`), `.psa` root `ParentIndex = 0` | Closed-form algebraic identity |
| **Exact (zero error)** | Standing height (`~91–92 UU` human / `~93.8 UU` Skaarj) & idle floor contact via `MESH SCALE` / `MESH ORIGIN` | Closed-form linear solve on posed vertices |
| **Exact (zero error)** | Right-hand `Bone_weapon` and akimbo `'bip01 l hand'` basis in `Idle_Rifle[0]` | Exact SO(3) basis alignment (`dot = 1.000` vs stock Malcolm) |
| **Exact (zero error)** | Quaternion continuity & closed loop seams | Antipodal hemisphere alignment (`dot >= 0`), `0` pops |
| **Exact (zero error)** | Post-`ucc` `FMeshMaterial.TextureIndex` routing (`0..N-1`), lowercase Karma `.ka` bone IDs, `Menu=""`, retail 3369 import safety | Deterministic binary/text invariants |
| **Exact (within ±2 dB)** | Voice/effort/footstep loudness & true-peak | ITU BS.1770-4 loudness + 48-tap Kaiser-sinc true-peak + OpenAL roll-off compensation |
| **Optimal approximation** | UT99/U1 legacy vertex meshes (no bones) | Kabsch rigid-cluster bone fit + least-squares joint centers + 4-influence convex LS weights (~0.5 UU mean error across 700 frames); PS2/BP4 skeletal UT99 has 0 fit error |
| **Optimal approximation** | Non-human limb lengths in vehicles (`Vehicle_Driving`) & two-hand rifle holds | Rest-relative world-delta retargeting + two-bone IK with chest-relative elbow/knee poles |
| **Optimal approximation** | Locomotion foot-slide & mocap jitter | Stride/rate match to UT2004 speeds (`440`/`176 UU/s`) + phase alignment + zero-phase upper-body low-pass + smooth floor lift |
| **Optimal approximation** | Modern normal/spec/emissive materials in UE2 fixed-function renderer | Aberiu offline light/AO/cavity bake + view-locked env highlight map + 4-team chroma shift + UTComp-safe `FinalBlend`/`Shader`/`Combiner` wrappers |

---

## 2. Four-Stage Architecture

```text
Source Game Install / Package / Recipe
  (UT99 / U1 | Unreal II / XMP | UC1 | UC2 | UT3)
        │
        ▼  Stage 1: Per-Game Source Adapter (5 thin adapters -> normalized IrCharacter bundle)
        │    - ut99: PS2/BP4 skeletal OR UE1 vertex-cluster rig fit + weapon triangle + P8 mask
        │    - u2:   Golem .gem + exact C=[[0,1,0],[0,0,1],[1,0,0]] re-base + LG stance + GemMaterials truth
        │    - uc1:  XBoxGame.umd unpack + v119 names/mips + stock UT2004 diff mode
        │    - uc2:  v140-151 flex tracks + T_CharacterSkins + akimbo ATTACHNAME + menu hair overlay
        │    - ut3:  DefaultCustomChar.ini modular assembly + 2048 atlas + DX -Y normal + R-only _E01 + cloth binds
        │
        ▼  Stage 2: Shared UT2004 Math Engine (`unrealizer_core::ut2004_port`)
        │    - pose.rs:      Exact UE2 FK, PawnXf, LBS skinning, bounds, floor_z
        │    - calibrate.rs: Scale/floor solve, grounded clip lift, quat continuity/seams,
        │                    Bone_weapon + akimbo basis solve, Karma .ka bone-ID sanitizer
        │    - gait/ik:      Stride rate, phase alignment, zero-phase smoothing, 2-bone IK, foot notifies (Phase 2-3)
        │    - materials:    2-slot Body/Face consolidation, 4-team _0.._3, UTComp wrappers, optional Cycles bake
        │    - audio:        22050 Hz mono PCM16, BS.1770 loudness, 48-tap Kaiser-sinc peak -> .uax
        │
        ▼  Stage 3: Native UT2004 Packager (`unrealizer_core::games::ut2004`)
        │    - Split packages (.ukx, .utx, .uax, .u, lowercase .ka, .int, .upl with Menu="")
        │    - Sandboxed `ucc make` + immediate `patch_compiled_skeletal_mesh_material_indices`
        │    - Static retail 3369 import gate (rejects OldUnreal-only leaks like PlayerSounds2)
        │
        ▼  Stage 4: Built-In Mathematical Proof Gate (`unrealizer verify-ut2004`)
             - Live baseline measured from installed stock UT2004 (never hard-coded)
             - Standing height, floor contact, weapon grip, vehicle seat, animation seams/pops,
               FMeshMaterial identity, UPL Menu/collision rules, and retail 3369 imports
             - Machine-readable JSON report + concise PASS/FAIL scorecard
```

---

## 3. Per-Game Adapter Specifications

### 3.1 UT99 / Unreal 1 (`ut99`)
- **Skeletal route (preferred — PS2 ActorX drop & Bonus Pack 4 `SkeletalChars.u`):** Real Biped skeletons, zero fitting error. Move wedge material IDs to faces, trim 31-char space-padded bone names, import raw PS2 ActorX without Y-mirroring, and solve `MESH SCALE` (~0.3443 for ~265-unit PS2 bodies -> 91.5 UU).
- **Vertex route (PC `LodMesh` without skeletal source — Nali, WarCow, Unreal 1):** Unpack signed 11/11/10-bit coords with `MeshScale` and `RotOrigin`, weld wedges across all frames, read `SpecialVerts`/`SpecialFaces` weapon triangle (`v0->v1` forward, `v2->v0` up) for per-frame `Bone_weapon`, and solve Kabsch rigid-cluster bone transforms + least-squares parent/child joints + 4-influence convex least-squares skin weights onto UT2004's 26-bone Biped.
- **Textures:** Palette index `0` cutout mask; double faces for two-sided polygons; preserve native 4-team skins (`_0.._3`).

### 3.2 Unreal II: The Awakening / U2XMP (`unreal2`)
- **Native reads:** Golem `.gem` blueprints (never id `0` `_Common`), companion `*Anims.gem` via `GemScripts`, and v110 `.utx` textures (skipping the 1 extra pre-mip byte). Use `.gem` `GemMaterials` slot order + `.u` `Skins[]` defaults as material truth.
- **Exact basis re-base:** Constant `C = [[0,1,0],[0,0,1],[1,0,0]]` (`W_stock = W_golem @ C`) and rename `Merc *` -> `Bip01 *` so stock `xPawn` aim twists and `Human.ka` Karma ragdolls work natively.
- **Stance, mounts & motion:** Select `LG` stance for UT2004 rifles, mount detached helmets/heads by head bind translation only (no double rotation), apply zero-phase upper-body low-pass + smooth floor lift + gait speed match + two-bone IK holds/seats, and keep diffuse-alpha spec masks `CHANNEL_PACKED`.

### 3.3 Unreal Championship 1 (`uc1`)
- **Native reads:** Unpack `System/XBoxGame.umd` directly (plain UMOD with uncompressed v119/30 packages; skip `.lin` caches), read custom `u16` name entries, and skip stripped top texture mips.
- **Diff mode:** Compare meshes, skins, and sequences against installed UT2004 to support either full-character porting or delta-only extraction (e.g., `Hebeny` / `EgyptFemaleAHeadB`, glossy shaders, gibs, and the 11–15 extra UC1 animations).

### 3.4 Unreal Championship 2 (`uc2`)
- **Native reads:** v140–151 `.ukx` (`int32` indices from v145, `UseObject` tags from v148, `int16` package refs from v150), 48-bit flex-track animations from v147, and `T_CharacterSkins.utx` matched by mesh name.
- **Sockets & menu quirks:** Preserve native scale (~208–241 UU), bind `#exec MESH ATTACHNAME ... TAG="bip01 l hand"` on the real left-hand bone for akimbo Assault Rifles (`OffhandActor` applies `Roll=32768`), copy secondary hair/cable motion onto menu preview idle clips (`SpinnyWeap`), and ensure `FinalBlend.AlphaTest` uses a dedicated opacity mask (`AO_Use_Mask`) rather than specular-mask diffuse alpha.

### 3.5 Unreal Tournament 3 (`ut3`)
- **Modular assembly:** Parse `DefaultCustomChar.ini` recipes (expanding `XShoPad` -> `LShoPad` + `RShoPad`), assemble onto master `UT3Human`/`UT3Krall` skeletons (recovering bind poses from `.psk`, never `umodel` `.psa`), route multi-material bare-skin triangles onto Head slot `1`, apply head skin-tone swaps (`_SK1.._SK3`), and pack `2048x2048` Body/Head atlases.
- **Materials & rig:** Invert DirectX `-Y` normal green (`1 - G`), wrap UVs modulo `1.0`, extract `R`-only emissive on Necris/Corrupt `_E01` maps (`non_r_mask > 0.03`), append the 16 UT2004 alias bones, initialize unkeyed PhysX cloth/hair bones to bind translation + driven sway, compute per-character ground lift (no UT2004 foot IK), retime fast UT3 one-shots to stock durations, and omit `SkeletonMesh` on robots.

---

## 4. Phased Implementation Plan

### Phase 1 — Shared UT2004 Math Core & Built-In Verifier *(this branch: `feat/ut2004-port-core`)*
1. Expose `IrCharacter.external_animation` and `ue2::read_animation_set` in `unrealizer-core` so external `MeshAnimation` links resolve cleanly across `.ukx` packages.
2. Add `unrealizer_core::ut2004_port`:
   - `pose.rs`: UE2 FK, `PawnXf`, LBS skinning, bounds, `floor_z`, quaternion & rotator math.
   - `calibrate.rs`: `enforce_quat_continuity_and_seams`, `solve_scale_and_floor`, `floor_grounded_sequence`, `solve_weapon_and_akimbo_basis`, `lowercase_karma_bone_ids`.
   - `upl.rs`: `.upl` parser & validator (`Menu=""` retail 3369 lock check, `DefaultName` collision check, required fields).
   - `verify.rs`: `verify_skeletal_mesh_materials`, `check_retail_3369_imports`, `verify_character_against_stock`, and `PortVerifyReport` (height, floor, weapon, vehicle seat, quat pops/seams, material routing, UPL hygiene, retail 3369 imports).
3. Add `unrealizer verify-ut2004` CLI subcommand (with `--ut2004`, `--mesh`, `--anim`, `--json`, `--strict`) and `unrealizer patch-ut2004-materials` CLI helper.
4. Full unit tests + real-game stock UT2004 self-calibration verification test.

### Phase 2 — First End-to-End Game Adapter (UC1 / UC2)
- Implement `unrealizer port <source> --to ut2004` for UC1 and UC2 characters using Stage 2 math calibration + Stage 3 packager + Stage 4 automatic verification gate.

### Phase 3 — Unreal II & UT3 Adapters + Motion/IK/Material Engine
- Add Golem `C`-matrix re-base, zero-phase mocap filter, gait stride/rate matcher, two-bone IK (weapon holds & `Vehicle_Driving`), footstep notify detector, and UT3 modular recipe assembler + optional Cycles/software normal-AO bake bridge.

### Phase 4 — UT99 Adapter (PS2 Skeletal + Vertex-to-Bone Solver)
- Add PS2/BP4 skeletal cleaner and native Rust Kabsch rigid-cluster bone fitting + convex least-squares skinning + UE1 weapon-triangle solver.

### Phase 5 — Audio Loudness, Karma `.ka` Builder, UTComp Material Gen & Pack Recipes
- Add BS.1770 + 48-tap Kaiser-sinc audio matcher (`-> .uax`), `.ka` generator, UTComp-safe shader generator, and multi-character pack recipe mode.
