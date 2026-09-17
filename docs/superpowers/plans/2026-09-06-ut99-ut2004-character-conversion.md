# UT99 ↔ UT2004 Playable Character Conversion Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Implement tested bidirectional playable-character conversion between UT99 and UT2004, including native skeletal conversion, legacy UT99 `.3d` baking, package dependency closure, fidelity reporting, and optional runtime smoke validation.

**Architecture:** Keep engine-specific readers and writers separated by target backend, using the existing engine-neutral IR as the conversion seam. Add validation, deterministic package-graph materialization, and fidelity reporting before writing bytes; require generated packages to parse back without placeholder required references.

**Tech Stack:** Rust 2021 workspace, `unrealizer-core`, `unrealizer-cli`, existing `thiserror`, `serde`, `serde_json`, binary/package readers, and Rust integration tests. No new dependency is required for the initial implementation.

**Spec:** `docs/superpowers/specs/2026-09-06-ut99-ut2004-character-conversion-design.md`

## Global Constraints

- The primary path is native bone-skinned character conversion through the shared IR.
- UT99 `*_d.3d`/`*_a.3d` conversion is a first-class compatibility backend and is explicitly lossy when baking skeletal animation to vertex frames.
- The converter must never report a lossy conversion as lossless.
- UE1/UE2 package indices, name-table indices, native export flags, and serialization offsets must not leak into canonical IR types.
- Generated packages must use real package tables and object references; required references may not use placeholders.
- Parser and structural tests always run; runtime tests report `passed`, `failed`, or `not_configured` and never substitute parser validation for runtime validation.
- Preserve existing reader/export behavior while adding conversion support.
- Run focused tests after each task and `cargo test --workspace` plus `cargo build --workspace` before claiming completion.

---

## Task 1: Add fidelity, closure, and character validation primitives

**Files:**
- Create: `crates/unrealizer-core/src/ir/fidelity.rs`
- Create: `crates/unrealizer-core/src/ir/closure.rs`
- Create: `crates/unrealizer-core/src/convert/validate.rs`
- Modify: `crates/unrealizer-core/src/ir/mod.rs`
- Modify: `crates/unrealizer-core/src/ir/character.rs`
- Modify: `crates/unrealizer-core/src/convert/mod.rs`
- Test: `crates/unrealizer-core/tests/character_validation.rs`

**Interfaces:**
- `FidelitySeverity::{Info, Warning, Lossy, Error}`.
- `FidelityDecision { severity, asset, field, message }` with `serde::Serialize`.
- `FidelityReport { source, target, decisions, preserved, counts, runtime }` with methods `note`, `preserve`, `loss`, `error`, and `has_loss`.
- `CharacterClosure { character, textures, materials, optional_audio, manifest }`.
- `validate_character(&IrCharacter) -> Result<()>`.
- `validate_closure(&CharacterClosure) -> Result<()>`.

- [ ] **Step 1: Write failing validation tests**

Create fixtures directly from existing IR constructors and assert that validation rejects:

```rust
#[test]
fn rejects_influence_with_unknown_bone() {
    let mut character = IrCharacter::new("Broken");
    character.skeleton.add_bone(IrBone::new("root", -1));
    let mut vertex = IrVertex::new([0.0, 0.0, 0.0], [0.0, 0.0]);
    vertex.influences.push(IrInfluence { bone: 3, weight: 1.0 });
    character.mesh.vertices.push(vertex);
    assert!(validate_character(&character).is_err());
}

#[test]
fn accepts_valid_parented_character() {
    let mut character = IrCharacter::new("Valid");
    character.skeleton.add_bone(IrBone::new("root", -1));
    character.skeleton.add_bone(IrBone::new("child", 0));
    let mut vertex = IrVertex::new([0.0, 0.0, 0.0], [0.0, 0.0]);
    vertex.influences.push(IrInfluence { bone: 0, weight: 1.0 });
    character.mesh.vertices.push(vertex);
    assert!(validate_character(&character).is_ok());
}
```

