# Vertex Animation to Skeletal Animation Conversion (UT99 PS2 Reference-Calibrated)

**Date:** 2026-12-14
**Status:** Draft specification (awaiting owner approval)
**Scope:** Add a mathematically grounded, general-purpose **Vertex Animation → Skeletal Animation** converter to `unrealizer-core`, calibrated and proven against Epic's paired **UT99 PC (`LodMesh`) ↔ UT99 PS2 (`.PSK`/`.PSA`)** ground-truth characters, and usable across all UE1 vertex-animated assets (glTF, FBX, ActorX `.psk`/`.psa`, UT2004 ports, and UE4/UE5).

---

## 1. Goal & Honesty Contract

Today, Unrealizer reads UE1 vertex-animated meshes (`LodMesh`, `Mesh`, loose `.3d`/`.mac`, 1995 `UNREAL.UNR`) as a single root bone plus hundreds of per-frame morph targets (`IrMorphTarget`), and `ut2004_port/ut99.rs` discards PC vertex animations in favor of either copying PS2 `.PSA` clips (for 4 BotPack humans + Skaarj) or retargeting stock UT2004 animations onto a single standing frame.

This feature adds a reusable **`unrealizer_core::convert::vertex_to_skeletal`** engine that turns any vertex-animated `IrSkeletalMesh` (`vertices` + `morph_targets` + `morph_sequences`) into a true rigged `IrCharacter` (`IrSkeleton` + normalized skin weights + per-sequence `IrAnimSequence` bone tracks), preserving 100% of the mesh's original animation sequences while producing clean, game-ready skeletons.

### Why UT99 PS2 Is the Calibration Oracle

Five UT99 characters exist in **both** Epic-authored forms:
1. **PC vertex-animated `LodMesh`** (`~300–450` verts, `~700` frames, `69` named sequences, zero bones/weights).
2. **PS2 skeletal `.PSK` + `.PSA`** (`47–56` artist bones, artist skin weights, `66–69` named sequences with matching UT99 sequence names, and **shared UV atlases** with median nearest-UV distance `0.0062–0.0066`).

That gives Unrealizer an objective **ground-truth oracle** — not just vertex reconstruction error, but direct measurement of inferred joint centers, skin weights, and bone angle trajectories against Epic's own artist rigs.

### Exact vs. Optimal-Approximation Boundary

| Category | Property | Mathematical Guarantee |
|---|---|---|
| **Exact (zero error)** | Render-wedge ↔ physical-vertex welding, UVs, material slots, face winding | Lossless bijection across all frames |
| **Exact (zero error)** | Animation sequence names, frame counts, playback rates, notifies | 1:1 copy from `IrMorphSequence` / `FMeshAnimSeq` |
| **Exact (zero error)** | Quaternion continuity (`dot(q[f], q[f-1]) >= 0`) & `det(R) = +1` proper rotations | Closed-form Horn/Kabsch SO(3) projection |
| **Exact (zero error)** | Weapon attachment frame (`Bone_weapon`) when `SpecialVerts` weapon triangle exists | Closed-form orthonormal frame from `(v1-v0, v2-v0)` |
| **Exact (0.000 UU)** | `lossless` preset (skeletal bones + sparse residual morph targets on non-rigid frames) | `P_lbs + delta_morph == P_src` to float32 precision |
| **Optimal approximation** | `high-fidelity` preset (SSDR + bounded `Aux_*` bones, rigid `(R, t)` tracks, 0 morphs) | Alternating BCD minimizes `sum_{f,v} ||P_lbs(f,v) - P_src(f,v)||^2`; target `< 0.25 UU` mean / `< 0.80 UU` p95 on UT99 humans |
| **Optimal approximation** | `game-ready` preset (clean 26–52 bone hierarchy, constant bone lengths, pure rotations on non-root bones, `<= 4` weights/vert, 0 morphs) | Joint-pinned hierarchical solve; compatible with ragdolls, IK, retargeting, and AnimBlueprints; target `< 0.55 UU` mean / `< 1.60 UU` p95 on UT99 humans |

