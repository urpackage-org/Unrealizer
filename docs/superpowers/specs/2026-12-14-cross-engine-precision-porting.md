# Cross-Engine Mathematical Precision Character Porting (UE1–UE5)

**Date:** 2026-12-14  
**Status:** Draft Specification (Ready for 5-Engine Pilot)  
**Scope:** Apply the mathematical primitives validated in `convert::vertex_to_skeletal` (`v0.3.29`) to skeletal-to-skeletal and vertex-to-skeletal character porting across **UE1, UE2, UE3, UE4, and UE5** in `unrealizer-core`.

---

## 1. Problem & Goal

Unrealizer's `ut2004_port` pipeline currently achieves strong playable results on UT99, UC1, UC2, Unreal II, and UT3, while UE4 and UE5 are only supported for static bind-pose part swapping in `mixer::retarget`. Across all five engines, accuracy currently depends on per-game heuristics:

- **UE1 (`ut99.rs`)**: Uses legacy geodesic + capsule-distance skinning (`1/(d+1.5)^3`) and copies stock rotations verbatim rather than using the newly validated `convert::vertex_to_skeletal` solver.
- **UE2 (`motion.rs`, `calibrate.rs`)**: High-accuracy basis conjugation (`retarget_clip_basis_conjugated`) and `SetTwistLook` alignment (`align_bip01_twist_basis`) are hardcoded to `Bip01 *` naming; non-Biped rigs (`nf_b_*`, `sk_b_*`, `K_Nali`) fall back to 2-bone segment swing that drops forearm twist, finger curl, and clavicle motion. Split heads mount rigidly without neck-seam blending.
- **UE3 (`adapters.rs`, `motion.rs`)**: `b_*` rigs lack `same_rig_family` basis alignment; `b_LeftArmRoll`/`b_RightArmRoll` stay frozen at rest during retargeted clips; `verify::check_weapon_grip` skips `barrel_dot` completely on non-Biped rigs.
- **UE4 & UE5**: Not wired into `ut2004_port` at all. Missing `SourceGame::Ue4`/`Ue5` adapters, `BindConvention::Standard -> LegacyUnreal` quaternion conversion in `pose::fk`, cm-to-UU scale calibration, 8-to-4 bone weight folding, and UE5 twist/corrective/IK bone collapse.

**Goal:** Build one **shared, engine-agnostic mathematical precision core** (`convert::precision_retarget`) on top of `convert::vertex_to_skeletal`, wire UE4 and UE5 into `ut2004_port`, upgrade UE1–UE3, and prove it on **one real character per engine (UE1, UE2, UE3, UE4, UE5)** with hard quantitative gates and visual renders before rolling out to full rosters.

**Non-Destructive Constraint:** Do not discard or regress any existing WIP edits in `crates/unrealizer-core/src/ut2004_port/{adapters,calibrate,motion,port}.rs`. Build the precision solver as a clean, testable module integrated through explicit entry points.

---

## 2. Reusable Mathematical Foundation (Already Built in `v0.3.29`)

Directly reuse from `unrealizer_core::convert::vertex_to_skeletal`:

| Primitive | Source Module | Role in Cross-Engine Porting |
|---|---|---|
| `WeldedMesh` | `weld.rs` | Spatial-hash seam welding (`<= 1e-4 UU`) so UV/material seams always share identical weights and never tear. |
| `fit_rigid_horn_opt`, `fit_similarity_horn_opt` | `procrustes.rs` | Exact 3D Horn SVD/quaternion alignment for global scale, facing, landmark frames, and weapon-grip basis. |
| `fit_rotation_horn_pinned` | `procrustes.rs` | Pinned-joint rotation solver under strict constant bone lengths (UT2004 `GameReady` constraint). |
| `solve_joint_center_with_prior` | `procrustes.rs` | Multi-frame articulated pivot estimation for foreign-rig clips and joint-center calibration. |
| `detect_legacy_unreal_convention`, `eval_fk_with_convention` | `procrustes.rs` | Unified FK supporting both `LegacyUnreal` (UE1–UE3, `b > 0` conjugated) and `Standard` (UE4/UE5) skeletons. |
| `enforce_quat_continuity` | `procrustes.rs` | Sign-continuity (`qdot >= 0`) and loop-seam hygiene with zero 360° flips. |
| `fit_with_reference_rig` | `ref_fit.rs` | Slot+UV barycentric + 3D correspondence, hierarchical bone collapse, L/R hemisphere guards, top-K pruning. |
| `optimize_ssdr` | `ssdr.rs` | Alternating bone-transform + simplex-projected NNLS weight optimization + optional `Aux_*` helper bones (glTF). |
| `SkeletalBakeReport`, `evaluate_bake_report` | `metrics.rs` | Quantitative vertex RMSE/P95/max (`UU` & `% H`), `max_edge_stretch`, `flip_count`, `cross_limb_violations`. |