- [ ] **Step 2: Run the focused test and confirm it fails**

Run: `cargo test -p unrealizer-core --test character_validation`

Expected: compilation failure because validation and fidelity types do not exist.

- [ ] **Step 3: Implement the minimal types and validators**

Validate finite vertex data, index bounds, section ranges, material-slot indices, parent indices, parent ordering, duplicate bone names, influence bone indices, finite/non-negative weights, and animation track bone/key dimensions. Normalize neither data nor names in this task; validation should report malformed input rather than silently repair it.

- [ ] **Step 4: Add closure fields to `IrCharacter` without engine-specific package indices**

Add source metadata and a `FidelityReport` field to `IrCharacter`, while keeping textures/materials in `CharacterClosure` so existing mesh-only users do not need to construct unrelated assets. Derive/implement serialization only for report and manifest types that are emitted by the CLI.

- [ ] **Step 5: Run focused tests and existing IR tests**

Run: `cargo test -p unrealizer-core --test character_validation && cargo test -p unrealizer-core ir::`

Expected: all validation tests pass and existing IR tests remain green.

- [ ] **Step 6: Commit the self-contained validation milestone**

```bash
git add crates/unrealizer-core/src/ir crates/unrealizer-core/src/convert crates/unrealizer-core/tests/character_validation.rs
git commit -m "feat: add character closure validation and fidelity primitives"
```

---

## Task 2: Normalize named UE1/UE2 character closure loading

**Files:**
- Create: `crates/unrealizer-core/src/assets/character.rs`
- Modify: `crates/unrealizer-core/src/assets/mod.rs`
- Modify: `crates/unrealizer-core/src/assets/ue1/mod.rs`
- Modify: `crates/unrealizer-core/src/assets/ue2/mod.rs`
- Modify: `crates/unrealizer-core/src/assets/ue1/mesh.rs`
- Modify: `crates/unrealizer-core/src/assets/ue2/mesh.rs`
- Test: `crates/unrealizer-core/tests/character_closure.rs`
- Test: `crates/unrealizer-core/tests/ue1_character.rs`
- Test: `crates/unrealizer-core/tests/ue2_character.rs`

**Interfaces:**
- `CharacterSource::{Ue1Package, Ue2Package, Ue1VertexMesh}`.
- `read_character_closure(source: CharacterSource<'_>) -> Result<CharacterClosure>`.
- `read_named_character(package: &Package, data: &[u8], object_name: Option<&str>) -> Result<IrCharacter>`.
- `read_named_skeletal_mesh(...) -> Result<IrSkeletalMesh>`.

- [ ] **Step 1: Add tests selecting a named export**

Extend the existing synthetic UE1 and UE2 character fixtures with two skeletal exports and assert that `read_named_character(..., Some("RequestedName"))` selects the requested export instead of the first class match. Add a missing-name test that returns `ParseError::MissingExport`.

- [ ] **Step 2: Run the focused tests and confirm the new API fails**

Run: `cargo test -p unrealizer-core --test character_closure --test ue1_character --test ue2_character`

Expected: compilation failure for the new closure API and named-selection assertions.

- [ ] **Step 3: Implement common source dispatch**

Use package generation to dispatch UE1 and UE2 package readers. Keep the existing first-export convenience functions as wrappers that call the new named API with `None`, preserving their current behavior.

- [ ] **Step 4: Resolve mesh animation references into the closure manifest**

Reuse the existing positive export-reference resolution in UE1/UE2 readers. Register mesh and animation logical names in the manifest, and leave optional material/texture resolution as explicit unresolved entries until the dependency task adds their readers.

- [ ] **Step 5: Add `.3d` source dispatch**

Wrap `ue1::read_vertex_mesh` in `CharacterSource::Ue1VertexMesh`, preserving morph-target frame order and marking the closure with a lossy-forward conversion decision because the source is vertex animation rather than bone animation.