---

## 2. Ground-Truth Benchmark Suite

Every solver change is measured automatically on two tiers of real assets:

### Tier 1 — Paired Ground-Truth Characters (PC Vertex ↔ PS2 Skeletal Oracle)

| Character | PC Vertex Source | PS2 Skeletal Oracle | Atlas Shared? |
|---|---|---|---|
| `Soldier` | `Botpack.u :: Soldier` | `ut_ps2_male.PSK` + `ut_ps2_male.PSA` | Yes (4-slot, median ΔUV `0.006`) |
| `SGirl` | `Botpack.u :: SGirl` | `ut_ps2_fem_soldier.PSK` + `ut_ps2_fem.PSA` | Yes (4-slot, median ΔUV `0.006`) |
| `Commando` | `Botpack.u :: Commando` | `ut_ps2_male_commando.PSK` + `ut_ps2_male.PSA` | Yes (4-slot, median ΔUV `0.006`) |
| `FCommando` | `Botpack.u :: FCommando` | `ut_ps2_fem_commando.PSK` + `ut_ps2_fem.PSA` | Yes (4-slot, median ΔUV `0.006`) |
| `TSkM` (Skaarj Hybrid) | `epiccustommodels.u :: TSkM` | `ut_ps2_male_skaarj.PSK` + `ut_ps2_skaarj.PSA` | Yes (3-slot) |

### Tier 2 — Unpaired Generalization Stress Tests (No PS2 Reference)

| Character | Source | Stress Test Case |
|---|---|---|
| `Boss` (Xan Mk I) | `Botpack.u :: Boss` | Bulky armor, 5 material slots, masked helmet arch, narrow belt |
| `Male1` / `Female1` | `UnrealShare.u` | Older 1998 Unreal 1 low-poly topology, 1-ring wrists, hair fringes |
| `TNali` | `MultiMesh.u :: TNali` | **4 arms** (extra upper/lower arm pair beyond standard biped) |
| `TCowMesh` (WarCow) | `MultiMesh.u :: TCowMesh` | **Quadruped / horizontal spine** + rigid metal dorsal rocket pack + tail |
| `SkaarjTrooper` | `UnrealI.u :: SkaarjTrooper` | Non-human proportions + articulated tail + cartwheel dodges |
| `marine` | `UPak.u :: marine` | Non-BotPack expansion humanoid |

---

## 3. Two Operating Modes (One Shared Core Engine)

### Mode 1: Reference-Guided Rig Fitting (`--ref-rig <psk|ukx|gltf>` or auto-matched UT99 PS2)

Use when a matching artist skeleton exists (e.g. UT99 PS2 `.PSK` for PC `BotPack.u` characters, or a user-supplied custom rig):

1. **Transfer skeleton & initial skin weights** from the reference rig onto the vertex mesh:
   - When UV atlases match (median nearest-UV distance `< 0.035`), use exact **2D UV-triangle barycentric correspondence** with multi-frame 3D trajectory + L/R hemisphere tie-breaking (reusing the proven correspondence math in `ut2004_port/ut99.rs`).
   - Otherwise, fall back to rigid Procrustes alignment + closest-surface barycentric projection.
   - Collapse reference leaf/prop weights that have no geometry on the low-poly mesh (e.g. `Finger*`/`Nub` → `Hand`/`Forearm`, `Toe*` → `Foot`) and apply the skeleton-tree adjacency guard (`tree_dist >= 4` or `L <-> R` forbidden).