---

## 3. Unified 4-Stage Precision Architecture

New module: `crates/unrealizer-core/src/convert/precision_retarget/`

```
Source Asset (UE1 / UE2 / UE3 / UE4 / UE5)
       │
       ▼
Stage A: Normalize & Weld
  - Auto-detect BindConvention (LegacyUnreal vs Standard)
  - Seam-weld vertices (WeldedMesh, eps = 1e-4 UU)
  - Landmark Horn similarity -> target height, facing yaw, floor_z
       │
       ▼
Stage B: Precision Rig & Weight Transfer (2 Modes)
  ├─ Mode B1 (Re-skin onto Target Skeleton T: UE1 vertex, UE4/UE5 static/few-clip)
  │    - Hierarchical bone collapse (100+ UE4/5 bones -> target skeleton)
  │    - L/R hemisphere guard (0 cross-limb bleed)
  │    - Pinned-joint bind-pose deformation (A-pose/T-pose -> target bind pose)
  │    - Simplex-projected NNLS weight refinement + top-4 pruning + seam sync
  └─ Mode B2 (Preserve Source Skeleton S: UE2/UE3/UE4/UE5 native-anim rigs)
       - Generalized SO(3) similarity alignment on spine/neck/head/weapon bones
       - Neck/head seam weld + weight blend for split-head characters
       │
       ▼
Stage C: Surface-Guided Motion Retargeting (Constant Bone Lengths)
  - Per-frame pinned-joint Horn rotation fitting against world-space pose/landmarks
  - Automatic axial roll distribution onto *Roll* / *Twist* bones
  - Universal weapon-grip & two-bone IK support-hand solver (all rig families)
  - Quaternion continuity + loop closure + LegacyUnreal b > 0 export convention
       │
       ▼
Stage D: Unified Quantitative Precision Gate
  - Vertex RMSE & P95 (% H), max_edge_stretch, flip_count == 0
  - cross_limb_violations == 0, seam_tear_max <= 1e-4 UU
  - barrel_dot >= 0.90 (all rig families, not just Biped)
  - All existing verify.rs gates (scale, ground, vehicles, foot_slide, roundtrip)
```

### 3.1 Mode Selection Rules
- **Mode B1 (Re-skin onto Target Stock Skeleton)** is default when:
  - Source is an unrigged vertex mesh (UE1 `LodMesh`/`Mesh`) without a paired native skeleton, OR
  - Source is a UE4/UE5 character whose native package has fewer than `MIN_NATIVE_CORE_SLOTS` (e.g., `< 6` usable locomotion/combat clips) so it should wear stock UT2004 animations directly with zero animation gaps.
- **Mode B2 (Preserve Source Skeleton + Retarget Missing Slots)** is default when:
  - Source has a rich native animation set (UC1, UC2, Unreal II, UT3, or a full-animation UE4/UE5 character) and needs missing UT2004 slots (`Vehicle_Driving`, hit flinches, taunts, weapon holds) synthesized cleanly onto its own skeleton.

### 3.2 Twist & Roll Bone Distribution (Fixing Frozen Roll Bones in UE2/UE3/UE4/UE5)
When retargeting onto a skeleton with forearm or upper-arm roll bones (`b_LeftArmRoll`, `b_RightArmRoll`, `lowerarm_twist_01_l/r`, `upperarm_twist_01_l/r`):
1. Decompose the solved distal joint's local rotation into **swing × twist** around the bone's primary axis (`normalize(child_pos - parent_pos)`).
2. Route `50%` of the axial twist to the roll/twist bone and keep the remaining `50%` on the parent/wrist joint.
3. Preserve exact distal world transform so hand grip and weapon alignment do not drift by even `0.01 UU`.