- [ ] **Step 6: Run real UT99 and synthetic tests**

Run: `cargo test -p unrealizer-core --test character_closure --test ue1_character --test ue2_character --test ue1_vertex_mesh --test ue1_real_packages`

Expected: existing character/real-package coverage passes, including Marine and Naliskel `.3d` parsing.

- [ ] **Step 7: Commit the reader seam milestone**

```bash
git add crates/unrealizer-core/src/assets crates/unrealizer-core/tests/character_closure.rs crates/unrealizer-core/tests/ue1_character.rs crates/unrealizer-core/tests/ue2_character.rs
git commit -m "feat: expose named UE1 and UE2 character closures"
```

---

## Task 3: Implement deterministic package graph materialization

**Files:**
- Create: `crates/unrealizer-core/src/convert/write/graph.rs`
- Modify: `crates/unrealizer-core/src/convert/write/mod.rs`
- Modify: `crates/unrealizer-core/src/package/name_table.rs`
- Modify: `crates/unrealizer-core/src/package/import_table.rs`
- Modify: `crates/unrealizer-core/src/package/export_table.rs`
- Test: `crates/unrealizer-core/tests/package_graph.rs`

**Interfaces:**
- `LogicalObjectId { package, class, name }`.
- `GraphObject { id, outer, class, payload, required }`.
- `PackageGraph::register`, `register_import`, `resolve`, `finalize`.
- `FinalizedPackage { names, imports, exports, payloads, manifest }`.
- `PackageGraphError::{DuplicateObject, MissingRequiredReference, InvalidOuter}`.

- [ ] **Step 1: Write graph tests before implementation**

Test deterministic export order independent of registration order, name deduplication, import resolution, and rejection of a required reference that is not registered:

```rust
#[test]
fn finalization_is_deterministic() {
    let mut graph = PackageGraph::new("Test");
    graph.register(test_object("B")).unwrap();
    graph.register(test_object("A")).unwrap();
    let package = graph.finalize().unwrap();
    assert_eq!(package.exports.iter().map(|e| e.object_name.as_str()).collect::<Vec<_>>(), ["A", "B"]);
}
```

- [ ] **Step 2: Run the test and confirm it fails**

Run: `cargo test -p unrealizer-core --test package_graph`

Expected: compilation failure because the graph API is absent.

- [ ] **Step 3: Implement logical identity and registration**

Use stable `(package, class, name)` identities. Reject duplicates with conflicting payloads. Store dependencies symbolically until finalization; do not assign package indices during registration.

- [ ] **Step 4: Implement finalization and reference remapping**

Sort exports deterministically, deduplicate names, assign import/export indices after sorting, remap every symbolic object reference, and reject unresolved required references. Preserve a source-to-target manifest for reporting.

- [ ] **Step 5: Integrate `ConvertedPackage` with finalized graph output**

Add a constructor or setter that copies finalized tables, serialized payloads, target, and manifest into `ConvertedPackage`. Do not alter the existing UE4/UE5 writer behavior beyond using the new shared data container where compatible.

- [ ] **Step 6: Run focused package and existing package tests**

Run: `cargo test -p unrealizer-core --test package_graph --test package_robustness --test synthetic_packages`

Expected: graph tests and existing package parser tests pass.

- [ ] **Step 7: Commit the graph milestone**

```bash
git add crates/unrealizer-core/src/convert/write crates/unrealizer-core/src/package crates/unrealizer-core/tests/package_graph.rs
git commit -m "feat: materialize deterministic conversion package graphs"
```

---

## Task 4: Add UE2 skeletal mesh and mesh-animation serializers