2. **Fit the reference skeleton's per-frame bone poses directly to the PC vertex animation frames** (preserving 100% of the PC mesh's own animations rather than substituting PS2's `.PSA`!):
   - Solves each bone's per-frame transform `(R_b[f], t_b[f])` against the PC vertex frames using weighted Horn/Kabsch Procrustes + hierarchical joint pinning.
   - Optional SSDR refinement pass tunes weights (and optionally spawns bounded `Aux_*` bones) to absorb topology differences between the PC and PS2 meshes (e.g. Commando antenna, SGirl ponytail, different shoulder-pad triangulation).

### Mode 2: Blind / Automatic Conversion (No Reference Rig Needed — Any UE1 Vertex Mesh)

Use for any vertex-animated mesh without a reference rig (Unreal 1, Deus Ex, Rune, Wheel of Time, UT99 mods, `Boss`, `TNali`, `TCowMesh`, loose `.3d`/`.mac` files):

1. **Auto-detect archetype** from mesh geometry & motion (biped humanoid vs. arbitrary creature/prop).
2. **Initialize skeleton**:
   - **Humanoid / Biped path**: Calibrate anatomical region priors directly from the UT99 PS2 ground-truth proportions (`Head`, `Spine2`, `Spine1`, `Pelvis`, `L/R Arm` lateral cutoffs, armpit topological barrier, rigid skull rule), refine rigid limb clusters over all frames, and solve exact **relative-motion joint centers** (`min sum_f ||R_a(f) c + t_a(f) - (R_b(f) c + t_b(f))||^2`) for every parent-child pair.
   - **General / Non-humanoid path** (4-arm Nali, quadruped WarCow, dragons, monsters, weapons): Discover rigid motion clusters directly from all-frame vertex trajectories via rigid-motion clustering → build a minimum-spanning kinematic tree weighted by joint-center residual and mesh graph adjacency.
3. **Run Anatomically-Constrained SSDR** (Section 4) to jointly optimize bone transforms and sparse convex skin weights across all frames.

---

## 4. Core Mathematical Pipeline (`unrealizer_core::convert::vertex_to_skeletal`)

```text
IrSkeletalMesh (vertices + morph_targets[F-1] + morph_sequences + optional SpecialVerts)
        │
        ▼  Stage 0: Lossless Vertex Welding & Weapon Triangle Extraction
        │    - Weld render wedges with identical all-frame trajectories into V physical verts
        │    - Keep wedge_to_vert[W] map so UVs, normals, and material slots are untouched
        │    - Extract per-frame SpecialVerts [v0, v1, v2] if present (UE1 weapon triangle)
        │
        ▼  Stage 1: Canonical Bind-Frame Selection
        │    - Score candidate frames for uprightness, bilateral symmetry, limb separation
        │    - Avoid hunched/occluded default frame 0 (e.g. UT99 StillSmFr[0] ~25° hunch)
        │    - In Mode 1 (Reference Rig), bind directly on the reference's symmetric bind surface
        │
        ▼  Stage 2: Skeleton & Initial Weight Seeding
        │    - Mode 1: UV-barycentric / 3D surface transfer from reference rig
        │    - Mode 2a (Biped): PS2-calibrated segmentation + relative-motion joint centers
        │    - Mode 2b (General): All-frame rigid-motion clustering + MST kinematic tree
        │
        ▼  Stage 3: Anatomically-Constrained SSDR (Alternating Block Coordinate Descent)
        │    Repeat until delta_rmse < eps or max_iters:
        │      (A) Bone Transform Step:
        │          - Weighted Horn/Kabsch SVD per bone per frame (det(R) = +1)
        │          - Kinematic core anchors: Pelvis uses full-torso 3D volume (prevents
        │            planar flips); rigid Head lock; low-vertex-count fallback
        │          - Preset-specific constraint:
        │              * game-ready: hierarchical joint-pinned rotations (constant bone lengths)
        │              * high-fidelity / lossless: rigid (R, t) per bone per frame
        │      (B) Sparse Convex Weight Step:
        │          - Per-vertex active-set / simplex-projected NNLS across all frames
        │          - Sparsity cap: <= 4 influences (UE2/glTF) or <= 8 (UE4/5), sum = 1
        │          - Anatomical / tree-distance guard (no cross-limb or L<->R bleed)
        │          - Edge-stretch & Laplacian smoothness pass
        │      (C) Optional Adaptive Aux_* Bone Spawning (high-fidelity / lossless):
        │          - Greedily spawn parented Aux_<Region>_<N> bones at highest-residual patches
        │            (spatial spacing guard >= 0.045 H, capped by --max-bones)
        │
        ▼  Stage 4: Local Track Extraction, Weapon Socket & Optional Residual Morphs
        │    - Convert world (R_b[f], t_b[f]) -> parent-relative local IrBoneTrack
        │    - Enforce quaternion hemisphere continuity (dot(q[f], q[f-1]) >= 0)
        │    - Slice global frames into IrAnimSequence (preserving names, rates, notifies)
        │    - Solve Bone_weapon track from SpecialVerts triangle when present
        │    - If preset == lossless: compute per-frame residual deltas (P_src - P_lbs);
        │      emit sparse IrMorphTarget only where max vertex error > threshold (0.05 UU)
        │    - Recompute bind-pose vertex normals; emit FitReport (mean/p95/max UU & %H)
```

