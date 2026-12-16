# Exhaustive Plan Spec: UE1–UE5 1:1 Animation Parity (Fixes 1–4)

**Date:** 2026-12-16
**Status:** Proposed — awaiting owner approval before Phase 1 implementation
**Source Audit:** `Unreal_Engine_Animation_Compendium_and_Unrealizer_Parity.md` (Google Drive) verified against `urpackage-org/Unrealizer` HEAD and Nexus `unreal_canon`.
**Scope:** `unrealizer-core`, `unrealizer-cli`, `unrealizer-viewer`, `unrealizer-print`, and headless Blender/UE5 parity scripts.

---

## 1. Executive Summary & Execution Order

The goal of this initiative is **mathematical 1:1 animation parity** across Unreal Engine 1 through 5, glTF 2.0, binary FBX 7.4, ActorX (`.psk`/`.psa`), and the Unrealizer 3D Viewer.

Auditing the compendium's four fixes against the real codebase confirmed that all four target real parity gaps, **and** uncovered critical interactions (e.g., `LegacyUnreal` IR invariant across all 8 readers, ignored `IrBone::bind_scale` in glTF/FBX, cooked UE4.22+/UE5 `CompressedCurveByteStream`, UE2 `LegacyMeshPlacement.scale`, and FBX/glTF/Viewer scale coupling). Because we can update existing parity tests and author stronger ground-truth tests as each phase lands, **all four fixes are fully achievable** when executed in dependency order:

| Phase | Compendium Fix | Scope | Risk | Breaking Test Impact |
| :--- | :--- | :--- | :--- | :--- |
| **Phase 1** | **Fix 4** — Rotation normalization, hemisphere continuity & adaptive SLERP oversampling | `export/gltf.rs`, `ir/math.rs` | Low | Additive; improves glTF↔FBX agreement |
| **Phase 2** | **Fix 3** — Bind scale, animated `ScaleKeys`, and float/morph curves (`RawCurveData` + cooked curve codecs) | `ir/`, `assets/ue45/`, `assets/golem.rs`, `export/gltf.rs`, `export/fbx.rs`, `viewer/` | Medium | Additive; new scale & curve tests |
| **Phase 3** | **Fix 2** — Full IR migration to `SkeletonConvention::Standard` (eliminating `bone == 0` everywhere) | All 8 readers, 4 exporters, `ir/skeleton.rs`, `mixer/`, `convert/`, `ut2004_port/`, `viewer/` | High (wide surface, pure refactor) | Updates IR-level unit tests asserting conjugated child quats; **zero visual/export delta** (proven bit-close before vs after) |
| **Phase 4** | **Fix 1** — Per-asset physical unit scaling (`meters_per_uu`) + UE2 `MeshScale` parity across glTF, FBX, Viewer, and Blender checks | `ir/`, `convert/`, `export/gltf.rs`, `export/fbx.rs`, `viewer/`, `cli/`, `scripts/blender-*.py` | High (intentional coordinate scale change) | Intentionally updates scale assertions in glTF/FBX/Viewer tests and Blender/UE5 proofs |

> **Why this order:**
> - **Phase 1** immediately eliminates glTF rotation drift and antipodal flips with zero API churn.
> - **Phase 2** completes the animation IR (`scales` + `curves`) before Phase 3 touches every skeleton/animation consumer, avoiding double-refactoring.
> - **Phase 3** makes `SkeletonConvention::Standard` the single truth across the entire IR so Phase 4's scale & transform work builds on clean, bug-free math (fixing `IrSkeleton::local_bind_matrices()` and multi-root skeletons).
> - **Phase 4** updates glTF, FBX, Viewer, and parity scripts *together* in one coordinated physical-scale milestone so cross-format parity is never broken between commits.

---

## 2. Phase 1 — Rotation Normalization, Hemisphere Continuity & Adaptive SLERP Oversampling (Fix 4)

### 2.1 Ground-Truth Audit
- `crates/unrealizer-core/src/export/gltf.rs:1191-1210` (`add_animation`) writes raw `track.rotations` through `transform_rotation(*q, track.bone == 0)` with `interpolation: "LINEAR"`.
- **Three defects exist today:**
  1. **No unit normalization:** UE1 (`ue1/anim.rs`) and UE2 (`ue2/anim.rs`, 16-bit quantized `i16 / 16383`) quaternions are not normalized before glTF write, risking drift/NaNs in strict glTF viewers.
  2. **No shortest-path hemisphere alignment:** Consecutive keys with $q_k \cdot q_{k+1} < 0$ are emitted unflipped. Non-spec viewers doing component NLERP without hemisphere check take the $360^\circ - \theta$ long arc (limb snap/flip).
  3. **No SLERP oversampling on sparse keys:** UE2 `AnalogTrack` (`RemoveLinearKeys`), UE3 `AKF_VariableKeyLerp`, and UE4/UE5 non-ACL sparse tracks can span $>15^\circ\text{–}90^\circ$ between keys. While `export/fbx.rs:148-189` (`bake_track`) already resamples sparse tracks onto every frame with shortest-path SLERP, `gltf.rs` emits the raw sparse keys, causing chordal speed-up/slow-down in NLERP viewers and measurable divergence against FBX in `scripts/blender-fbx-anim-check.py`.