**Files:**
- Create: `crates/unrealizer-core/src/convert/write/ue2.rs`
- Modify: `crates/unrealizer-core/src/convert/write/mod.rs`
- Modify: `crates/unrealizer-core/src/package/package_file.rs`
- Test: `crates/unrealizer-core/tests/ue2_writer.rs`
- Test: `crates/unrealizer-core/tests/ue2_character.rs`

**Interfaces:**
- `write_ut2004_character(closure: &CharacterClosure, options: &Ue2WriteOptions) -> Result<ConvertedPackage>`.
- `Ue2WriteOptions { package_name, strict, preserve_lods }`.
- `serialize_ue2_skeletal_mesh(mesh: &IrSkeletalMesh, refs: &Ue2References, report: &mut FidelityReport) -> Result<Vec<u8>>`.
- `serialize_ue2_mesh_animation(animation: &IrAnimSequence, skeleton: &IrSkeleton, report: &mut FidelityReport) -> Result<Vec<u8>>`.

- [ ] **Step 1: Build a minimal writer fixture test**

Create a two-bone, one-triangle, one-material character with one two-frame animation. Assert the writer returns a non-empty package, contains `SkeletalMesh` and `MeshAnimation` exports, and writes no warning/error about placeholder references.

- [ ] **Step 2: Run the test and confirm the writer is missing**

Run: `cargo test -p unrealizer-core --test ue2_writer`

Expected: compilation failure because the UE2 writer module and entry point are absent.

- [ ] **Step 3: Implement UE2 native payload serialization**

Mirror the field order already consumed by `assets/ue2/mesh.rs` and `assets/ue2/anim.rs`. Serialize the reference skeleton, packed vertex/index/section data, influence records, animation version, track keys, frame count, rate, and supported notify data. Keep all package references symbolic until graph finalization.

- [ ] **Step 4: Apply UE2 limits and report decisions**

Normalize weights, reduce influences to the supported UE2 representation, record reductions, reject non-finite data, and preserve unsupported source fields only as fidelity decisions. In strict mode, return an error when a lossy decision is required.

- [ ] **Step 5: Build the package through `PackageGraph`**

Register class imports, mesh export, animation export, and required material/texture references. Finalize the graph, serialize a UE2 package header/tables, and attach the resulting bytes to `ConvertedPackage`.

- [ ] **Step 6: Parse the generated package back into IR**

Use the existing UE2 package parser and reader in the test. Compare bone names/parents, vertex/index/section counts, animation names/frame counts/rates, and reference integrity.

- [ ] **Step 7: Run focused and workspace tests**

Run: `cargo test -p unrealizer-core --test ue2_writer --test ue2_character && cargo test --workspace`

Expected: writer round-trip and all existing tests pass.

- [ ] **Step 8: Commit the UE2 writer milestone**

```bash
git add crates/unrealizer-core/src/convert/write crates/unrealizer-core/src/package crates/unrealizer-core/tests/ue2_writer.rs crates/unrealizer-core/tests/ue2_character.rs
git commit -m "feat: write playable UT2004 skeletal character packages"
```

---

## Task 5: Implement deterministic skeletal-to-vertex animation baking and UT99 `.3d` output

**Files:**
- Create: `crates/unrealizer-core/src/convert/sample.rs`
- Create: `crates/unrealizer-core/src/convert/write/ut99.rs`
- Modify: `crates/unrealizer-core/src/convert/mod.rs`
- Modify: `crates/unrealizer-core/src/assets/ue1/vertex_mesh.rs`
- Test: `crates/unrealizer-core/tests/vertex_animation_bake.rs`
- Test: `crates/unrealizer-core/tests/ut99_writer.rs`

