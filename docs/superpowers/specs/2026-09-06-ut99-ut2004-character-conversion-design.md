# UT99 ↔ UT2004 Playable Character Conversion

**Date:** 2026-09-06  
**Status:** Draft for review  
**Scope:** Unrealizer character conversion between Unreal Tournament 1999 (UE1) and Unreal Tournament 2004 (UE2).

## 1. Goal

Deliver a tested conversion pipeline for playable character asset closures between UT99 and UT2004. The primary path converts native bone-skinned character assets through a shared intermediate representation (IR), preserving skeletons, mesh geometry, skin weights, animation timing, material intent, skin textures, and resolvable dependencies.

UT99 also uses a separate legacy vertex-mesh format consisting of `*_d.3d` topology/data and `*_a.3d` vertex-animation frames. That format is part of the playable-character scope, but it is handled as a distinct compatibility backend:

- UT99 legacy vertex meshes can be imported into the IR and converted forward into a UT2004 skeletal character.
- A UT2004 skeletal character can be sampled and baked into UT99 vertex-animation output, but this is explicitly lossy and requires a sampling policy.
- Byte-identical or semantically lossless `.3d` round-tripping is not an acceptance requirement.

The converter must never report a lossy conversion as lossless.

## 2. Non-goals for this milestone

The following are intentionally outside the first complete UT99↔UT2004 character milestone:

- General map/level conversion (`.unr`/`.ut2`) and actor-property translation.
- UnrealScript source or bytecode translation.
- UE3, UE4, or UE5 target package writing.
- Reconstructing arbitrary UT99 gameplay classes, AI behavior, weapon logic, or animation state machines.
- Preservation of renderer-specific features that have no UE1/UE2 equivalent, such as modern virtualized geometry or material graphs.
- Claiming that an exported interchange file alone is game-load validation.

## 3. Definitions and success criteria

### 3.1 Character closure

A character closure is the smallest set of assets required to render and animate one character:

- Skeletal mesh or legacy vertex mesh geometry.
- Reference skeleton and skin weights when the source is bone-skinned.
- Animation sequences and their timing.
- Skin textures and palette data where applicable.
- Material/texture slot assignments and supported surface flags.
- Referenced package objects required by the target serializer.
- Optional sounds or voice assets only when explicitly selected; audio is not silently inferred from unrelated package objects.

### 3.2 Primary acceptance criteria

A conversion is accepted when all of the following hold:

1. The source closure parses from a real or deterministic fixture.
2. The closure converts into canonical IR without invalid indices, malformed tracks, or unresolved required dependencies.
3. The target package set serializes with real package tables and object references, not placeholder indices.
4. Unrealizer parses the generated target package set back into IR.
5. Structural comparisons pass within documented tolerances:
   - Bone names and parent relationships are preserved.
   - Bind-pose transforms remain within a defined floating-point tolerance.
   - Mesh topology, sections, material slots, and supported influences are preserved or reported as changed.
   - Animation frame counts, rates, duration, track coverage, and notify names/times are preserved within sampling/conversion rules.
   - Skin texture dimensions, alpha, and decoded pixels are preserved unless a target codec or palette conversion requires loss.
6. When a compatible UT99 or UT2004 runtime/commandlet is available, the generated assets pass a headless load smoke test. Parser-only verification must be labeled separately when the runtime is unavailable.
7. The JSON fidelity report identifies every dropped, defaulted, approximated, quantized, sampled, or unresolved field.

## 4. Architecture

### 4.1 Shared IR as the conversion seam

The existing `IrCharacter`, `IrSkeleton`, `IrSkeletalMesh`, `IrAnimSequence`, `IrTexture`, and `IrMaterial` types remain the central conversion seam. Readers convert engine-specific package data into IR; target writers consume IR and perform target-specific quantization and serialization.

`IrCharacter` will be extended with explicit closure information rather than making writers rediscover dependencies from raw package bytes. The extension should contain:

- Mesh and authoritative skeleton.
- Animation sequences.
- Skin textures and material records associated with mesh slots.
- Optional source/target naming metadata.
- Fidelity decisions and warnings.
- A closure manifest describing required and optional assets.

The IR remains engine-neutral. UE1/UE2 package indices, compact indices, name-table indices, native export flags, and serialization offsets must not leak into the canonical types.

### 4.2 Reader backends

The existing UE1 and UE2 character readers are retained and normalized behind a common character-reader interface. Each reader must support:

- Selecting a named character root instead of always taking the first matching export.
- Resolving the mesh-to-animation relationship.
- Resolving referenced materials and skin textures where the package contains enough information.
- Returning a closure manifest with unresolved optional references rather than silently dropping them.
- Rejecting malformed required data with a structured parse error.

The existing UT99 `.3d` reader remains a separate reader backend. It produces a rigid one-bone IR mesh plus morph targets for vertex frames, preserving frame order and source timing metadata where available.

### 4.3 Target writer backends

Add explicit target backends rather than a generic writer with hidden version branches:

- `ut99` legacy writer: emits `.3d` vertex data and animation streams plus any selected package assets needed by the runtime integration.
- `ut2004` skeletal writer: emits UE2-compatible skeletal mesh and mesh-animation exports in valid package files.

If a native UE1 skeletal asset is encountered, the UT99 target backend may preserve it only when its runtime representation is known and supported. Otherwise it must route through the legacy vertex writer and record the conversion as lossy.

Each writer owns:

- Target-specific field layout and version gates.
- Name/import/export table construction.
- Object-reference remapping.
- Native payload serialization.
- Target limits and quantization.
- Fidelity annotations for dropped or approximated source data.

### 4.4 Package graph builder

Introduce a package graph/materialization layer between IR conversion and binary writing. Its responsibilities are:

1. Register every output object by stable logical identity.
2. Deduplicate names and dependencies.
3. Assign deterministic export ordering.
4. Resolve object references only after all objects are registered.
5. Construct imports for engine-provided classes and external package references.
6. Emit the package header, name table, import table, export table, and serialized export payloads.
7. Produce a manifest mapping source objects to target objects.

The builder must reject dangling required references before bytes are written. Export ordering must be deterministic so fixture comparisons and debugging are reproducible.

## 5. Conversion behavior

### 5.1 Skeletons and coordinate systems

The canonical skeleton uses local-space transforms, ordered bones, explicit parent indices, and quaternion rotations. Readers normalize engine coordinate conventions at the IR boundary. Writers apply the inverse target transform exactly once.

Validation rules:

- Every parent is `-1` or a valid earlier bone index.
- Bone names are unique after target-name normalization.
- Every influence references an existing bone.
- Bind rotations are normalized or rejected when irrecoverably invalid.
- Cycles and disconnected non-root hierarchies are rejected or explicitly reported.

When target naming rules force a rename, the report records both names and all animation-track remappings.

### 5.2 Meshes and skinning

The IR keeps float32 positions, normals, UVs, sections, and up to eight influences. Target writers apply their native influence limits:

- UE2 output retains the supported influence representation and normalizes weights.
- UT99 vertex output has no bone influences; animation is sampled into per-frame vertex positions.
- More influences than the target supports are reduced by descending weight, renormalized, and reported.
- Morph targets are retained in IR. They are preserved only when the selected target has an equivalent representation; otherwise they are baked or dropped with a fidelity note.

Mesh validation must check index bounds, non-empty required sections, material-slot references, finite numeric values, and consistent vertex/animation dimensions.

### 5.3 Animations

Animation readers decompress source data into raw local tracks. Writers re-encode or sample only at the target boundary.

For skeletal-to-skeletal conversion:

- Preserve sequence names, frame counts, rates, local rotations, translations, and notify names/times where supported.
- Normalize track coverage to the target skeleton.
- Fill missing tracks from bind pose only when the target format requires complete tracks; record the defaulting decision.
- Preserve root motion as root-bone track data.

For skeletal-to-vertex conversion:

- Evaluate each animation at a deterministic sample rate.
- Apply the bind pose and bone tracks to every vertex.
- Emit frame positions in target vertex coordinates.
- Preserve sequence boundaries and names in the output manifest.
- Record sample rate, frame count changes, dropped notifies, and all quantization.

The sampling rate must be an explicit CLI/configuration option with a deterministic default, not an implicit writer detail.

### 5.4 Textures, skins, and materials

Textures are decoded into the existing RGBA8 IR before conversion. For UT99 output, the writer selects the target-supported representation according to the existing conversion rules:

- P8 output uses deterministic palette quantization.
- Alpha is preserved only when the selected target representation supports it; otherwise the report states how alpha was handled.
- Dimensions and mip limits are validated against the target.
- Palette ordering must be deterministic for reproducible output.

Legacy UE1/UE2 material intent is represented through target-supported texture slots and surface flags. Unsupported PBR properties are dropped with fidelity entries rather than silently encoded into unrelated fields.

Skin dependencies are selected from mesh material slots and explicit closure references. The converter must not package every texture in the source package by default.

### 5.5 Audio

Audio is optional in the character closure. When explicitly requested and supported, sound data follows the existing PCM-first conversion rule and is packaged as a separate dependency category. Missing or unsupported audio must not prevent mesh/animation conversion unless the caller requests strict closure completeness.

## 6. CLI and reporting

Add an explicit character conversion command or extend `convert` with a character mode. The interface must support:

- Source package or `.3d` mesh path.
- Named character root or mesh name.
- Target `ut99` or `ut2004`.
- Output directory/package name.
- Optional dependency categories, including audio.
- Deterministic vertex-animation sample rate for legacy output.
- `--strict` to fail on any lossy, dropped, defaulted, or unresolved required decision.
- `--json` and `--report <path>` for machine-readable fidelity output.

The report must include:

- Source and target formats.
- Source/target object mapping.
- Counts for bones, vertices, indices, sections, textures, materials, animations, and notifies.
- Lossless decisions.
- Lossy decisions with severity and reason.
- Defaults and target-limit reductions.
- Unresolved optional and required dependencies.
- Runtime smoke-test status and command used, without claiming runtime validation when it was not run.

## 7. Error handling

Use existing structured `ParseError`/`Result` conventions. Errors must identify the asset, field, and byte offset when applicable.

Expected failures include:

- Unsupported package version or target layout.
- Malformed compact indices or object references.
- Invalid export serial ranges.
- Missing required mesh, skeleton, animation, or texture dependency.
- Out-of-range bone, vertex, section, or animation references.
- Non-finite transforms or impossible animation dimensions.
- Target limits that cannot be reduced under the selected strictness policy.
- Output package graph containing unresolved required references.

No writer may emit a package that is structurally parseable while containing silent placeholder references for required objects.

## 8. Testing strategy

### 8.1 Unit tests

Cover:

- Skeleton validation and name remapping.
- Coordinate conversion and quaternion normalization.
- Influence reduction and weight normalization.
- Vertex-animation sampling at deterministic times.
- Palette quantization determinism.
- Package graph deduplication and reference remapping.
- UE1/UE2 native serializer field layouts.
- Target-limit and strict-mode behavior.

### 8.2 Synthetic end-to-end fixtures

Retain the existing deterministic UE1 and UE2 character fixtures and add writer fixtures that contain:

- A minimal skeleton with parent/child bones.
- Rigid and soft-skinned vertices.
- Multiple material sections.
- At least two animation sequences with notifies.
- A texture dependency.
- Cross-package and imported class references where applicable.

Each fixture must execute source parse → IR → target write → target parse → IR comparison.

### 8.3 Real asset tests

Use the real UT99 files already present in `test-assets/ue1`, including the legacy `Marine` and `Naliskel` `.3d` pairs and real texture packages. Add real UT2004 character packages under `test-assets/ue2` before declaring the UT2004 writer runtime-ready.

Real-asset tests must assert meaningful invariants rather than byte identity across engine generations. They should include at least one character with multiple animations and one with multiple skin material slots.

### 8.4 Runtime smoke tests

Provide an opt-in integration harness that discovers configured UT99 and UT2004 executables or commandlets through environment variables. The harness should:

1. Create an isolated temporary game/package directory.
2. Install the generated package closure.
3. Run a headless load or package verification command.
4. Capture exit status and logs.
5. Report `passed`, `failed`, or `not_configured` distinctly.

CI must always run parser and structural tests. Runtime tests run when the corresponding game installation is available and must not be faked by a parser-only fallback.

## 9. Implementation sequence

1. Extend IR character closure and fidelity/reporting types.
2. Add shared validation for skeletons, meshes, animations, and dependencies.
3. Refactor UE1/UE2 readers to expose named character closure loading.
4. Build deterministic package graph/materialization primitives.
5. Implement UE2 skeletal mesh and mesh-animation writers.
6. Implement UT99 legacy vertex mesh sampling/writers.
7. Add skin texture/material dependency serialization.
8. Add CLI target selection, strict mode, JSON reports, and manifests.
9. Add synthetic round-trip tests and real UT99 tests.
10. Add real UT2004 fixtures and parser-level round-trip tests.
11. Run optional UT99/UT2004 runtime smoke tests and document environment results.

Each step should be implemented test-first and leave the existing reader/export functionality working.

## 10. Risks and mitigations

| Risk | Mitigation |
|------|------------|
| UT99’s common runtime path is vertex animation rather than skeletal animation | Treat the legacy writer as a first-class target backend; do not equate UE1 skeletal parsing with playable UT99 validation. |
| Engine/package serializers contain native tails and version-specific fields | Keep per-target serializers isolated, use real fixtures, and parse generated bytes back before runtime testing. |
| Bone animation cannot be represented losslessly as vertex frames | Make sampling explicit, deterministic, configurable, and visible in the fidelity report. |
| Missing real UT2004 fixtures delays validation | Keep synthetic fixtures deterministic, but block the “runtime-ready” claim until real packages are available. |
| Package references become invalid after dependency selection | Materialize a complete graph before assigning indices and reject unresolved required references. |
| Texture palette/codec changes alter appearance | Compare decoded RGBA pixels and report palette/codec loss separately from structural success. |

## 11. Definition of done

The milestone is complete only when:

- UT99 legacy character assets convert forward to UT2004 skeletal packages with parse-back and documented fidelity.
- Supported UT2004 skeletal assets convert to playable UT99 legacy output through deterministic animation baking.
- Native supported skeletal conversions preserve skeleton and animation invariants in both directions.
- Skin textures/material slots and required dependencies are included in generated package closures.
- No generated package uses placeholder required references.
- Synthetic and real-fixture tests pass.
- Runtime smoke tests pass for every configured game, or the report clearly states that runtime validation is unavailable.
- CLI JSON reports expose all conversion decisions and strict mode rejects lossy conversions when requested.