- **Shared accessor constraint:** `gltf.rs:1189` currently creates a single `times_accessor` shared between `rotation` and `translation`. Inserting midpoint timestamps for rotation requires giving rotation its own `times` accessor when oversampled (permitted and standard in glTF 2.0).

### 2.2 Mathematical Specification
Given a track's time/rotation pairs $\{(t_k, q_k)\}_{k=0}^{n-1}$ after coordinate conversion to glTF space:
1. **Normalize** each key: $\hat{q}_k = q_k / \|q_k\|$ (fallback to identity $[0, 0, 0, 1]$ if $\|q_k\| < 10^{-8}$).
2. **Enforce hemisphere continuity** left-to-right for $k = 1 \dots n-1$:
   $$\text{if } \hat{q}_{k-1} \cdot \hat{q}_k < 0 \implies \hat{q}_k \leftarrow -\hat{q}_k$$
3. **Adaptive SLERP subdivision** on each adjacent interval $[(t_a, q_a), (t_b, q_b)]$:
   - Compute shortest-arc angle:
     $$\Delta\theta = 2 \arccos(\text{clamp}(|q_a \cdot q_b|, 0, 1))$$
   - Default threshold: $\theta_{\max} = 15^\circ \approx 0.261799\text{ rad}$ (also guard with max recursion depth `MAX_DEPTH = 6`, i.e., up to 64 sub-steps per span, and minimum $\Delta t > 10^{-4}\text{ s}$ to prevent runaway subdivision on step-discontinuities).
   - While $\Delta\theta > \theta_{\max}$ (and depth $<$ `MAX_DEPTH` and $t_b - t_a > 10^{-4}$):
     - Insert exact midpoint $(t_m, q_m)$ where $t_m = \tfrac{1}{2}(t_a + t_b)$ and $q_m = \text{Slerp}(q_a, q_b, 0.5)$ (with $q_a \cdot q_m \ge 0$).
     - Recurse on $[a, m]$ and $[m, b]$.
   - Note: At $\Delta\theta \le 15^\circ$, the maximum angular deviation between NLERP and SLERP is $< 0.008^\circ$, making every glTF viewer (SLERP or NLERP) mathematically indistinguishable from Unreal/FBX.

### 2.3 Rust API & File-by-File Changes
- **`crates/unrealizer-core/src/ir/math.rs`** (or new `crates/unrealizer-core/src/export/anim_resample.rs` shared by glTF and FBX):
  - `pub fn quat_normalize_safe(q: [f32; 4]) -> [f32; 4]`
  - `pub fn quat_slerp_shortest(a: [f32; 4], b: [f32; 4], t: f32) -> [f32; 4]` (unifies duplicate `slerp` implementations across `fbx.rs:191`, `ue45/anim.rs:2429`, `golem.rs:1558`, `ut2004_port/calibrate.rs`).
  - `pub fn oversample_rotation_track(times: &[f32], rotations: &[[f32; 4]], max_angle_rad: f32) -> (Vec<f32>, Vec<[f32; 4]>)`
- **`crates/unrealizer-core/src/export/gltf.rs`**:
  - In `add_animation` (`gltf.rs:1188-1232`):
    - Transform raw rotations into glTF space, then run `oversample_rotation_track(&track.times, &transformed_rots, 15.0_f32.to_radians())`.
    - If oversampled `rot_times.len() == track.times.len()`, reuse `times_accessor`; otherwise allocate a dedicated `rot_times_accessor` for the rotation sampler.
    - Keep `translation` (and future `scale`) on `times_accessor` so unchanged tracks incur zero byte bloat.

### 2.4 Verification & New Tests (Phase 1)
- **Unit tests (`export/gltf.rs` / `anim_resample.rs`):**
  - Antipodal pair ($q_0 = [0,0,0,1]$, $q_1 = [0,0,0,-1]$): verifies sign flip, zero unnecessary splits, `dot >= 0` for all adjacent emitted keys.
  - Sparse $120^\circ$ rotation over $1.0\text{ s}$: verifies midpoint insertion reduces every consecutive $\Delta\theta \le 15^\circ$, monotonic timestamps, and exact midpoint SLERP accuracy ($< 10^{-5}$ rad).
  - Non-unit input quaternion (`[0, 0, 0.5, 0.5]`): verifies unit length $\|q\| = 1 \pm 10^{-6}$ in output buffer.
  - Already-dense track ($\Delta\theta < 15^\circ$): verifies **zero extra keys** added and single shared `times_accessor` preserved.
- **Integration / Parity tests:**
  - `cargo test` (full workspace).
  - Run `scripts/blender-fbx-anim-check.py` on sparse UE2 (`HumanFemaleA.ukx`), UE3 (`CH_IronGuard_Male.upk`), and UE4/UE5 samples: verify max skinned vertex delta between glTF and FBX drops or stays $\le 0.002\text{ m}$.