**Interfaces:**
- `VertexBakeOptions { sample_rate: f32, strict: bool }`.
- `bake_animation(mesh: &IrSkeletalMesh, skeleton: &IrSkeleton, animation: &IrAnimSequence, options: &VertexBakeOptions, report: &mut FidelityReport) -> Result<BakedVertexAnimation>`.
- `BakedVertexAnimation { frame_positions, frame_rate, sequence_name }`.
- `write_ut99_vertex_character(closure: &CharacterClosure, options: &VertexBakeOptions) -> Result<ConvertedPackage>`.
- `encode_vertex_mesh(mesh: &IrSkeletalMesh, report: &mut FidelityReport) -> Result<Vec<u8>>`.
- `encode_vertex_animation(frames: &[Vec<[f32; 3]>], report: &mut FidelityReport) -> Result<Vec<u8>>`.

- [ ] **Step 1: Write deterministic sampling tests**

Use a one-bone translation animation and assert that sample times at `0`, `1/sample_rate`, and the final frame produce expected vertex positions. Add tests for frame count, missing-track bind-pose fallback, non-finite values, and strict-mode rejection of sampling loss.

- [ ] **Step 2: Run focused tests and confirm the sampler is absent**

Run: `cargo test -p unrealizer-core --test vertex_animation_bake`

Expected: compilation failure because the baking API is absent.

- [ ] **Step 3: Implement animation evaluation**

Interpolate local translations and normalized quaternion rotations between neighboring keys, compute global bone transforms from the skeleton hierarchy, apply weighted skinning to each vertex, and sample exactly `round(duration * sample_rate) + 1` frames. Use the explicit configured sample rate; never derive it from wall-clock or iteration order.

- [ ] **Step 4: Implement UT99 vertex encoding**

Encode triangle topology, byte UVs, surface/material slots, and quantized vertex positions using the stride/layout accepted by the existing `.3d` reader. Reject meshes whose topology cannot fit the target format. Quantize deterministically and record scale/precision loss.

- [ ] **Step 5: Implement UT99 animation encoding**

Write frame data in the reader’s accepted frame layout, preserve sequence names/timing in the conversion manifest, and record that runtime `.3d` output does not carry arbitrary skeletal notify metadata.

- [ ] **Step 6: Add parse-back tests against the existing reader**

Write the generated `.3d` data into a temporary directory, parse it with `read_vertex_mesh`, and compare topology, vertex count, frame count, and sampled positions within the quantization tolerance.

- [ ] **Step 7: Run real UT99 `.3d` regression tests**

Run: `cargo test -p unrealizer-core --test vertex_animation_bake --test ut99_writer --test ue1_vertex_mesh`

Expected: generated fixtures round-trip through the existing reader and Marine/Naliskel real-asset tests remain green.

- [ ] **Step 8: Commit the UT99 baking milestone**

```bash
git add crates/unrealizer-core/src/convert crates/unrealizer-core/src/assets/ue1/vertex_mesh.rs crates/unrealizer-core/tests/vertex_animation_bake.rs crates/unrealizer-core/tests/ut99_writer.rs
git commit -m "feat: bake skeletal animation into deterministic UT99 vertex meshes"
```

---

## Task 6: Resolve skin textures and legacy material dependencies

**Files:**
- Create: `crates/unrealizer-core/src/assets/legacy_material.rs`
- Create: `crates/unrealizer-core/src/convert/dependencies.rs`
- Modify: `crates/unrealizer-core/src/ir/closure.rs`
- Modify: `crates/unrealizer-core/src/assets/character.rs`
- Modify: `crates/unrealizer-core/src/convert/write/ue2.rs`
- Modify: `crates/unrealizer-core/src/convert/write/ut99.rs`
- Test: `crates/unrealizer-core/tests/character_dependencies.rs`
- Test: `crates/unrealizer-core/tests/ue1_real_packages.rs`

**Interfaces:**
- `resolve_character_dependencies(package: &Package, data: &[u8], mesh: &IrSkeletalMesh) -> Result<DependencySet>`.
- `DependencySet { textures, materials, optional_audio, unresolved }`.
- `translate_legacy_material(...) -> IrMaterial`.
- `select_skin_dependencies(closure: &CharacterClosure) -> Vec<LogicalObjectId>`.