### Key Hard-Won Invariants (Carried Forward from Canon & `ssdr_rig.py`)

1. **No single-frame `LBS^-1(StillSmFr[0])` unposing**: PC `StillSmFr[0]` leans forward ~25° relative to PS2's upright bind pose; always bind on a verified upright frame or UV-transferred reference surface.
2. **Full-torso 3D volume anchor for `Pelvis`**: Fitting `Pelvis` to a narrow belt ring produces planar Kabsch singularities (up to 154° flips in jumps); anchoring `Pelvis` to the 3D torso core eliminates flips.
3. **Rigid skull rule**: Vertex animations move the skull rigidly; locking vertices above the head joint to `Head = 1.0` prevents neck/skull tearing.
4. **Disconnected-region / tree-distance barrier**: Vertices cannot blend across `L_ARM <-> R_ARM`, `L_LEG <-> R_LEG`, `ARM <-> LEG`, or `tree_dist >= 4` (while preserving `Spine2 <-> UpperArm` at `tree_dist == 3`).
5. **Preserve `SpecialVerts` in `lod_mesh.rs`**: Currently `lod_mesh.rs` skips the leading `SpecialVerts` weapon-triangle slots; expose them as an optional `weapon_triangle_frames: Vec<[[f32; 3]; 3]>` on `IrSkeletalMesh` (or sidecar struct) so `Bone_weapon` tracks are solved directly from the original UE1 weapon triangle (`v0 -> v1` barrel forward, `v2 -> v0` up).

---

## 5. Quality Presets & CLI / API Surface

### Rust Library API (`unrealizer_core::convert::vertex_to_skeletal`)

```rust
pub enum SkeletalBakePreset {
    /// Clean 26-52 bone hierarchy, pure rotations on non-root bones (constant bone lengths),
    /// <= 4 weights/vert, 0 morph targets. Best for UT2004, ragdolls, IK, and retargeting.
    GameReady,
    /// SSDR + bounded adaptive Aux_* helper bones, full rigid (R, t) per bone, 0 morph targets.
    /// Sub-0.25 UU mean error across all frames.
    HighFidelity,
    /// Skeletal bones carry 98%+ of motion + sparse delta morph targets on non-rigid residual
    /// frames (e.g. head-squash deaths). Literally 0.000 UU error in glTF / FBX / UE5.
    Lossless,
}

pub struct VertexToSkeletalOptions {
    pub preset: SkeletalBakePreset,
    pub max_bones: Option<usize>,          // default: 26-52 (GameReady), 48 (HighFidelity/Lossless)
    pub max_influences: usize,             // default: 4 (UE2/glTF) or 8 (UE4/5)
    pub rigid_bone_lengths: bool,          // true in GameReady, false in HighFidelity
    pub residual_threshold_uu: f32,        // default: 0.05 UU (Lossless only)
    pub reference_rig: Option<IrCharacter>,// optional PS2 or custom artist rig (Mode 1)
}

pub struct SkeletalBakeReport {
    pub bone_count: usize,
    pub aux_bone_count: usize,
    pub residual_morph_count: usize,
    pub mean_error_uu: f32,
    pub p95_error_uu: f32,
    pub max_error_uu: f32,
    pub mean_error_pct_height: f32,
    pub worst_sequence: String,
    pub worst_frame: usize,
    pub oracle_metrics: Option<OracleComparison>, // populated when reference_rig is evaluated
}
```