---

## 3. Phase 2 — Bind Scale, Animated `ScaleKeys`, and Float/Morph Curves (Fix 3)

### 3.1 Ground-Truth Audit
- **IR gaps (`crates/unrealizer-core/src/ir/animation.rs`):**
  - `IrBoneTrack` has `bone`, `times`, `rotations`, `translations` — **no `scales: Vec<[f32; 3]>`**.
  - `IrAnimSequence` has `name`, `rate`, `num_frames`, `tracks`, `notifies` — **no `curves: Vec<IrFloatCurve>`**.
- **Bind-pose scale bug (already parsed, silently dropped on export):**
  - `IrBone::bind_scale` IS populated by `ue45/skeletal_mesh.rs:471, 480` and `golem.rs:1203`.
  - `export/gltf.rs:240, 276-278` hardcodes `[1.0, 1.0, 1.0]` in `compose(...)` and omits `scale` on bone `GltfNode`s.
  - `export/fbx.rs:751, 1000` hardcodes `[1.0, 1.0, 1.0]` in bind `compose(...)` and `Lcl Scaling`.
- **Animated `ScaleKeys` currently discarded in:**
  - `assets/ue45/anim.rs`: `read_raw_tracks` (line 1181), `read_pre412_compressed` (line 1301), `read_compressed_v1` (line 1367), `read_compressed_v2` (line 1463), `read_compressed_v3` (line 1661).
  - `assets/ue45/acl.rs`: parses `has_scale`, `scale_format`, `num_anim_scale`, `scale_types`, `clip_scale_ranges`, then skips constant/animated scale decode in `decode_pose_into` (lines 843–887, 1220–1352).
  - `assets/golem.rs`: computes `s_mask_off` and `s_data_off` (lines 1302, 1332–1361) and never reads them.
- **Float/Morph curves currently discarded in:**
  - `assets/ue45/anim.rs`: `props.rs:971, 1037` already parses `RichCurveKey`/`SimpleCurveKey` for uncooked `RawCurveData.FloatCurves`, but `ue45/anim.rs` never extracts them.
  - Cooked UE4.22+/UE5 packages strip `RawCurveData` and serialize `CurveCodecPath` + `CompressedCurveByteStream` (currently skipped at `anim.rs:1381-1414, 1451-1492, 1534-1554`).

### 3.2 Data Structures (IR Extensions)
In `crates/unrealizer-core/src/ir/animation.rs`:

```rust
/// Interpolation mode for a scalar animation curve key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum IrCurveInterp {
    Constant,
    #[default]
    Linear,
    Cubic,
}

/// One keyframe of a named float animation curve (`FRichCurveKey` / `FSimpleCurveKey`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct IrCurveKey {
    pub time: f32,
    pub value: f32,
    pub arrive_tangent: f32,
    pub leave_tangent: f32,
    pub interp: IrCurveInterp,
}

/// A named scalar curve on an animation sequence (morph target weights,
/// material scalar parameters, IK/footstep metadata).
#[derive(Debug, Clone, PartialEq)]
pub struct IrFloatCurve {
    pub name: String,
    /// UE4/5 curve flags (bit 0 = editable, bit 2 = material, bit 3 = morph target, etc.).
    pub flags: i32,
    pub keys: Vec<IrCurveKey>,
}
```

And extend existing IR structs:
- `IrBoneTrack`:
  - Add `pub scales: Vec<[f32; 3]>` (empty when the track has no scale animation or all keys are identity `[1.0, 1.0, 1.0]` within `1e-5`).
- `IrAnimSequence`:
  - Add `pub curves: Vec<IrFloatCurve>` (empty for UE1–UE3 unless parsed from future FaceFX/morph sources).

### 3.3 Sub-Phase 2A — Bind Scale & Animated `ScaleKeys`
1. **Bind scale in exporters (`gltf.rs`, `fbx.rs`):**
   - `gltf.rs`:
     - Add `#[serde(skip_serializing_if = "Option::is_none")] scale: Option<[f32; 3]>` to `GltfNode`.
     - Coordinate mapping for scale (LH Z-up $\to$ RH Y-up): `transform_scale(s) = [s[0], s[2], s[1]]` (axis permutation only, **never** multiplied by `meters_per_uu`!).
     - Pass `transform_scale(bone.bind_scale)` into `compose(t, r, s)` for `InverseBindMatrices` and emit `node.scale` whenever `|s[k] - 1.0| > 1e-5`.
   - `fbx.rs`:
     - Pass `transform_scale(bone.bind_scale)` into bind `compose(...)` and `Lcl Scaling` property.
     - Factor out scale cleanly when computing unwrapped Euler angles in `euler_xyz_near` (extract pure rotation from `q`, not from scaled TRS matrix).