- [ ] **Step 1: Add dependency tests using the real UT99 texture package and a synthetic UE2 mesh**

Assert that only textures referenced by mesh material slots are selected, duplicate references are deduplicated, missing optional textures are reported as optional unresolved entries, and missing required slots fail closure validation.

- [ ] **Step 2: Run focused tests and confirm dependency APIs are absent**

Run: `cargo test -p unrealizer-core --test character_dependencies`

Expected: compilation failure for the new dependency functions.

- [ ] **Step 3: Implement UE1/UE2 legacy material translation**

Resolve texture object references through package exports/imports, use `translate_legacy_to_pbr` only as the canonical material bridge, preserve source surface flags, and record unsupported combiner/shader features as fidelity decisions. Do not import every package texture.

- [ ] **Step 4: Attach decoded texture IR and target-specific output data**

Use `assets::read_texture`, preserve decoded RGBA8 pixels for comparisons, and let each target writer choose P8 or another supported target representation. Make palette ordering deterministic and record alpha loss when applicable.

- [ ] **Step 5: Integrate dependency registration with the package graph**

Register selected texture/material objects before finalizing the UE2 or UT99 output graph. Required dependency failures must prevent output; optional dependency failures remain visible in the report.

- [ ] **Step 6: Run texture and dependency regressions**

Run: `cargo test -p unrealizer-core --test character_dependencies --test ue1_real_packages --test ue1_texture --test ue2_texture`

Expected: real UT99 texture decoding and new closure dependency tests pass.

- [ ] **Step 7: Commit the dependency milestone**

```bash
git add crates/unrealizer-core/src/assets crates/unrealizer-core/src/convert crates/unrealizer-core/src/ir crates/unrealizer-core/tests/character_dependencies.rs crates/unrealizer-core/tests/ue1_real_packages.rs
git commit -m "feat: resolve character skin and material dependencies"
```

---

## Task 7: Add character conversion API, strict mode, and fidelity reports

**Files:**
- Create: `crates/unrealizer-core/src/convert/character.rs`
- Modify: `crates/unrealizer-core/src/convert/mod.rs`
- Modify: `crates/unrealizer-core/src/lib.rs`
- Modify: `crates/unrealizer-cli/src/main.rs`
- Modify: `crates/unrealizer-cli/src/commands/convert.rs`
- Test: `crates/unrealizer-cli/tests/cli.rs`
- Test: `crates/unrealizer-core/tests/character_convert.rs`

**Interfaces:**
- `CharacterTarget::{Ut99, Ut2004}`.
- `CharacterConvertOptions { target, object, output, strict, sample_rate, include_audio }`.
- `convert_character(source: &Path, options: &CharacterConvertOptions) -> Result<CharacterConversionResult>`.
- `CharacterConversionResult { package, report, manifest }`.

- [ ] **Step 1: Add CLI dispatch tests before implementation**

Add tests that invoke the binary with `convert --to ut99`, `convert --to ut2004`, `--strict`, `--sample-rate`, and `--json`. Assert the JSON schema includes source, target, status, warnings/errors, fidelity decisions, counts, and runtime status.

- [ ] **Step 2: Run CLI tests and confirm targets are rejected**

Run: `cargo test -p unrealizer-cli --test cli`

Expected: new target assertions fail because the current dispatcher only supports the existing targets.

- [ ] **Step 3: Implement the library-level character dispatcher**

Read the named source closure, validate it, route `ut2004` to the UE2 skeletal writer, route `ut99` to the legacy writer when necessary, and preserve a native skeletal target path where the source/target representation is supported. Aggregate writer and dependency decisions into one `FidelityReport`.

- [ ] **Step 4: Implement strict-mode semantics**

Return an error before writing output when the report contains any `Lossy`, `Warning`, or unresolved required decision under `strict`. Non-strict mode writes output and returns the report with status `partial` when decisions are lossy.