### CLI Surface (`unrealizer convert`)

```bash
# Convert any UE1 vertex character to a skeletal glTF or FBX (automatic blind mode)
unrealizer convert Botpack.u --asset Soldier --to gltf --bake-skeletal game-ready -o out/
unrealizer convert Botpack.u --asset Soldier --to fbx  --bake-skeletal high-fidelity -o out/
unrealizer convert Botpack.u --asset Soldier --to gltf --bake-skeletal lossless -o out/

# Reference-guided mode (uses PS2 artist skeleton & weights, fits PC vertex animations onto it)
unrealizer convert Botpack.u --asset Soldier --to gltf --bake-skeletal game-ready \
    --ref-rig ut_ps2_male.PSK -o out/

# UT2004 porting integration: keep original UE1 vertex motion instead of stock/PS2 anims
unrealizer port-ut2004 UnrealShare.u --asset Male1 --keep-vertex-motion -o out/
```

---

## 6. Verification & Acceptance Gates

1. **Quantitative Oracle Benchmark (`scripts/bench_vertex_to_skeletal.py` / `cargo test --ignored`)**:
   - Runs both **Mode 1 (PS2 ref-guided)** and **Mode 2 (blind auto)** on all 5 Tier-1 paired characters + Mode 2 on all 5 Tier-2 unpaired stress-test characters.
   - Reports per-character and per-sequence:
     - Vertex reconstruction error: `mean_uu`, `p95_uu`, `max_uu`, `mean_%H`.
     - **Oracle anatomical metrics (Tier 1)**: joint center distance to UV-transferred PS2 joints (in `%H`), skin weight L1 agreement, zero cross-limb weight violations.
     - **Kinematic sanity**: zero `det(R) < 0` flips, zero frame-to-frame quaternion sign pops, max edge stretch ratio across all sequences.
2. **Pass Bars**:
   - **Mode 1 (PS2 ref-guided, `game-ready`)**: `< 0.50 UU` mean / `< 1.50 UU` p95 across all 5 Tier-1 pairs; `0` cross-limb leaks; `0` flips.
   - **Mode 1 / Mode 2 (`high-fidelity`, `<= 50` bones)**: `< 0.25 UU` mean / `< 0.80 UU` p95 on Tier-1 humans; `< 0.50 UU` mean on Tier-2 creatures (`TNali`, `TCowMesh`, `SkaarjTrooper`).
   - **Mode 1 / Mode 2 (`lossless`)**: `<= 0.05 UU` max vertex error on every frame (including head-squash deaths).
   - **Mode 2 (blind auto, `game-ready`) vs PS2 Oracle**: inferred major joint centers (hips, knees, ankles, shoulders, elbows, wrists, neck, head) within `<= 3.5%` of body height of PS2 artist joints, with `< 0.55 UU` mean reconstruction error.
3. **Visual & Engine Proofs**:
   - Side-by-side Blender contact sheet (`original vertex mesh` vs `baked skeletal mesh` at `Idle`, `RunF`, `Jump`, `Duck`, `Taunt`, `Dead`) for all 5 Tier-1 pairs + `TNali` + `TCowMesh`.
   - Round-trip check: glTF (`blender-gltf-proof.py`), FBX (`blender-fbx-anim-check.py`), and UT2004 `.psk`/`.psa` (`ucc make` + `verify-ut2004`).