2. **UE4/UE5 `ScaleKeys` (`assets/ue45/anim.rs`):**
   - `read_raw_tracks`: decode `ScaleKeys` (`Vec<[f32; 3]>`) instead of discarding.
   - `read_pre412_compressed`, `read_compressed_v1/v2/v3`: store `scale_fmt`, `scale_offsets`, `scale_strip_size` in `CompressedAnimData`; decode scale tracks using the same `ACF_*` vector decoders already implemented for translation (`ACF_None`, `ACF_Float96NoW`, `ACF_IntervalFixed32NoW`, `ACF_Fixed48NoW`, `ACF_Identity`, `AKF_PerTrackCompression`).
   - `assemble_bone_track`: merge `scale_times` / `scales` alongside `pos_times` / `rot_times` via linear vector interpolation `sample_vec3`, defaulting unkeyed tracks to empty (avoiding bloat on standard rigid rigs).
3. **UE4/UE5 ACL `ScaleKeys` (`assets/ue45/acl.rs`):**
   - When `has_scale` is true:
     - Read constant scale tracks (`const_scale`, `Vector3_f32` or variable-bit packed per `scale_format`) and `clip_scale_ranges`.
     - Read per-segment scale ranges and decode animated scale sub-tracks inside `decode_pose_into`.
     - Extend `RawAclClip::tracks` return tuple to `(Option<Vec<[f32; 3]>>, Option<Vec<[f32; 4]>>, Option<Vec<[f32; 3]>>)` and pass into `IrBoneTrack.scales`.
     - Note ACL default scale convention: ACL 2.0+ stores additive scale (`scale_out = [1,1,1] + raw_scale` when `has_additive_scale` / default scale is `[0,0,0]`, vs `[1,1,1]` in non-additive mode) — verify against ACL 2.0/2.1 spec and existing ACL test fixtures!
4. **Unreal II Golem (`assets/golem.rs`):**
   - Decode `s_mask` and `s_data` in `read_bone_frames` and populate `IrBoneTrack.scales` when non-identity.
5. **Exporters & Viewer:**
   - `gltf.rs::add_animation`: emit `"scale"` channel + sampler whenever `!track.scales.is_empty()` and any key deviates from `[1, 1, 1]` by $> 10^{-5}$.
   - `fbx.rs`: extend `bake_track` with linear `scales` interpolation; emit `"Lcl Scaling"` `AnimationCurveNode` + X/Y/Z `AnimationCurve`s when non-identity.
   - `unrealizer-viewer/src/anim.rs` & `loaders.rs`: add `scales: Vec<Vec3>` to `Track`, read `Property::Scale` in glTF loader, and compose animated `scale` in `Skin::pose_layers`.

### 3.4 Sub-Phase 2B — Float & Morph Curves (`RawCurveData` + Cooked Curve Codecs)
1. **Uncooked UE4/UE5 `RawCurveData` (`assets/ue45/anim.rs`):**
   - Read `RawCurveData.FloatCurves` from tagged properties (`props.rs` already parses `RichCurveKey` / `SimpleCurveKey`). Extract `Name.DisplayName`, `CurveTypeFlags`, and keys (time, value, tangents, `InterpMode`).
2. **Cooked UE4.22+/UE5 `CompressedCurveByteStream` (`assets/ue45/anim_curves.rs`, new module):**
   - Read `CurveNames` (`FSmartName` list in UE4.22–UE5.2, or `FName` list in UE5.3+ `FAnimCompressedCurveIndexedName`) instead of skipping.
   - Dispatch on `CurveCodecPath` (from `FCompressedAnimSequence`):
     - `AnimCurveCompressionCodec_UniformIndexable`: header + `num_samples * num_curves` dense `f32` matrix (sample rate = `num_frames / seq_length`).
     - `AnimCurveCompressionCodec_UniformlySampled`: `UseCompressedBuffer` flag + uniform `f32` samples per curve.
     - `AnimCurveCompressionCodec_CompressedRichCurve`: per-curve `ERichCurveCompressionFormat` (`RCCF_Empty`, `RCCF_Constant`, `RCCF_Linear`, `RCCF_Cubic`, `RCCF_Mixed`, `RCCF_Weighted`) + `ERichCurveKeyTimeCompressionFormat` (`RCKTCF_uint16`, `RCKTCF_float32`).
     - Unsupported custom/proprietary codecs: log a structured warning and preserve curve names without failing sequence load.
3. **Cubic Hermite resampling for glTF/FBX (`export/anim_resample.rs`):**
   - Evaluate cubic `IrCurveKey` segments with exact Hermite basis:
     $$p(u) = (2u^3 - 3u^2 + 1)p_0 + (u^3 - 2u^2 + u)\Delta t\,m_0 + (-2u^3 + 3u^2)p_1 + (u^3 - u^2)\Delta t\,m_1$$
   - Resample cubic curves at sequence `rate` (or adaptive chord tolerance $\epsilon = 10^{-3}$) into linear samples for glTF `LINEAR` `weights` channels.