- [ ] **Step 5: Extend the CLI surface**

Add `--strict`, `--sample-rate`, `--include-audio`, and named `--asset` handling to the existing `convert` command. Add `ut99` and `ut2004` to supported targets while retaining current `gltf`, `fbx`, `png`, and `ue45` behavior.

- [ ] **Step 6: Write reports consistently**

Serialize the same report object to stdout in JSON mode and to `--report` when requested. Human output should summarize counts, status, warnings, losses, and runtime state without hiding structured details.

- [ ] **Step 7: Run CLI and core conversion tests**

Run: `cargo test -p unrealizer-core --test character_convert && cargo test -p unrealizer-cli --test cli`

Expected: new target/strict/report tests pass and existing CLI tests remain green.

- [ ] **Step 8: Commit the public conversion API milestone**

```bash
git add crates/unrealizer-core/src/convert crates/unrealizer-core/src/lib.rs crates/unrealizer-cli/src/main.rs crates/unrealizer-cli/src/commands/convert.rs crates/unrealizer-cli/tests/cli.rs crates/unrealizer-core/tests/character_convert.rs
git commit -m "feat: expose bidirectional character conversion targets"
```

---

## Task 8: Add optional runtime smoke-test harness

**Files:**
- Create: `crates/unrealizer-core/src/convert/runtime.rs`
- Modify: `crates/unrealizer-core/src/convert/mod.rs`
- Modify: `crates/unrealizer-core/src/convert/character.rs`
- Modify: `crates/unrealizer-cli/src/commands/convert.rs`
- Test: `crates/unrealizer-core/tests/runtime_smoke.rs`
- Modify: `shared/test-packages.md`
- Modify: `PROGRESS.md`

**Interfaces:**
- `RuntimeStatus::{Passed, Failed, NotConfigured}`.
- `RuntimeConfig { ut99_executable, ut2004_executable, timeout }`.
- `run_runtime_smoke(target: CharacterTarget, package_dir: &Path, config: &RuntimeConfig) -> RuntimeResult`.
- `RuntimeResult { status, command, exit_code, stdout, stderr }`.

- [ ] **Step 1: Add environment-independent harness tests**

Test `NotConfigured` when `UNREALIZER_UT99`/`UNREALIZER_UT2004` are absent, command construction with a fake executable script in a temporary directory, and failed exit status capture. Tests must not require a proprietary game installation.

- [ ] **Step 2: Run the focused test and confirm the harness is absent**

Run: `cargo test -p unrealizer-core --test runtime_smoke`

Expected: compilation failure for the new runtime API.

- [ ] **Step 3: Implement bounded process execution**

Read executable paths from environment variables or explicit config, create/use an isolated temporary package directory supplied by the caller, execute the target’s headless verification command, capture stdout/stderr and exit code, and classify missing configuration separately from process failure. Do not run external commands during ordinary unit tests.

- [ ] **Step 4: Attach runtime status to conversion results and reports**

Run the harness only when explicitly enabled/configured. Keep parser/structural success separate from runtime status. Include the exact command shape and status in JSON without exposing unrelated environment secrets.

- [ ] **Step 5: Document fixture and runtime setup**

Update `shared/test-packages.md` with the required real UT2004 character fixture categories and environment-variable names. Update `PROGRESS.md` only with verified milestones and explicit runtime availability status.

- [ ] **Step 6: Run runtime harness and full tests**

Run: `cargo test -p unrealizer-core --test runtime_smoke && cargo test --workspace && cargo build --workspace`

Expected: harness tests pass; full workspace test/build results are recorded, with runtime game tests marked `not_configured` when executables are unavailable.

- [ ] **Step 7: Commit the runtime verification milestone**

```bash
git add crates/unrealizer-core/src/convert crates/unrealizer-core/tests/runtime_smoke.rs crates/unrealizer-cli/src/commands/convert.rs shared/test-packages.md PROGRESS.md
git commit -m "feat: report optional UT99 and UT2004 runtime smoke tests"
```