### 3.3 Honest Engine Limits (UT2004 `.ukx` Target vs glTF 2.0 Target)
| Feature | UT2004 Target (`.ukx` / `.psk` / `.psa`) | glTF 2.0 Target (`.glb` / `.gltf`) |
|---|---|---|
| Max weights / vertex | Hard cap `4` (renormalized, seam-synced) | `4` (`GameReady`) or `8` |
| Bone translation / scale tracks | Rotations only (constant bone lengths, root translation only) | Full `GameReady` / `HighFidelity` (SSDR) |
| Morph targets / residual correction | Not supported by UT2004 `SkeletalMesh` | `Lossless` pre-skinning morphs (`0.000 UU` error) |
| Extra parts (capes, skirts, facial rigs) | Folded onto nearest body bone (Mode B1) or kept with custom `.psa` tracks (Mode B2) | Preserved natively or via `Aux_*` SSDR bones |

---

## 4. Per-Engine Upgrades

### 4.1 UE1 (UT99 / Unreal 1)
- Route `ut99.rs` vertex-animated meshes through `convert::vertex_to_skeletal::bake_character_with_reference_rig` (when a PS2 reference exists) or `bake_character_vertex_to_skeletal` (`GameReady` preset) instead of legacy capsule/geodesic skinning.
- Map the resulting clean skeleton/weights onto the UT2004 archetype via Mode B1 (or keep baked tracks if `--keep-vertex-motion` is requested).

### 4.2 UE2 (UT2004 / UC2 / Unreal II)
- Replace `Bip01`-only checks in `retarget_clip_basis_conjugated` and `align_bip01_twist_basis` with canonical-bone lookup (`RigMap` + `verify::classify_bone`) + Stage C pinned-joint fitting so non-Biped rigs (`nf_b_*`, `sk_b_*`, `K_Nali`) get full forearm twist, clavicle motion, and accurate weapon holds.
- Add optional neck-seam weld + 1-ring weight blending when mounting split heads (`mount_u2_head_onto_body`, UC2 head+body pairs).

### 4.3 UE3 (UT3 / UDK)
- Apply Stage C pinned-joint motion fitting + Section 3.2 roll distribution to `b_*` rigs (`b_LeftArmRoll`, `b_RightArmRoll`, digitigrade `b_*LegCannon` hocks).
- Compute exact `Bone_weapon` / `ut_righthand` frame on `b_*` rigs via Horn rigid alignment to the stock weapon grip and enable `barrel_dot` verification unconditionally.

### 4.4 UE4 (New `SourceGame::Ue4`)
- Add `adapters::load_ue4_source` wrapping `convert::character::load_ue45_closure`.
- Detect `BindConvention::Standard` and convert to `LegacyUnreal` (`b > 0` conjugation) before UT2004 calibration.
- Scale from UE4 centimeters (`~180 cm`) to UT2004 standing height (`~91.5 UU`) via landmark Horn similarity.
- Fold 8-bone influences and extra twist/IK bones down to UT2004's 4-bone stock archetype via Mode B1 (or preserve native clips via Mode B2 when full locomotion clips exist).

### 4.5 UE5 (New `SourceGame::Ue5`)
- Add `adapters::load_ue5_source` sharing the UE45 loader with extended UE5 skeleton mappings (`pelvis`, `spine_01..05`, `clavicle_l/r`, `upperarm_l/r`, `lowerarm_l/r`, `hand_l/r`, `thigh_l/r`, `calf_l/r`, `foot_l/r`, `ball_l/r`, plus `nf_b_*` and `twist_*` / `ik_*` / `metacarpal_*` collapse rules).
- Lift or make configurable the `UE45_AUTO_ANIMATIONS = 8` cap when explicitly porting a full UE5 animation folder.

---

## 5. Phase 1 Pilot — One Real Character Per Engine

Before switching global defaults, implement `convert::precision_retarget` and run an automated **5-Engine Pilot Benchmark** (`cargo test -p unrealizer-core --test precision_port_pilot -- --nocapture`) plus visual proof renders on **one real local character per engine**:

| Engine | Pilot Character | Local Asset Path | Target UT2004 Archetype | Primary Proof Focus |
|---|---|---|---|---|
| **UE1** | UT99 `marine` (`UPak`) | `test-assets/ue1/UPak.u` (`marine`) | `HumanMaleA` / `HumanFemaleA` | `vertex_to_skeletal` (`GameReady`) replacing legacy capsule skinning; 0 seam tears, 0 cross-limb leaks |
| **UE2** | UC2 `Lauren` (`nf_b_*`) | `test-assets/K_Female.ukx` (`lauren_body`) + `T_CharacterSkins.utx` | `HumanFemaleA` | Non-Biped `nf_b_*` precision retargeting + forearm twist + weapon grip `barrel_dot` |
| **UE3** | UT3 `Krall` (`b_*`) | `test-assets/CH_Krall_Cine.upk` | `SkaarjAnims` / `HumanMaleA` | Non-Biped digitigrade `b_*` rig + `b_*ArmRoll` twist + `barrel_dot` gate |
| **UE4** | Code Vein `SK_Inner_Female1` | `test-assets/ue4/cooked/CodeVein/SK_Inner_Female1.uasset` | `HumanFemaleA` | First UE4→UT2004 port: `Standard->LegacyUnreal`, cm→UU scale, 8→4 weight folding, Mode B1 bind-pose fit |
| **UE5** | UE5.7 `female_common` | `test-assets/ue5/female_common.uasset` + `female_common_Skeleton.uasset` | `HumanFemaleA` | First UE5→UT2004 port: UE5 bone collapse (`nf_b_*`/twist), Mode B1 bind-pose fit, stock UT2004 animations |

*(Optional UE4 animation follow-up: `SK_Infil1_Proto.uasset` on NAS archive for Mode B2 UE4 `AnimSequence` retargeting.)*

### 5.1 Pilot Acceptance Gates (Every Character Must Pass)

| Metric | Pass Gate | Hard Fail |
|---|---|---|
| Inverted / flipped triangles (`flip_count`) | `0` | `> 0` |
| Cross-limb weight violations | `0` | `> 0` |
| UV seam tear max delta | `<= 1e-4 UU` | `> 0.05 UU` |
| Max edge stretch ratio (`Idle_Rifle`, `RunF`, `Vehicle_Driving`) | `<= 1.25` | `> 1.50` |
| Standing scale & floor contact (`verify.rs`) | `Pass` | `Fail` |
| Weapon grip position & `barrel_dot` (all 5 engines) | `<= 6% H`, `dot >= 0.90` | `> 12% H` or `dot < 0.70` |
| Quaternion continuity & loop seam | `0` flips, `<= 15°` seam | Any flip or `> 45°` seam |
| Visual inspection (3-pose contact sheet per engine) | No twisted wrists, pinched shoulders, floating feet, or torn seams | Visible rigging defect |

---

## 6. Delivery Plan

1. **Step 1 — Shared Precision Retarget Core (`convert/precision_retarget/`):**
   - Implement `convention.rs` (`BindConvention` + unified FK), `collapse.rs` (UE1–UE5 canonical mapping + hierarchical bone collapse + L/R guard), `rebind.rs` (Mode B1 bind-pose Procrustes deformation + NNLS 4-bone weight folding + seam sync), `motion_fit.rs` (Mode B2 pinned-joint rotation fitting + swing-twist roll distribution + universal weapon-grip solver), and `gate.rs` (unified quantitative metrics).
2. **Step 2 — Wire UE4 & UE5 Adapters + Upgrade UE1/UE2/UE3 Entry Points:**
   - Add `SourceGame::Ue4` and `SourceGame::Ue5` in `adapters.rs` (non-destructively alongside existing WIP).
   - Add an opt-in precision flag/path first so existing tests stay 100% green while we benchmark all 5 pilot characters side by side.
3. **Step 3 — Run 5-Engine Pilot Benchmark + Visual Proof Renders:**
   - Run `precision_port_pilot` on all 5 engines (UE1, UE2, UE3, UE4, UE5).
   - Render a 5-engine visual proof contact sheet (`Idle_Rifle`, `RunF`, `Vehicle_Driving`) and compare before/after metrics.
4. **Step 4 — Cross-Family Review, Promote Default, & Canon Sync:**
   - Cross-family review (Claude / Codex / Gemini), promote precision solver to default once all 5 pilots pass every gate, and sync new findings into `docs/findings.md` and `unreal_canon`.