4. **glTF Export (`export/gltf.rs`):**
   - Match `seq.curves` by name (case-insensitive fallback) against `mesh.morph_targets`.
   - If one or more curves match `mesh.morph_targets`, build a unified `weights` channel targeting the mesh node (`node 0`) on the union of key timestamps (length `K * target_count` `SCALAR` accessor), avoiding collision with UE1 `add_morph_animation`.
   - Serialize **all** non-morph auxiliary curves (material parameters, IK weights, metadata) into `GltfAnimation.extras` as structured JSON:
     ```json
     "extras": {
       "unrealizer_curves": [
         { "name": "FootstepLeft", "flags": 4, "times": [...], "values": [...] }
       ]
     }
     ```
5. **FBX Export (`export/fbx.rs`):**
   - Emit `BlendShape` / `BlendShapeChannel` deformers for `mesh.morph_targets` (if present) and bind matching `seq.curves` to `DeformPercent` (`0..100` scale in FBX!).

### 3.5 Verification & New Tests (Phase 2)
- **Synthetic unit tests:**
  - Non-uniform bind scale `[1.0, 2.0, 0.5]` round-tripped through glTF and FBX: verify `node.scale`, `InverseBindMatrices`, and `Lcl Scaling` match exact axis-permuted scale `[1.0, 0.5, 2.0]`.
  - Animated squash-and-stretch track (`scales` oscillating `[1, 1, 1] -> [0.8, 0.8, 1.4]`): verify glTF `"scale"` channel, FBX `"Lcl Scaling"` curve, and Viewer `Track.scales` evaluation.
  - Morph curve + auxiliary material curve on `IrAnimSequence`: verify morph curve maps to glTF `weights` channel (exact index and Hermite-sampled values) and material curve lands in `animation.extras.unrealizer_curves`.
  - Cooked curve codec unit tests: synthetic byte streams for `UniformIndexable`, `UniformlySampled`, and `CompressedRichCurve` (`Constant`, `Linear`, `Cubic`).
- **Real-asset tests:**
  - Run against real UE4/UE5 packages in `test-assets/` (and ACL clips with `has_scale == true` if available) + Blender headless verification of scaled bones and morph weights.

---

## 4. Phase 3 — Full IR Migration to `SkeletonConvention::Standard` (Fix 2)

### 4.1 Ground-Truth Audit & Why We Do a Full Clean Migration
- Today, Unrealizer's entire IR uses `SkeletonConvention::LegacyUnreal` (`bone == 0` unconjugated; `bone > 0` conjugated). All 8 readers (`ue1`, `eca`, `ue2`, `ue3`, `ue45`, `psk`, `psa`, `golem`) actively convert *into* `LegacyUnreal`, and all exporters (`gltf`, `fbx`, `psk`, `psa`), `viewer`, `convert/rest_pose.rs`, `mixer`, and `ut2004_port` expect `LegacyUnreal`.
- **Two real bugs exist because of `LegacyUnreal` in IR:**
  1. `IrSkeleton::local_bind_matrices()` & `global_bind_matrices()` (`ir/skeleton.rs:91-111`) do **no conjugation**, treating IR as `Standard` and therefore returning **wrong bind matrices** for every parsed skeleton in Unrealizer!
  2. Multi-root skeletons (`parent < 0` on `i > 0`) are checked inconsistently: readers/exporters check `i == 0` / `bone == 0`, while `mixer/retarget.rs:152` checks `b.parent >= 0`.
- **Decision for 1:1 Parity:** Migrate the entire IR to **`SkeletonConvention::Standard`** (every bone $0 \dots N-1$ stores its standard, unconjugated, right-acting local Hamilton quaternion in LH Z-up Unreal space). Isolate ActorX/UE1–UE3 child conjugation strictly at the format I/O boundaries!

### 4.2 Exact Convention Boundary Rules
Under `SkeletonConvention::Standard` IR:
- **Forward Kinematics (everywhere in IR, `IrSkeleton`, viewer, mixer, retargeter):**
  $$T_i^{\text{model}} = T_{\text{parent}(i)}^{\text{model}} \cdot \text{TRS}(\mathbf{t}_i, q_i, \mathbf{s}_i) \qquad \forall\, i \in [0, N)$$
  No `i == 0` branch anywhere in core math!
- **Format Ingestion (Readers $\to$ `Standard` IR):**
  - **UE1 (`ue1/mesh.rs`, `ue1/anim.rs`, `ue1/eca.rs`), UE2 (`ue2/mesh.rs`, `ue2/anim.rs`), UE3 (`ue3/anim.rs`), PSK/PSA (`assets/psk.rs`):**
    These formats store child bones (`bone.parent >= 0`, or `i > 0` in PSA where bone 0 is root) conjugated relative to root. Conjugate **non-root bones at parse time** so IR receives standard unconjugated $q_i$.
  - **UE3 `SkeletalMesh` (`ue3/mesh.rs:217-224`):** Remove the artificial `if i == 0 { w } else { -w }` flip (UE3 mesh ref-skeleton is already standard when not forced into LegacyUnreal — verify against real UT3 sample!).
  - **UE4/UE5 (`ue45/skeletal_mesh.rs:473-478`, `ue45/anim.rs:2469-2476`):** **DELETE** the `if i == 0 { q } else { conj(q) }` conversion! UE4/UE5 `FQuat` and ACL are natively `Standard` — they now enter IR untouched!
  - **Unreal II Golem (`assets/golem.rs:1629-1635`):** Simplify `g2u_quat(q)` to a single uniform transform `[-q[0], -q[2], -q[1], q[3]]` for all bones (removing `is_root: bool`).