---

## Task 9: Add real UT2004 fixtures and complete round-trip acceptance tests

**Files:**
- Add or verify: `test-assets/HumanFemaleA.ukx`
- Add or verify: `test-assets/K_Female.ukx`
- Add or verify: `test-assets/Human.ka`
- Add or verify: `test-assets/T_CharacterSkins.utx`
- Create: `crates/unrealizer-core/tests/ut99_ut2004_roundtrip.rs`
- Create: `crates/unrealizer-core/tests/real_character_invariants.rs`
- Modify: `shared/test-packages.md`
- Modify: `PROGRESS.md`

**Interfaces:**
- Test-only helper `assert_character_invariants(before: &IrCharacter, after: &IrCharacter, tolerance: f32)`.
- Test-only helper `assert_report_has_no_silent_reference_placeholders(&FidelityReport)`.

- [ ] **Step 1: Add fixture manifest tests**

Require the real fixture manifest to identify one UT99 legacy character with multiple frames and one UT2004 skeletal character with multiple animations and skin slots. Skip only when fixture files are intentionally absent, and report the skip reason clearly.

- [ ] **Step 2: Add UT99 `.3d` → UT2004 round-trip coverage**

Read Marine and Naliskel, convert each to UT2004, parse the generated package, and assert mesh topology, bone/root validity, animation frame mapping, target references, and fidelity loss annotations.

- [ ] **Step 3: Add UT2004 → UT99 baked-output coverage**

Read the real UT2004 character, convert it to UT99 with a fixed sample rate, parse generated `.3d` output, and assert deterministic frame count, topology, decoded skin selection, and explicit sampling/quantization decisions.

- [ ] **Step 4: Add native skeletal invariant coverage where fixtures support it**

Compare skeleton names/parents, bind transforms, material slots, animation names/rates, and notify timing within documented tolerances. Do not assert byte identity across UE1 and UE2.

- [ ] **Step 5: Run the acceptance suite**

Run: `cargo test -p unrealizer-core --test ut99_ut2004_roundtrip --test real_character_invariants --test ue1_real_packages --test ue1_vertex_mesh`

Expected: real-asset round-trip tests pass when fixtures are installed; absent external fixtures produce explicit `not_configured`/skip output rather than false success.

- [ ] **Step 6: Update completion status only from test evidence**

Mark parser-level, structural, and runtime-level acceptance separately in `PROGRESS.md`. Do not mark the milestone complete until generated packages have no silent required references and configured runtime smoke tests pass.

- [ ] **Step 7: Commit the acceptance coverage milestone**

```bash
git add test-assets/ue2 crates/unrealizer-core/tests/ut99_ut2004_roundtrip.rs crates/unrealizer-core/tests/real_character_invariants.rs shared/test-packages.md PROGRESS.md
git commit -m "test: cover UT99 and UT2004 character round trips"
```

---

## Final verification checklist

- [ ] Run `cargo fmt --all -- --check`.
- [ ] Run `cargo clippy --workspace --all-targets -- -D warnings`.
- [ ] Run `cargo test --workspace`.
- [ ] Run `cargo build --workspace`.
- [ ] Run focused real-fixture tests for UT99 `.3d`, UT99 textures, synthetic UE1/UE2 characters, generated UE2 packages, and generated UT99 vertex output.
- [ ] Run configured runtime smoke tests; record `not_configured` rather than claiming runtime validation when executables are absent.
- [ ] Inspect generated JSON fidelity reports for source/target, counts, object mapping, lossy decisions, unresolved dependencies, and runtime status.
- [ ] Confirm strict mode refuses every lossy conversion and does not write output.
- [ ] Confirm no generated package contains placeholder required references.
- [ ] Update `PROGRESS.md` with evidence-backed status only.