---

## 7. Phased Implementation Plan

### Phase 1 — Welding, `SpecialVerts` & Mode 1 (PS2 Reference-Guided Fitter + Benchmark Oracle)
1. Preserve `SpecialVerts` weapon-triangle frames in `assets/ue1/lod_mesh.rs` and `assets/ue1/mesh.rs`.
2. Add `crates/unrealizer-core/src/convert/vertex_to_skeletal/` module:
   - `weld.rs`: lossless all-frame vertex welding + mesh adjacency graph.
   - `procrustes.rs`: weighted Horn/Kabsch SO(3) solver + relative-motion joint-center solver.
   - `ref_fit.rs`: Mode 1 UV-barycentric / 3D surface rig transfer + per-frame bone pose fitting onto PC vertex frames.
   - `metrics.rs`: `SkeletalBakeReport` + PS2 oracle comparison metrics.
3. Build the automated 5-pair benchmark harness and measure Mode 1 baseline on `Soldier`, `SGirl`, `Commando`, `FCommando`, `TSkM`.
   - **Verify:** Mode 1 reproduces all 5 PC characters' original animations on their PS2 skeletons at `< 0.50 UU` mean error, verified by side-by-side Blender renders.

### Phase 2 — Core Rust SSDR Solver & Presets (`game-ready`, `high-fidelity`, `lossless`)
1. Implement `ssdr.rs`: alternating Block Coordinate Descent (weighted Procrustes + simplex-projected sparse NNLS `<= 4/8` weights + anatomical/tree-distance barrier + edge-stretch sanitizer).
2. Implement hierarchical joint-pinned rotation projection (`game-ready` constant bone lengths), adaptive `Aux_*` helper bone spawning (`high-fidelity`), and sparse residual morph-target pass (`lossless`).
3. Implement `tracks.rs`: local `IrBoneTrack` extraction, quaternion continuity, `IrAnimSequence` slicing, and `SpecialVerts` `Bone_weapon` track solver.
   - **Verify:** All 3 presets pass unit tests + hit target error bars on the 5 Tier-1 pairs.

### Phase 3 — Mode 2 (Blind Automatic Rigging) Calibrated Against PS2 Oracle
1. Implement `auto_rig.rs`:
   - Canonical bind-frame scorer (uprightness, symmetry, limb separation).
   - Biped detector + PS2-calibrated segmentation + relative-motion joint-center discovery.
   - General motion-clustering + MST kinematic tree discovery for arbitrary creatures/props (`TNali` 4-arms, `TCowMesh` quadruped, `SkaarjTrooper` tail).
2. Tune Mode 2 against the Tier-1 PS2 oracle (joint distance & weight IoU), then verify blind generalization on Tier-2 unpaired meshes (`Boss`, `Male1`, `Female1`, `TNali`, `TCowMesh`, `SkaarjTrooper`, `marine`).
   - **Verify:** Tier-1 blind joint error `<= 3.5% H`, reconstruction `< 0.55 UU` mean (`game-ready`) / `< 0.25 UU` (`high-fidelity`); Tier-2 all pass with zero cross-limb spikes.

### Phase 4 — CLI, Export & `port-ut2004` Integration + Docs
1. Wire `--bake-skeletal <preset>`, `--ref-rig <path>`, `--max-bones <N>` into `unrealizer convert` (for `gltf`, `fbx`, `psk`/`psa`) and `--keep-vertex-motion` into `unrealizer port-ut2004`.
2. Expose `bake_skeletal` option on `unrealizer_convert` MCP tool.
3. Run full Blender glTF/FBX proofs, UT2004 sandbox compile/soak on a baked vertex mesh, update `docs/findings.md` and `unreal_canon`, and close the milestone per `shared/documentation-maintenance.md`.