- **Format Export (`Standard` IR $\to$ Exporters):**
  - **glTF (`export/gltf.rs:633-641`) & FBX (`export/fbx.rs:750, 1375`):**
    Converting a standard LH Z-up quaternion $q = (x, y, z, w)$ to RH Y-up (via axis swap $(x, y, z) \mapsto (x, z, y)$, $\det = -1$) **always** swaps Y/Z and conjugates the imaginary part for **every** bone uniformly:
    $$q_{\text{RH}} = (-q_x,\; -q_z,\; -q_y,\; q_w)$$
    **Delete** the `conjugate_root: bool` parameter and all `i == 0` / `track.bone == 0` branches! Notice sockets (`gltf.rs:292`) already used `conjugate_root = true` — now bones, tracks, and sockets all share one exact formula!
  - **ActorX PSK/PSA (`export/psk.rs`, `export/psa.rs`):**
    Explicitly conjugate non-root bones (`b.parent >= 0`, i.e., `i > 0` for single-root) when serializing to ActorX `.psk`/`.psa` so UnrealEd/UT2004 receives exact ActorX byte parity.
- **Internal Consumers (now simplified, zero `i == 0` hacks):**
  - `ir/skeleton.rs`: `local_bind_matrices()` and `global_bind_matrices()` are now **automatically correct**!
  - `unrealizer-viewer/src/anim.rs` (`legacy_quat`) & `scene.rs` (`legacy_bind_positions`): remove `if bone > 0 { conj }` — use quaternions directly!
  - `convert/rest_pose.rs`: remove `if bone != 0 { conj }`.
  - `ut2004_port/pose.rs`, `precision.rs`, `motion.rs`, `calibrate.rs`: operate in `Standard`, converting to `LegacyUnreal` only at `.psk`/`.psa` write boundary (or keep `SkeletonConvention` enum purely for external/legacy format I/O).
  - `convert/vertex_to_skeletal/`: output `Standard` quaternions directly into IR.
  - `mixer/retarget.rs`: remove `BindConvention::detect` ambiguity or default to `Standard` with sanity check.

### 4.3 Zero-Delta Proof Strategy (How We Guarantee Zero Regressions)
Because Phase 3 is a **representation-only refactor**, the exported glTF, FBX, PSK, and PSA bytes for every existing test asset MUST remain **mathematically identical** before and after Phase 3!
1. **Before touching any code in Phase 3:** run a deterministic snapshot script (small Python/Rust test) that exports glTF, FBX, PSK, and PSA for one real sample from each generation:
   - UE1 (`BotPack.u` / `.3d` baked skeletal)
   - UE2 (`HumanFemaleA.ukx`)
   - UE3 (`CH_IronGuard_Male.upk` or test UE3 asset)
   - UE4/UE5 (cooked `SK_*` + `AnimSequence` + ACL clip)
   - Unreal II Golem (`.gem`)
   Record vertex positions, bone global bind matrices, and per-frame skinned vertex positions.
2. **Execute the Phase 3 refactor** in one clean branch.
3. **Update IR-level unit tests** that previously asserted conjugated child quaternions in IR (`ue45/skeleton.rs`, `ue45/anim.rs`, `convert/rest_pose.rs`, `ut2004_port/pose.rs`, `precision_port_pilot.rs`) to assert `Standard` unconjugated quaternions.
4. **Add new tests:**
   - Multi-root skeleton test (`bone 0` root, `bone 1` child of 0, `bone 2` second root with `parent = -1`): verify `IrSkeleton::global_bind_matrices()`, glTF export, FBX export, and Viewer FK all agree to $< 10^{-5}$.
   - Direct `IrSkeleton::global_bind_matrices()` vs `gltf` `InverseBindMatrices` round-trip check across all 5 engine generations.
5. **Run the snapshot diff:** verify **0.0001 max delta** on all exported glTF/FBX/PSK/PSA skinned poses before and after Phase 3!

---

## 5. Phase 4 — Per-Asset Physical Unit Scaling (`meters_per_uu`) & UE2 `MeshScale` Parity (Fix 1)

### 5.1 Ground-Truth Audit & Real-World Scale Nuances
Auditing Unrealizer + Nexus `unreal_canon` revealed why a single blanket `0.01905` for all UE1–UE3 glTF exports is incomplete — and what true 1:1 physical parity actually requires:

| Engine / Game | Raw UU to Meters (`meters_per_uu`) | Critical Game Quirk | Source |
| :--- | :--- | :--- | :--- |
| **UE1 (PC — Unreal / UT99 / Rune / Deus Ex)** | `0.01905` ($16\text{ UU} = 1\text{ ft}$) | `MeshScale` in `#exec MESH SCALE` | `cinematic.rs:309`, `unreal_canon` |
| **UT99 PS2** | `0.0065` (when raw Z-height $> 200\text{ UU}$) | PS2 skeletal actors are authored ~265 UU tall | `cinematic.rs:382-386`, `docs/findings.md:963` |
| **UE2 (UT2003 / UT2004 / UC1 / UC2 / Unreal II)** | `0.01905` | Raw `USkeletalMesh` vertices are ~200+ UU before `LegacyMeshPlacement.scale` (~`0.39`–`0.44`)! Applying `0.01905` without `MeshScale` yields ~3.8 m giants instead of ~1.75 m humans. | `ir/mesh.rs:110-126`, `docs/findings.md:743` |
| **UE3 (UT3 / UDK / Gears)** | `0.02` (`1 UU = 2 cm`; ~90–96 UU characters $\to$ ~1.85 m) | Epic UDK docs specify `1 UU = 2 cm` for UT3 (vs `0.01905` in UE1/2). | `cinematic.rs:330`, `unreal_canon` (`udk-other-areas-c.md:38`) |
| **UE4 / UE5** | `0.01` (`1 UU = 1 cm`; ~180 UU characters $\to$ ~1.80 m) | Native metric standard. | `gltf.rs:627`, `cinematic.rs:340` |

### 5.2 Architectural Design: Unified `ScaleUnit` & `ExportScaleMode`
Instead of hardcoding `0.01` in `gltf.rs` and `1.0` in `fbx.rs`, promote physical scale metadata into `unrealizer-core` as a first-class IR property:

1. **Add `meters_per_uu: f32` to IR (`crates/unrealizer-core/src/ir/`):**
   - Add `pub meters_per_uu: f32` (default `0.01`) to `IrSkeletalMesh`, `IrStaticMesh`, and `IrLevel` (or a shared `UnitScale` helper struct in `ir/scale.rs` with `pub fn from_engine(gen: EngineGeneration, title: Option<Title>, raw_height_uu: f32) -> f32`).
   - Unify `unrealizer-viewer/src/photo/cinematic.rs` `GameRenderProfile::meters_per_unit` to call the **exact same** `unrealizer_core::ir::scale::meters_per_uu(...)` function — single source of truth!
2. **Add `ExportScaleMode` to glTF & FBX export options:**
   ```rust
   #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
   pub enum ExportScaleMode {
       /// True physical meters (glTF) / centimeters (FBX): multiplies by
       /// per-asset `meters_per_uu` (and applies uniform UE2 `MeshScale`
       /// when present so characters stand at real-world ~1.7–1.9 m height).
       #[default]
       Physical,
       /// Legacy 1 UU = 1 cm (`0.01` m/UU in glTF, `1.0` cm/UU in FBX)
       /// without `MeshScale`, for raw-UU round-trip workflows.
       RawUu,
   }
   ```
   - CLI flag on `export`, `export-mesh`, `convert`, `batch`: `--scale physical|raw` (default `physical`).
3. **Coordinate & Transform Application (Keeping glTF, FBX, and Viewer 100% Locked Together):**
   - Let $s_{\text{mesh}}$ be the effective uniform `LegacyMeshPlacement.scale` factor in `Physical` mode (1.0 when absent or `RawUu`), and $m = \text{meters\_per\_uu}$ (`0.01` in `RawUu`).
   - **glTF (`export/gltf.rs`):**
     - `scale_to_m = m * s_mesh`
     - Apply `scale_to_m` to: mesh vertex positions, morph target deltas, bone `bind_translation`, socket `translation`, animation track `translations`, actor positions, light positions, and light `range`.
     - **Never** multiply normals, tangents, quaternions, or `bind_scale` / `scales` by `scale_to_m`!
     - Write `"extras": { "unrealizer_meters_per_uu": m, "unrealizer_scale_mode": "physical" }` in `GltfAsset.extras` so downstream tools (and Unrealizer Viewer!) know the exact scale provenance.
   - **FBX (`export/fbx.rs`):**
     - `scale_to_cm = (m * 100.0) * s_mesh` (so UE4/UE5 = `1.0`, UE3 = `2.0`, UE1/UE2 = `1.905 * s_mesh`).
     - Keep `UnitScaleFactor = 1.0` (1 cm, universal UE5/Blender standard) and multiply vertex positions, bind translations, and animation translations by `scale_to_cm`.
     - **Why multiply coordinates instead of setting `UnitScaleFactor = 1.905`?** UE5's FBX/Interchange importer and Blender handle `UnitScaleFactor = 1.0` cm with pre-scaled geometry identically across every tool, avoiding `UnitScaleFactor` bugs in third-party FBX readers. And Blender imports glTF (in meters) and FBX (in cm) to the **exact same world meter coordinates**!
   - **Unrealizer Viewer (`unrealizer-viewer/src/loaders.rs`, `anim.rs`):**
     - When loading a glTF file, read `asset.extras.unrealizer_meters_per_uu` if present (default `0.01` for external glTFs).
     - Convert glTF meters to viewer internal units consistently without double-scaling (`gltf_to_unreal` divides by `0.01` for UE4/5 metric viewer space, and `GameRenderProfile` uses `0.01` m/unit for already-physical glTFs — never multiplying `1.905x` twice!).
   - **Character Mixer (`crates/unrealizer-core/src/mixer/`):**
     - Mixed characters (`CharacterSource::Mixed`) inherit `meters_per_uu` (and `legacy_placement`) from the **base** character, since `Retargeter` already scales donor parts into the base character's UU space.

### 5.3 Updated & New Verification Matrix (Phase 4)
Because Phase 4 intentionally changes UE1–UE3 export scale from raw `0.01` to true physical meters/cm, we update existing scale-dependent tests and add new physical-height invariants:
1. **Unit tests updated:**
   - `crates/unrealizer-core/src/export/gltf.rs:1913` (`range` test): explicitly test both `RawUu` (`5.0`) and `Physical` (`9.525` for UE2, `10.0` for UE3, `5.0` for UE4/5).
   - `crates/unrealizer-core/tests/ue2_static_mesh.rs:246`: update FBX position assertion for `Physical` (`1.905x`) and add a `RawUu` regression test asserting `(100, 0, 100)`.
   - `crates/unrealizer-viewer/src/loaders.rs:3408`: test glTF round-trip for both legacy glTF (no extras) and physical glTF (with `unrealizer_meters_per_uu`).
2. **New Physical-Height Ground-Truth Tests:**
   - Assert exported bounding-box height in meters for real characters across all 5 generations lands in realistic human range ($1.55\text{ m} \le H \le 2.05\text{ m}$):
     - UT99 PC character (`.u` / `.3d`)
     - UT99 PS2 character (265 UU rig $\times 0.0065 \approx 1.72\text{ m}$)
     - UT2004 `HumanFemaleA` (`MeshScale` applied $\times 0.01905 \approx 1.75\text{ m}$)
     - UT3 character (~92 UU $\times 0.02 \approx 1.84\text{ m}$)
     - UE4/UE5 character (~180 UU $\times 0.01 \approx 1.80\text{ m}$)
3. **Blender & UE5 Headless Parity Proofs:**
   - `blender -b --factory-startup --python scripts/blender-fbx-check.py` (max vertex delta $\le 10^{-4}\text{ m}$ between glTF and FBX across UE1–UE5).
   - `blender -b --factory-startup --python scripts/blender-fbx-anim-check.py` (max animated skinned vertex delta $\le 0.002\text{ m}$ across start/mid/end frames).
   - `scripts/ue_fbx_skin_dump.py` + `scripts/fbx_anim_compare.py` (if UE5 Editor is installed locally): verify imported UE5 skeleton height is ~175–185 cm (native UE5 character scale, no manual 1.905x resize needed in Unreal Editor!).
   - `python3 scripts/showcase_build.py check` (verify showcase mixes still frame cleanly in photo mode).

---

## 6. Workflow, Review & Canon Closeout Gates (Per Phase)

Every phase follows Unrealizer's standing quality rules:
1. **Branching:** One feature branch per phase (e.g., `feat/anim-parity-p1-slerp`, `p2-scale-curves`, `p3-standard-convention`, `p4-physical-scale`).
2. **Multi-Model Cross-Family Review:** After each phase builds and passes `cargo test`, run an independent cross-family code review (Claude `sonnet` or Codex `high`, never the author family) before merging.
3. **Documentation & Unreal Canon Sync:**
   - Record all new format/math findings (e.g., cooked curve codec quirks, ACL additive scale behavior, UE2 `MeshScale` physical heights) in `docs/findings.md` and `stages/04-animation/CONTEXT.md`.
   - Run `sync_project_canon.py` (with `--dry-run`, fresh `--out`, and honest `ask_canon.sh` probes) at milestone closeout.
   - Do not push or merge without explicit owner approval.

---

## 7. Open Design Decisions to Confirm Before Phase 1

Please confirm (or override) these three choices so we can lock the spec and start Phase 1:

1. **Phase 4 default scale (`--scale physical` vs `--scale raw`):**
   - *Recommended:* Make **`physical` the default** for true 1:1 cross-engine parity (so UE1–UE5 characters all export at real-world ~1.8 m height in Blender/UE5), with `--scale raw` available if you ever need raw `1 UU = 1 cm`.
2. **Phase 4 UE3 scale (`0.02` vs `0.01905`) & UE2 `MeshScale`:**
   - *Recommended:* Use `0.02` m/UU for UE3 (matching UDK docs and Unrealizer's own photo-mode profile) and `0.01905` for UE1/UE2, **and** apply UE2 `LegacyMeshPlacement.scale` in `physical` mode so UT2004 characters aren't 3.8 m tall.
3. **Phase 3 scope (`Standard` IR everywhere):**
   - *Recommended:* Full clean migration to `SkeletonConvention::Standard` across all 8 readers and 4 exporters, gated by the automated zero-delta pose snapshot diff before merging.
