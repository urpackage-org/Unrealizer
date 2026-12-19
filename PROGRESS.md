# Progress

[December 15 UC2 Xbox BSP verification](stages/03-geometry/output/2026-12-15-uc2-xbox-bsp.md) covers 72 cooked map files and 58 PC controls. External mesh dependencies remain separate.

Current status of the ICM development stages. Every push and PR runs
`cargo build --workspace` + `cargo test --workspace` via
`.github/workflows/ci.yml`.

## Unreal II Golem bake and runtime (2026-12-16, rounds 6 to 8 on 2026-12-19)

**Status: gun grip, gun hold and borrowed moves fixed for 27 characters. Waiting for the owner's visual review.** MarineMedium, Aida and SkaarjLight were filmed in the UT2004 test sandbox beside the round 3 port and stock Natron. MarineHeavy was filmed beside MarineMedium. Nothing is installed to Steam, pushed or merged. In round 8, 27 of the 36 characters were rebaked, passed the in-game probe and were filmed. Kai, Neban, Tosc and the six U2XMP classes keep their earlier ports. Unreal II's see-through visors and loose hair now draw see-through, and MercFemHeavy's head shows through her plasma dome. Light skins look nearly white on film; the cause isn't settled.

- Guns hang from U2's `handpointR02` (Aida: `Bip01 R Hand`) and point where U2 aims them. The mesh is rescaled to the stock `MESH SCALE`.
- MercFem clips are rebased onto Aida's own resting pose, so her two-handed aim no longer splays.
- The runtime plays U2's arm hold over standing, walking, turning, running, jumping and crouch walking. Turns use the large-weapon clips. Skaarj clips carry the gun themselves.
- The walk test no longer drops characters on every step. Round 3 to 5 walk films are unreliable.
- MarineHeavy follows HeavyArmor's own rules: whole-body shots when still, and no separate gun hold while walking, turning or crouching. See [round 7](docs/findings.md#golem-round-7-heavyarmors-own-holds-and-whole-body-shots-2026-12-19).
- [Round 6 findings](docs/findings.md#golem-round-6-gun-grip-borrowed-clips-and-the-walk-test-2026-12-19) give the U2 rules and measurements.

Still open:

- Feet slide because UT2004 pawns run at 440 and U2's clips are authored for about 214. Speeding up the clips would fix the feet and change U2's timing.
- The port report still fails `weapons` on all three because the right hand differs from the stock pose, and `vehicles` on Aida and SkaarjLight. A few U2 loops have a visible seam in the source clips.
- HeavyArmor's hurt pose and its walking arms haven't been compared with U2. Skaarj leg twist is off because the source gives no yaw value. Network play and Windows 3369 are untested.
- [Golem bake](docs/ut2004-porting.md#opt-in-to-golem-agent-timing) and [runtime build](runtime/U2AnimRuntime/README.md) describe usage.

## Animation 1:1 Parity Across UE1–UE5 & `v0.3.32` Release (2026-12-16)

- **All 4 phases of Unreal Engine 1–5 animation parity shipped** (implemented with Codex `codex_run`, cross-family reviewed by Claude `sonnet`):
  - **Phase 1 — glTF Rotation Continuity & Adaptive SLERP Oversampling (`export/anim_resample.rs`, `export/gltf.rs`)**: normalizes every rotation key, aligns adjacent hemisphere signs, and subdivides `> 15°` steps with exact SLERP so glTF `LINEAR` playback matches Unreal SLERP.
  - **Phase 2 — Bind Scale, Animated `ScaleKeys` & Float/Morph Curves (`ir/animation.rs`, `assets/ue45/{anim.rs, acl.rs, anim_curves.rs}`, `assets/golem.rs`, `export/{gltf.rs, fbx.rs, curve_resample.rs}`, `viewer`)**: full bind scale + animated scale support (including ACL additive `1.0 + delta` and Golem `s_mask`/`s_data`), plus UE4/UE5 raw and cooked float/morph curves exported to glTF `"weights"` and `extras.unrealizer_curves`.
  - **Phase 3 — Full IR Migration to `SkeletonConvention::Standard`**: every bone `0..N` stores standard unconjugated local quaternions in IR; legacy ActorX/UE1–UE3 child conjugation lives strictly at format I/O boundaries. Verified `0.000e+00` delta across 154 real exported glTF/FBX files across UE2, UE3, Unreal II, and UE5.
  - **Phase 4 — Per-Asset Physical Unit Scaling (`ir/scale.rs`, `--scale physical|raw`)**: exports UE1–UE5 assets at true real-world meters (glTF) and cm (FBX) by default (`HumanFemaleA` `1.824 m`, `CH_Krall_Cine` `1.945 m`; Blender 5.3.1 animated glTF vs FBX `max_vertex_error_m = 4e-06`, `ok: true`), with `--scale raw` for raw `1 UU = 1 cm` round-trips.
  - **Canon sync**: synced `docs/findings.md` into Nexus `unreal_canon` (Claude `opus` review `submit-with-note` applied inline, `.canon_sync/v0332-write`, `sha256 8573ec8c`, 370 chunks, both independent `ask_canon.sh` probes ranked `#1` at `d=0.408` and `d=0.553`).
  - **Public release & automated fanout**: shipped via `urpackage-org/Unrealizer#155` (`5cdec34`), tag `v0.3.32` (`release.yml` `#49837074504`, 4 assets published live at `https://github.com/urpackage-org/Unrealizer/releases/tag/v0.3.32`), Mod Hub `urpackage/urpackage.github.io#62` (`342187c`, Pages `#49842811903` live at `urpackage.net`), and GitHub profile `urpackage/urpackage#27` (`de494a6`). Added `.github/workflows/release-fanout.yml` (`urpackage-org/Unrealizer#156`) so every future published release automatically announces to Discord `#unrealizer-news` (`#49848751102`) and syncs Mod Hub + GitHub profile (`#49850120528`). Dec 15 UT2004 WIP preserved on `wip/ut2004-paired-precision-2026-12-15` (`05c784d`).

## Cross-Engine Precision Character Porting (UE1–UE5) & `v0.3.30` / `v0.3.31` Release (2026-12-15)

- **`v0.3.31` compiler & canon-sync patch**:
  - Fixed `stage_precision_port_to_ut2004` to emit explicit `#exec MESH ORIGIN` and `#exec MESH SCALE X=1 Y=1 Z=1` directives (`LegacyMeshPlacement`) so `UCC.exe make` preserves 1:1 pawn scale instead of defaulting `MeshScale` to `(0,0,0)`.
  - Verified end-to-end sandboxed `UCC.exe make` compilation and binary read-back on UE5 Mode B1 (`female_common.uasset`, `0.080 UU` / `0.079°` round-trip across 89 clips) and UE3 Mode B2 (`CH_Krall_Cine.upk`, 51-part auto-ragdoll, 9/9 binary checks PASS, `0.178 UU` / `0.400°` round-trip).
  - Synced `docs/findings.md` into Nexus `unreal_canon` (Claude `opus` review `submit-with-note` applied inline, `.canon_sync/v0330-write`, `sha256 2fe0045a`, 364 chunks, both independent `ask_canon.sh` probes ranked `#1` at `d=0.322` and `d=0.289`).

- **Unified UE1–UE5 mathematical precision character porting (`convert/precision_retarget`, `ut2004_port/precision.rs`, `port-ut2004 --precision`)**:
  - Added `unrealizer_core::convert::precision_retarget` (`convention`, `collapse`, `rebind`, `motion_fit`, `gate`) supporting **Mode B1 (`rebind`)** (Horn similarity alignment, seam welding, pinned-joint bind deformation, L/R hemisphere guard, 8→4 weight folding, and joint-boundary inverse-edge-length Laplacian crease smoothing) and **Mode B2 (`preserve`)** (constant bone-length retargeting, collinear twist/roll distribution, analytical 2-bone limb IK for weapon holds & vehicle seats, and calibrated `ut_righthand` weapon grip solving).
  - Wired into `unrealizer port-ut2004` (`--precision`, `--retarget-mode auto|rebind|preserve`, `--export-glb <path>`, and `--from ue4|ue5` with automatic `.uasset` detection) and MCP `unrealizer_port_ut2004`, emitting ready-to-compile UT2004 `.psk`/`.psa`/`.tga`/`.uc` (`#exec MESH ATTACHNAME` for `righthand`/`head`/`back`)/`.upl`/Karma `.ka`/`port_report.json` packages plus optional `.glb` visual proof.
  - Verified across all 5 Unreal generations (`UE1` `marine`, `UE2` `lauren_body`, `UE3` `SK_CH_Krall_Crowd_02`, `UE4` `SK_Inner_Female1`, `UE5` `female_common`): `passed = true`, `0` bind flips, `0.000000` seam tear, `0` cross-limb leaks, `0` quat flips, `0.00°` loop seam, `1.000` barrel dot, `0.0%H` weapon error, and `0.6–4.3%H` vehicle Pass on every engine — beating the legacy porting pipeline head-to-head on UE1, UE2, and UE3, verified visually in Blender 5.3.1, and cross-family reviewed by Codex (`medium`) + Claude (`sonnet`).

## Vertex-to-Skeletal Animation Converter & `v0.3.29` Release (2026-12-14)

- **UT99 PS2-calibrated Vertex Animation → Skeletal Animation converter (`convert/vertex_to_skeletal`, `--bake-skeletal`, `--ref-rig`, `--max-bones`)**:
  - Added `unrealizer_core::convert::vertex_to_skeletal` (`weld`, `procrustes`, `ref_fit`, `ssdr`, `auto_rig`, `tracks`, `metrics`) converting any UE1 vertex-animated mesh (`LodMesh`, `Mesh`, loose `.3d`/`.mac`, 1995 `UNREAL.UNR`) into a rigged `IrCharacter` (`IrSkeleton` + skin weights + per-sequence `IrAnimSequence` bone tracks + optional `SpecialVerts` `Bone_weapon` track) across three presets: `game-ready`, `high-fidelity`, and `lossless` (pre-skinning glTF 2.0 residual morphs).
  - Supports both **Mode 1 (reference-rig guided)** via UV-barycentric / 3D surface correspondence + per-frame PC motion fitting (`0.137–0.231 UU` mean across all 5 UT99 PC ↔ PS2 pairs in `high-fidelity`, `0.000 UU` in `lossless`, 0 flips, 0 cross-limb leaks) and **Mode 2 (blind automatic)** classifying 10/10 real UT99/Unreal 1 characters and creatures (`Biped` + `General` MST for 4-arm `TNali`, quadruped `TCowMesh`, `SkaarjTrooper`; `0.117–0.226 UU` mean in `high-fidelity`).
  - Wired into `unrealizer convert --to gltf|fbx` and MCP `unrealizer_convert`, verified in Blender 5.3.1 (48-bone armature, 69 actions, pixel-matched 3×4 comparison sheet), reviewed cross-family by Claude `sonnet` + Codex `high` (all HIGH/MED findings fixed), and synced to Nexus `unreal_canon`.

## Export/MCP Parity, Classic Console Extras & `v0.3.28` Release (2026-12-14)

- **4-tier E2E suite 198/198 PASS (0 FAIL, 0 SKIP) across UE1–UE5 & classic consoles**:
  - **Test-suite & fixture fixes (`fix/e2e-tiers-fixtures-and-cases`, `48dd2ef`)**: repaired synthetic UE4/UE5 fixtures (`scripts/e2e/fixtures.py`) and updated UDK (`CH_LIAM_Cathode.upk`, `A_Character_Footsteps.upk`, `UT3/UDKFrontEndMap.udk`) and JumpCut (`A_UI_BigSelect01.uasset`, `--usmap` diagnostic) cases; `scripts/tests` `52/52` OK.
  - **Export & MCP parity (`feat/ue3-ue5-fbx-and-mcp-export-mesh`, `e085649`)**: added `convert --to fbx` across UE2–UE5 static/skeletal meshes, `export` for UE4/UE5 characters, `export-mesh` for UE1/UE3, MCP `unrealizer_export_mesh` (`35` MCP tools total), `unrealizer_convert` `fbx` schema, and `unrealizer_viewer_open` `ue`/`usmap`/`aes_key` forwarding. Reviewed by Claude `sonnet` (0 HIGH).
  - **Classic console extras (`feat/classic-console-extras`, `f2a6726`)**:
    - Xbox XACT `.xwb`/`.xsb` audio bank parser + Xbox ADPCM decoder + `Everything.xsb` cue names (`assets/xact.rs`, `codecs/audio.rs`, `export_sound.rs`, `batch.rs`, `scan.rs`), with `MAX_CUE_VISITS = 262_144` traversal cap.
    - Dreamcast PVRT YUV422/PAL4/PAL8 texture decoding (`codecs/texture/pvr.rs`) and `.DAT` placed actor recovery (`DM_AGONY_DC.DAT`, `assets/linear.rs`, `convert/map.rs`).
    - PS2 `.lin` embedded textures (`dm-agony.lin`, `common.lin`) and UC1 `.lin` placed `StaticMeshActor` recovery (`BR-Adrift.lin`, 430 frames / 73 placements).
    - UC2 Xbox `XPR1` textures (`Natives.xpr`, 368 PNGs) with `MAX_TOTAL_DECODED_BYTES = 512 MiB` DoS cap, external `.xpr` vertex/index buffers (`XboxStaticMeshes/S_LI_Architecture.usx`, 1,450 verts / 860 tris), and graceful skip of `.xpr`-external anim keys (`K_Weapons.ukx`).
    - Reviewed by Claude `sonnet` (0 HIGH; 2 MEDIUM DoS caps added in `c1c823b`), verified **198/198 PASS** on `scripts/e2e/run_tiers.py --tier all --mode full` and `13/13` Blender add-on tests.

## Post-`v0.3.27` Milestones (2026-12-14)

- **Movie/Photo canvas size presets & logo overlays (`urpackage-org/Unrealizer#146`, local `5fa9bea`)**:
  - Added `--size` canvas presets and `--logo*` overlay controls across `unrealizer movie`, `unrealizer render`, and the Viewer Movie/Photo panels (`crates/unrealizer-cli/src/commands/{movie,render}.rs`, `crates/unrealizer-viewer/src/{movie,photo}/`, `docs/movie.md`, `docs/viewer/photo-mode.md`).
  - Shared `photo::clamp_output_dimensions` across Photo and Movie renders, kept even-dimension rounding scoped to `Output::Video`, absolutized relative `Movie::load` paths, guarded non-finite logo parameters and narrow-canvas margins, and boxed `Command::Render` in the CLI enum.
  - Verified with OpenAI Codex (`medium`) cross-family review, `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace --locked`, and green public CI (`Security #49332906609`, `CI #49332906654`).
  - Also updated local-only release monitoring scripts (`scripts/monitor_release.py`, `scripts/extract_browser_page.js`; `52/52` `scripts/tests` passing).
- **UE3/UDK external `.tfc` discovery & UDK `v868` catalog refresh (`urpackage-org/Unrealizer#147`, local `4ad42f7`)**:
  - Extended `crates/unrealizer-core/src/assets/ue3/texture.rs` (`collect_tfc_dirs`) to resolve relative `source_dir`, walk up to 6 nearest-first ancestors (stopping before broad roots `/`, `/home`, `/tmp`, `C:\`), and scan case-insensitive sibling `Cooked*` directories lazily on the first `BulkPayload::External` mip.
  - Updated UE3 mesh docs (`493..=868`) and refreshed `Title::Udk` in `crates/unrealizer-core/src/games/catalog.rs` + `docs/games.md` (`.upk`, `.udk`, `.umap`, `.u`) after verifying real UDK 2015-02 `v868` character, weapon, and `SoundNodeWave` packages.
  - Verified with OpenAI Codex (`medium`) cross-family review, `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test -p unrealizer-core --locked`, `cargo test -p unrealizer-cli --locked`, and green public CI (`Security #49336061347`, `CI #49336061608`).
  - Nexus `unreal_canon` sync: `docs/findings.md` reviewed by Claude `opus` (`submit-with-note`, applied inline), written to `.canon_sync/pr147-write` (`sha256 bc99054d`), `ask_canon.sh` probes ranked `#1` (`d=0.403`) and `#1` (`d=0.461`).
- **Queued next**: UE1/UE2 console extras (Dreamcast `.DAT`/PVRT, PS2 `.lin` textures, UC1 `.lin`/XACT, UC2 `.xpr`/XACT), and full UE1–UE5 glTF/FBX/Viewer/Print/Blender/MCP parity sweep.

## Modern UE4/UE5 Readers & 4-Tier E2E Suite (`v0.3.27`, 2026-12-13)

- **Phase 1 modern UE4/UE5 reading upgrades (`feat/ue1-ue5-full-support`)**:
  - **UE 5.6+ IoStore AES-CTR (`archive/iostore.rs`, `archive/aes_key.rs`)**: `EncryptionIVs` parsing (`EncryptionIVCount`) and AES-256-CTR decryption for directory indexes and container blocks.
  - **ACL stripped & database-split animations (`assets/ue45/acl.rs`, `anim.rs`, `convert/character.rs`, CLI `convert`/`ue45`)**: `has_stripped_keyframes` bitset interpolation (`stripped_segment_header_t`) and `UAnimationCompressionLibraryDatabase` (`0xAC11_DB01`) chunk merging.
  - **Nanite-only & uncooked UE4/UE5 static meshes (`assets/ue45/nanite.rs`, `static_mesh.rs`, `bulk.rs`)**: UE5.0–5.4+ Nanite leaf cluster decoding (`Nanite::FResources`) when fallback LODs are stripped (with non-overlapping page and fan-out DoS guards), plus uncooked editor `FRawMesh`, `FMeshDescription`/`FStaticMeshDescriptionBulkData` (`FPackageTrailer`), and cached editor `RenderData`.
  - **Uncooked UE4.13+/UE5 skeletal meshes (`assets/ue45/skeletal_mesh.rs`, `skeleton.rs`, `props.rs`)**: Editor `FSoftVertex` / `SoftVertices` LOD models, `FSkeletalMeshModel`, and UE5.4+ `skip_class_serialization_control`.
  - **Uncooked `FTextureSource`, cubemaps, and texture arrays (`assets/ue45/texture.rs`, `material.rs`, `ir/texture.rs`, `codecs/texture/mod.rs`, CLI/Viewer)**: `FEditorBulkData` / `FPackageTrailer` / `TSCF_UEDELTA`, extended `TSF_*` formats, and multi-layer `TextureCube`/`Texture2DArray` support.
  - **UE5 `USoundWave` streamed chunks & codecs (`assets/sound.rs`, `assets/ue45/sound.rs`, `codecs/audio.rs`, `ir/sound.rs`, CLI/MCP/Viewer)**: `ESoundWaveFlag`, `PlatformCuePoints`, `FStreamedAudioChunk` `SeekOffsetInAudioFrames` / `"SEEK"` stripping, `UEOPUS` Ogg Opus wrapping, `BINKA`/`RADA`/`ADPCM` support.
  - **4-tier E2E test harness (`scripts/e2e/`, `scripts/tests/test_e2e_tiers.py`)**: Added offline-tested 4-tier E2E suite (`catalog_cases.py`, `fixtures.py`, `tier1_features.py`..`tier4_workloads.py`, `run_tiers.py`).
- **Verification & Review**: Independent Claude `sonnet` reviews passed across IoStore, Textures, Sound, ACL, Skeletal, and Static/Nanite (catching and fixing a crafted Nanite duplicate-page/dependency DoS in `nanite.rs`); `cargo test --workspace --locked`, `blender/tests` (13 OK), and `scripts/tests` (52 OK) pass cleanly.
- **Released `v0.3.27` & Canon Sync**:
  - Public PR: `urpackage-org/Unrealizer#145` (`5eb5f4c`), all 5 CI/Security checks green on Ubuntu + Windows (`CI #49212495500`, `Security #49212495505`).
  - Tag & Assets: `v0.3.27` published with all 4 release artifacts (`SHA256SUMS.txt`, Linux tar.gz, Windows zip, Windows setup exe) at `https://github.com/urpackage-org/Unrealizer/releases/tag/v0.3.27` (`release.yml` `#49212988303`).
  - Nexus `unreal_canon` sync: `docs/findings.md` reviewed by Claude `opus` (`submit-with-note`, applied inline), written to `.canon_sync/v0327-write` (`sha256 627e3882`), `formats` probes `#1`/`#1` (`ask_canon.sh` IoStore `#1` `d=0.473`, Nanite below wider multi-tier UC2 hits).
- **Queued for next session**: Remaining UE3/UDK gaps (external `.tfc` ancestor discovery, `v806`/`v868`/sounds catalog refresh), UE1/UE2 console extras (Dreamcast `.DAT`/PVRT, PS2 `.lin` textures, UC1 `.lin`/XACT, UC2 `.xpr`/XACT), and full UE1–UE5 glTF/FBX/Viewer/Print/Blender/MCP parity sweep.

## 100% Cross-Game Port Parity & Viewer UI Scale Fix (`v0.3.26`, 2026-12-13)

- **50/50 playable biped parity across UT99, UC2, and UT3 (`audit/cross-game-ports-360`)**:
  - `assets/ue3/anim.rs`: enforced `AnimSet` `bAnimRotationOnly` / `UseTranslationBoneNames` / `ForceMeshTranslationBoneNames` policy (eliminated `UT3WeldingRobotSB` `b_Neck` detachment).
  - `ut2004_port/adapters.rs`: clamped foreign `*_Common` UC2 child-bone translation stretch (`UC2SecurityBot1SB`, `UC2brockSB`); added neutral `Texture2D` fallback for UT3 `Texture2DComposite` crowd/FaceFX materials (`KrallCrowd01..03`, `TwinSoulsCrowd01..02`, `TwinSoulsCineMaleA/B`).
  - `ut2004_port/{calibrate.rs,motion.rs,port.rs,ut99.rs}`: added 2x slerp upsampling for coarse UC2 loops, loop whip/spike smoothing with sign-continuity re-pass, near-collinear elbow pole stabilization without bent-swing latching (`UT99SoldierSB`), and quadruped barrel skinning (`UT99TCowMeshSB`).
  - Permanent parity tests: added fast integration test suite [`crates/unrealizer-core/tests/parity_perfection.rs`](crates/unrealizer-core/tests/parity_perfection.rs) (`perfection_gate_on_real_test_assets`) and full local visual/frame gate [`scripts/parity_gate.py`](scripts/parity_gate.py). Verified fresh full run: **50/50** playable fighters pass `--compile --strict`, `verify-ut2004 --strict`, and `ut_righthand` attach (plus 2 non-biped props compiling cleanly), **0** anomalies across `97,730` audited frames (`4,200` clips), and **0** render/visual frame failures across 16 contact sheets.
- **Viewer `View > UI Scale` cutoff fix (`urpackage-org/Unrealizer#122`)**:
  - Moved `Shading`, `Backdrop`, and `Model Lighting` into fold-out submenus inside `View`, wrapped drop-down bodies in height-capped `ScrollArea`s (`unrealizer-viewer/src/app.rs`, `app_actions.rs`), and moved the custom backdrop color picker into a `Custom backdrop…` submenu with pointer-release commit (`prefs.rs`).
  - Added click-through `journeys.rs` regression coverage at `200%` and `250%` UI Scale on `1280×720` (`view_menu_submenus_stay_inside_window_at_high_ui_scale`, all 17 journeys passing).
- **Released `v0.3.26` & Canon Sync**:
  - Public PR: `urpackage-org/Unrealizer#124` (`a5718d6`), all 5 CI/Security checks green on Ubuntu + Windows.
  - Tag & Assets: `v0.3.26` published with all 4 release artifacts at `https://github.com/urpackage-org/Unrealizer/releases/tag/v0.3.26` (`release.yml` `#49140168894`).
  - Issue closed: `urpackage-org/Unrealizer#122` replied (`urpackage`) and closed (`completed`).
  - Nexus `unreal_canon` sync: `docs/findings.md` reviewed by Claude `opus` (`submit-with-note`), written to `.canon_sync/v0326-write` (`sha256 97a3af58`), `ask_canon.sh` probe rank `#1` (`d=0.346`).

## Full Functionality Audit & `v0.3.25` Release (2026-12-13)

- **15-area functionality audit (`fix/full-audit-polish` `b50fdac`, local `main` `3a7b45a`)**: Verified CLI, UE1–UE5 readers/converters, FBX + headless Blender animation checks, Character/Weapon Mixers + UT2004 sandbox `mix --install --compile`, 3D Print (`3mf`/`stl`/`obj`/glTF), Map Builder, Photo Mode (6 styles), Movie Mode (`matinee`/`import`, presets, `frame`, `render --draft`, `duel`), UnrealScript (`extract`/`outline`/`explain`), `port-ut2004`/`verify-ut2004`/`ragdoll` across UT99/U2/UC2/UT3, MCP server (`34` tools), live Xvfb `unrealizer-viewer` bridge (`8` viewer tools + glTF export), Blender add-on (`13/13`), `scripts/tests` (`43/43`), workspace (`1,078` unit/integration tests), and 7-game standard E2E (`383/383`).
- **3 fixes landed & reviewed (Claude `sonnet` post-build review)**:
  - `crates/unrealizer-core/src/script/help.rs`: added `Unrecognized member`, `Unrecognized class`, and `Unknown property` error explanations in `unrealizer script explain`.
  - `crates/unrealizer-core/src/ut2004_port/adapters.rs`: skipped modular UT3 accessory/armour meshes in default body selection (`CH_IronGuard_Male.upk` auto-picks `SK_CH_IronGuard_MaleA`), defaulted custom `*_Torso`/`*_Head` pairs to torso, and failed fast with `--asset`/`mix` guidance on modular-only packs (`CH_Corrupt_Male.upk`).
  - `scripts/e2e/audit_workflows.py`: tightened `script_explain` assertions and fixed `batch_mixed_folder` to read `batch-report.json`'s `"packages"` key.
- **Released `v0.3.25`**:
  - Public PRs: `urpackage-org/Unrealizer#120` (`b3f8134`, audit fixes) and `urpackage-org/Unrealizer#121` (`0636bc5`, release bump), all 5 CI/Security checks green on Ubuntu + Windows.
  - Tag & Assets: `v0.3.25` published with all 4 release artifacts at `https://github.com/urpackage-org/Unrealizer/releases/tag/v0.3.25` (`release.yml` `#49105780353`).
  - Mod Hub & Profile: `urpackage/urpackage.github.io#58` (`1d36419`) and `urpackage/urpackage#26` (`d85e5a1`).

## UT2004 Character Port Parity (local only, `feat/ut2004-port-core`, 2026-12-11)

- **Goal (owner)**: port characters from UT99, UC1, UC2, Unreal II and UT3 into UT2004 with measured 1:1 stock parity, so the release packs can be rebuilt with it. Not public; nothing pushed.
- **Done**: stock core-slot fill (turns, aim/burst, crouch aim, wall/double jump, weapon switch, hits with synthesized flinches); footstep `#exec ANIM NOTIFY` after `ANIM DIGEST`; stock timing parity (planted-foot speed on loco loops, one-shot lengths within 10%); per-frame two-bone weapon hold to the stock grip (`--keep-source-grip` opt-out, used for Xan Boss); seat height on `Vehicle_Driving`; `Sex=Female` from the shared female guess. Guide: `docs/ut2004-porting.md` (Status section); facts: `docs/findings.md`.
- **2026-12-11**: red/blue/green/gold team skins from each game's own team art (owner: keep each game's red/blue style, make gold/green the same way); swim clips retargeted from stock for rigs with none (UC2 Lauren, 0.36 deg max off stock); `scripts/release_lineup.py` + `docs/ut2004-port-lineup.md`.
- **2026-12-11 precision pass**: stock frame counts on weapon holds (gun hand 0% off stock); all 12 UT2004 attach tags on every port (live: gun 0.0 deg from stock, 11/11 attach); portcheck reads every frame; pelvis-tilt seat solve (0.2-1.9%); compiled read-back check (ucc floor 0.22 UU / 0.38 deg).
- **Measured (portcheck, pinned references, 11-character sandbox)**: timing pass on all, scale 11/11, team skins 11/11 (live `SetTeamSkin`), weapons within 4% of stock (Xan Boss by choice), retail 3369 soak 11/11. Vehicle seat PASS on all (0.3-2.5% of height, Krall 5.4%). Footing matched to stock (ground at most 1.9 UU; packs 2.2-8.8). Vs release packs: ports better on 38 measured items, release on 0, same 16 (scale and team skins, exact by the checklist rule). Xan Boss on the stock grip (owner 2026-12-11).
- **2026-12-11 voices + support hand**: every port has its own voice and effort sounds from its source game (`ut2004_port/voice.rs`, `--voice`, `scripts/port_voice_spec.py`), levelled to stock per role (portcheck sound PASS, within 0.4 dB); live probe 11/11 load and play them. Support hand 0% off stock on every port (clavicle reach + stock frame count). Lineup 38 better / 0 worse / 16 same; soak 11/11; 955 tests.
- **2026-12-11 effects**: every port runs its game's effect code from the release pack (UC2 bursts, breath, Raiden lightning, per-surface steps; UT3 spawn-in, cadence, FX controller; U2 steps and spawn; UC1 death moves; gibs) plus UT99's own footsteps; ragdoll chosen from installed `KarmaData` to fit the skeleton (fixes a retail crash on death for UC2/UT3 skeletons); live 3374-client check `scripts/verify_ut2004_fx_client.py`: 12/12 effects spawn, 12/12 die cleanly, Raiden lightning draws like the pack's. UC2 Raiden added (12th test port; `_Team_Diffuse` team art).
- **2026-12-12 Unreal II parity (`fix/unreal2-port-parity`, merged to public `urpackage-org/Unrealizer#119` `8a8388c` & local `main`)**: synced to `v0.3.24` and completed all **36/36** Unreal II character ports (30 Golem `.gem` + 6 U2XMP) — keeps Unreal II's own clips, fixes turn/strafe/stance alignment (`twist_trunk_back`, `turn_whole_clip`, `WalkF` + guarded eye-bone facing, Skaarj/Tosc `84/84` fills, compact Biped/`Dummy` foot normalization, upright world-space retargeting for story characters, seated `Vehicle_Driving` grip, alpha-blended `MattT.utx` `OpacityFallback` energy fields). Verified by `u2_frame_audit` (`36` chars, `3,024` clips, `80,696` frames, `0` critical failures), 360° & 12-clip visual review (`Hawkins`, `Tosc`, `Neban`, `Kai`, `Aida`, `Isaak`), live UT2004 6-character gameplay capture beside `Natron` (`done=true`, `0` bad lines), Claude `sonnet` + `opus` reviews, Nexus `unreal_canon` sync (`sha256 f4c345bf`), and green CI (`urpackage-org/Unrealizer#119`, `8a8388c`).
- **Open**: UC1 has no matching release character for the stock-merc test asset; U2 pack has no MarineLight.

## Viewer UX Polish Pass: Native File Pickers, Home Screen, Deep Search, Toasts & Text Size (`v0.3.21`, 2026-12-09)

- **Native OS file & folder pickers (`file_dialog.rs`, `actions.rs`, `app.rs`, `builder.rs`, `weapon_builder.rs`, `mapbuilder.rs`, `photo/panel.rs`, `print_panel.rs`)**: Added non-blocking `rfd 0.18` native pickers (Windows Explorer, Linux XDG desktop portal, macOS Finder) wrapped in `catch_unwind` across `File › Open File…` (`Ctrl+O`), `File › Open Folder…` (`Ctrl+Shift+O`), the Content Browser path bar, UE4/5 `.usmap`, Character/Weapon/Map Builder export and game-install folders, Photo Mode render output, and 3D Print save path.
- **Welcome Home screen & Recent Files (`app.rs`, `prefs.rs`, `browser.rs`)**: Replaced the empty startup viewport with a friendly Home card showing **Open File…**, **Open Folder…**, detected game install cards, and **Recent Files** (also in `File › Recent Files`, persisted in `viewer.json`, with stale-entry pruning on open instead of per-frame disk I/O).
- **Subfolder search & asset category filters (`browser.rs`, `app.rs`)**: Added debounced, cancellable background subfolder search (skipping symlink/junction cycles) with `Matches (N)` results and **Reveal in folder tree**, plus quick **All · Models · Maps · Textures · Audio** filter chips and a clear (`×`) button.
- **Collapsible Activity Log & toast notifications (`app.rs`, `prefs.rs`)**: Folded the bottom Activity Log behind a status-bar `📋 Log` toggle (default hidden, with unread warning/error count badge) and added hover-pausing toast banners displaying saved outputs, next-step hints, and a one-click **Open folder** button.
- **Cleaner navigation, plain-English labels & Text Size (`app.rs`, `app_actions.rs`, `anim.rs`, `viewport.rs`, `prefs.rs`)**: Shortened right-panel tabs (`Details`, `Character`, `Weapon`, `Map`, `Photo`) with full AccessKit labels and graceful wrapping at narrow/zoomed widths, removed the duplicate Details export button, replaced developer terms (`Default stance`, `Export 3D Model`, `Size (Unreal units)`, plain camera hints, `N viewable`), and added persisted **View › Text Size** (`85%–140%`, `Ctrl+=`/`Ctrl+-`/`Ctrl+0`) with egui's unclamped keyboard zoom disabled.
- **Verified**: `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace --locked` (139 viewer unit tests on public `main`, 13 click-through journeys including narrow 1000×700 @ 130% Text Size, 5 GPU golden renders, live bridge, `ui_glyphs`, and all core/print/CLI suites), `release-prep.py check` (`0.3.21`), CI `#48447109151` (`fmt`, `deny`, Linux & Windows) + Security `#48447109302`, and independent Claude `sonnet` cross-family code review with all HIGH/MED findings resolved.
- **Released**: Published `urpackage-org/Unrealizer#102` (`711c893`), `v0.3.21` tag + all 4 release assets (`https://github.com/urpackage-org/Unrealizer/releases/tag/v0.3.21`, `release.yml` `#48447859298`), Mod Hub (`urpackage/urpackage.github.io#46`, plus Workshop featured UC2 Total Conversion card `#47` `33697a2`, Pages `#48452362468`), `urpackage` profile README (`c9236fe`), Nexus Mods (`mods/2516`, v0.3.21 primary zip, 0.3.5 archived), ModDB (`downloads/unrealizer-v010`, v0.3.21 zip), GameBanana (`tools/25223`, v0.3.21 primary zip, 0.3.5 archived), and forum update replies on UT99.org (`#p156126`), OldUnreal (`#p105221`), and Epic Forums (`2879313/2`).

## Skinned-Character FBX Export + Skeletal Animations (`v0.3.19`, 2026-12-08)

- **`convert --to fbx` (`export/fbx.rs`, `commands/convert.rs`)**: UE1–UE3 skinned characters (packages, Unreal II `.gem`, ActorX `.psk`) now write one folder with a binary FBX 7.4 (`<Name>.fbx`), `textures/` and `closure.json`. The FBX carries real bone names, the bind pose (`LimbNode` + `BindPose` + cluster `TransformLink`/`Transform`), and every skin influence with no 4-bone cap, in Unreal centimetres (`UnitScaleFactor` 1). UE2 upright tilt is baked in; UE2 meshes get smooth fallback normals. No texture links or vertex (morph) animations yet.
- **Skeletal animations in FBX**: `<Name>.fbx` carries one take (`AnimationStack`) per animation, and `<Name>_Anims/<Seq>.fbx` holds each animation alone (skeleton + bind pose + one take), the layout Unreal needs because it imports every take of a file at one frame rate. Keys are baked to every frame (slerp), each file uses the lowest standard FBX `TimeMode` its keys fit (UE ignores `CustomFrameRate`), takes are whole frames and at least 1/30 s. Takes at rates no standard mode fits (35, 45, 51 fps) keep their own rate in custom mode and are listed in `<Name>_Anims/unreal_import_rates.json` for the import's "Custom Bone Animation Sample Rate".
- **Animation proof**: Blender 5.3 `scripts/blender-fbx-anim-check.py` (FBX takes vs glTF, skinned vertices at start/mid/end of every action) on 8 animated characters, 763 actions: all within 0.02 mm except 3 odd-rate takes that the all-in-one file resamples. UE 5.9 headless import of every per-animation file onto the character's Skeleton (`scripts/ue_fbx_skin_dump.py`) + `scripts/fbx_anim_compare.py`: all 763 import with matching length and frame count; bones within 0.05 mm, except 5 animations where the FBX SDK snaps a bone within 0.08 degrees of a 90-degree Euler Y (at most 1.1 mm; reported separately).
- **Writer rebuilt as a node tree** with binary and ASCII output; `export-mesh -o x.fbx` now writes binary (Blender refuses ASCII FBX) in centimetres (was metres).
- **Verified**: 9 FBX unit tests (binary read-back, every weight kept, Euler round trip, cluster inverse bind); `cargo test --workspace` (904 passed), `cargo clippy --workspace --all-targets`, `cargo fmt --check`; Blender 5.3 `scripts/blender-fbx-check.py` on 10 characters (positions ≤1 µm, bones ≤2 µm, weights match glTF); UE 5.9 headless import + `scripts/fbx_skin_compare.py` on the same 10 (every vertex, 0 lost influences across 116 vertices with 5–7 bones, max weight diff 1.5e-5, bones ≤0.00002 cm).
- **Released**: Published `urpackage-org/Unrealizer#91` (`1f6e400`), version bump PR `#92` (`7d0d5f7`), `v0.3.19` tag + all 4 release assets (`https://github.com/urpackage-org/Unrealizer/releases/tag/v0.3.19`, `release.yml` `#48189680007`), user guide PR `#93` (`7042398`: `command-line.md` `--to fbx`, `unreal-editor.md` FBX import steps), Mod Hub (`urpackage.github.io` / `urpackage.net` PR `#38` `9a0f73d`, Pages deploy `#48191224179`), and `urpackage` profile (`urpackage/urpackage#19` `57b9b75`). Public sync used a staged `.privacy-allow` for the owner's already-public name (copyright/trademark lines) and test placeholder paths.

## Deep-Test Fuzz, Unreal II, UDK v868, UC1 & UT4 NAS Sweep Fixes (`v0.3.18`, 2026-12-08)

- **Pure-Rust BC6H decoder, ASTC validator & Clippy cleanup (`codecs/texture/bc6h.rs`, `block.rs`, workspace)**: Replaced `texture2ddecoder` BC6H with a pure-Rust BC6H decoder (no panics/abort on fuzz inputs), enforced ASTC §C.2.24 bounds and §C.2.23 void-extent HDR finite-value guards, and resolved all 356 workspace `clippy -D warnings` lints.
- **Unreal II Legend licensees & empty-asset sweeps (`ue2/static_mesh.rs`, `assets/level.rs`, `scripts/sweep.py`, `scripts/showcases.json`)**: Recognized Unreal II `v110` licensees `1331 | 1585 | 2481 | 2609`, handled `lic=1331` `FBspSurf` 4-byte `PolyFlags2` and `lic=1585` `parse_static_mesh_u2_early` (`ImpactFX.u :: StaticMesh1`), guarded zero-extent static meshes, and updated `scripts/showcases.json` + `sweep.py` (`ut2004` + `unreal2` local sweep: `1,322` packages, `10,080` renders, `0` failures).
- **UDK `v868` meshes, maps & UE3 `.umap` routing (`ue3/static_mesh.rs`, `ue3/level.rs`, `convert/map.rs`, `commands/ue45.rs`)**: Added UDK `v868` `UStaticMesh` (`FkDOPBounds` `>= 770`, `>= 823`/`829`/`859`, `has_ps3_data` `>= 618`, `2|4`-byte indices), `FStateFrame` (`>= 691`), 60-byte `FBspSurf` (`>= 674`), `Content/` + sibling `Engine/Content/` map search discovery, and an 8-byte header sniff (`is_ue45_umap`) keeping UE3 `.umap` files on the legacy map loader (NAS `udk` sweep: `PASS (warnings)`, `234/0/0/0/49` packages, `671` static meshes, `20` maps / `40` matrix rows `28/12/0/0`, `722` renders, `0` failures).
- **UC1 Xbox `StaticMesh` (`common.rs`, `ue2/static_mesh.rs`)**: Skipped the 24-byte quantization header and read UC1 `v119/lic=28..=30` `FStaticMeshMaterial` (`u8 flag + CompactIndex`) natively while preserving standalone tagged struct walks (NAS `uc1` sweep: `116/116` static meshes `94/22/0/0`, `207` renders, `0` failures; remaining expected failures are `16` Xbox XACT `.uax` soundbank stubs and `System/MenuLevel.lin`).
- **Typed `EmptyAsset` & missing `.ubulk` distinction (`error.rs`, `ue45/{bulk,sound}.rs`, `assets/sound.rs`, `texture.rs`, `commands/batch.rs`, `scripts/sweep.py`)**: Added `ParseError::EmptyAsset` and `BulkPayload::MissingExternalFile` so lost external `.ubulk` files remain errors while stripped `SoundWave` stubs skip cleanly across `.pak` and loose batching (NAS `ut4` sweep: `PASS (warnings)`, `6251/0/0/0/7103` packages, `0` failures; 8-game NAS sweep total: `7 PASS (warnings)`, `1 FAIL`).
- **Verified**: `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `cargo build --release -p unrealizer-cli`, `PROPTEST_CASES=2000` release proptests, 60s `fuzz_texture` (1,258,621 runs, 0 crashes), `blender/tests` (13 OK), `scripts/tests` (43 OK), `showcase_build.py check`, independent Claude `sonnet` reviews, Claude `opus` canon review (`submit-with-note`), and `unreal_canon` sync (`sha256 caf11a18`, UDK probe rank #1; UC1 Xbox probe ranked below UC2 `engine_native`).
- **Released**: Published `urpackage-org/Unrealizer#88` (`0a8739b`), version bump PR `#89` (`4b15ea9`), `v0.3.18` tag + all 4 release assets (`https://github.com/urpackage-org/Unrealizer/releases/tag/v0.3.18`, `release.yml` `#48119686779`), Mod Hub (`urpackage.github.io` / `urpackage.net` PR `#36` `56d2346`, Pages deploy `#48121567087`), and `urpackage` profile (`urpackage/urpackage#17` `ecc658f`).

## Security, Windows, Parser & Automated Testing Audit (`v0.3.17`, 2026-12-08)

- **Path safety & filename sanitization (`export/gltf.rs`, `script.rs`, `mapbuilder.rs`, `build_map.rs`)**: Extended `sanitize_file_stem` to scrub Windows-illegal characters (`<`, `>`, `"`, `|`, `*`) and prefix DOS reserved names (`CON`, `PRN`, `AUX`, `NUL`, `COM1..9`, `LPT1..9`), and wired sanitized stems with collision deduplication into `script extract`, `MapBuilder::export`, and `build-map`.
- **Windows quirks & AMD parallel GPU deadlock (`golden_renders.rs`, `games/mod.rs`, `browser.rs`, `diagnostics.rs`, `prefs.rs`, `bridge.rs`, `main.rs`, `app.rs`, `mcp/viewer_tools.rs`)**: Fixed the Windows AMD parallel `wgpu` headless deadlock by sharing one `OnceLock<Mutex<(Device, Queue)>>` in `golden_renders`, added `strip_verbatim_prefix` to remove `\\?\` / `\\?\UNC\` prefixes before CLI display and Explorer launches, unified Windows config/bridge directories, guarded bare relative filenames from `create_dir_all("")`, added Windows rename retry and temp cleanup, and added `windows_subsystem = "windows"` + `CREATE_NO_WINDOW`.
- **Parser, decoder, viewer & print hardening (`ue3/anim.rs`, `ue45/skeletal_mesh.rs`, `ue45/static_mesh.rs`, `codecs/texture/block.rs`, `anim.rs`, `app.rs`, `app_bridge.rs`, `photo/mod.rs`, `cut.rs`, `solid.rs`, `stage.rs`, `commands/print.rs`, `mcp/tools.rs`, `README.md`)**: Added malformed-count/stride/pixel/block guards plus `catch_unwind` around `texture2ddecoder`, preserved `AnimPlayer` across material edits and bridge calls (`adopt_scene`), added `catch_unwind` across background UI workers and `bridge_opening` concurrency guard, downscaled oversized 16K photo budgets safely, fixed `split_to_fit`/`voxel_size`/`solidify`/v1 recipe staging in `unrealizer-print`, fixed `opt_json` explicit `null` fallbacks in MCP, and fixed two dead links in `README.md`.
- **Automated bug-finding harness (`proptest_parsers.rs`, `proptest_geometry.rs`, `fuzz/`, `deny.toml`, `ci.yml`)**: Added `proptest` suites for parsers/sanitizers/textures and 3D-print geometry (uncovering and fixing three real overflow/panic cases in `texture2ddecoder`, `voxel_size`, and `split_to_fit`), a standalone `cargo-fuzz` harness (`exclude = ["fuzz"]`), and `cargo-deny` CI checks.
- **Verified**: `cargo fmt --all --check`, `cargo fmt --manifest-path fuzz/Cargo.toml -- --check`, `cargo build --workspace --all-targets --locked`, `cargo test --workspace --locked` on both Linux and parallel Windows 11 AMD (`golden_renders` 5/5 in 2.50s, `unrealizer games` clean without `\\?\`), `cargo clippy --workspace --all-targets --locked`, local `cargo-deny check` (`advisories/bans/licenses/sources ok`), `python3 scripts/release-prep.py check` (`0.3.17`), Claude `sonnet` code review, and Claude `opus` canon review + `unreal_canon` sync (`sha256 aa469233`).
- **Released**: Published `urpackage-org/Unrealizer#85` (`44f9286`), docs PR `#86` (`c2e6826`), `v0.3.17` release + all 4 assets (`https://github.com/urpackage-org/Unrealizer/releases/tag/v0.3.17`), Mod Hub (`urpackage.github.io` / `urpackage.net` PR `#35` `c59b2a0`), and `urpackage` profile (`urpackage/urpackage#16` `a896109`).

## UE1/UE2 `TEXF_RGBA8` BGRA & Shader Envmap Specular Fix (`fix/ue2-rgba8-and-envmap-specular`, 2026-12-07)

- **UE1/UE2 `TEXF_RGBA8` byte swap (`crates/unrealizer-core/src/codecs/texture/mod.rs`)**: Fixed `decode_rgba8` to swap `[B, G, R, A]` (`D3DFMT_A8R8G8B8`) bytes into `[R, G, B, A]` (`decodes_ue_rgba8_from_bgra_bytes`), fixing blue-swapped classic UT99/Unreal skin textures.
- **UE2 `Shader` sphere envmap & `SpecularityMask` roughness (`crates/unrealizer-core/src/assets/ue2/material.rs`)**: Prevented `TexEnvMap` `Specular` nodes (including `TexModifier` chains) from baking into `EmissiveMap`, stopped maskless cubemaps from hitting the sphere-env branch, and smoothly blended roughness from `SpecularityMask` mean alpha (`(0.70 - 0.35 * mean_a).clamp(0.35, 0.70)`) when diffuse is present (`shader_sphere_envmap_skips_emissive_and_scales_sparse_mask_roughness`, `shader_cubemap_without_mask_does_not_mislabel_sphere_env`).
- **Verified**: `cargo fmt --check`, `cargo test --workspace` (0 failures), two independent Claude `sonnet` cross-family reviews, release binary rebuild + full 263-character re-render across `Hebeny` (1), `UC2 Pack` (36), `UT3 Pack` (76), and `UT99 Roster` (150) with visual contact-sheet inspection.

## Cinematic rendering & per-engine accuracy (`v0.3.16`, 2026-12-07)

- **Native GPU cinematic portrait pipeline (`photo/cinematic.rs`, `shader.wgsl`, `render.rs`, `photo/post.rs`)**: Added `Rgba16Float` linear HDR rendering, `CinematicStudio` 3-point softbox lighting with 16-tap Vogel-disk key shadows, AgX / AgX High tone mapping, 4-level HDR bloom, 85 mm f/2.2 Depth of Field with auto closest-eye / head-bone focus and symmetric macro scaling for small props, wrapped subsurface skin scattering, clearcoat armor, and glossy IOR 1.376 cornea shading (`--style cinematic` + Photo Mode UI controls + `--tonemap`/`--fstop`/`--bloom-threshold`/`--cinematic-materials` CLI & MCP flags).
- **Per-game physical calibration & missing texture wiring (`loaders.rs`, `ue45/material.rs`, `convert/character.rs`, `scene.rs`)**: Propagated `Title` game identity onto `ViewMesh` across loaders so UE1 (`0.01905` m/UU, PS2 `0.0065` when `Z > 200`), UE2 (`0.01905` + `SpecularityMask` coat modulation), UE3 (`0.02` + missing `apply_slot_maps` normal/emissive wiring + `Mhead`/`Fhead` & `IronGuard` tokens + non-pink Necris/Krall/Skaarj SSS), and UE4/UE5/glTF (`0.01` + newly wired `emissive_textures`, `emissive_color`, `roughness`, `metallic`, and authored-PBR guard) each render true to their engine.
- **Verified**: `cargo fmt --check`, `cargo test --workspace` (0 failures across all crates; 126 viewer unit tests, 17 viewer integration/render tests, 62 CLI/batch/MCP tests), 1920×1080 renders across UE1 (`UPak.u` `marine` & `Car1st`, `Marine_d.3d`), UT2004 (`MercFemaleA`), Unreal II (`Aida.gem`), UC2 (`K_Female.ukx`), UT3 (`CH_Krall_Cine.upk`), and cooked UE4 (`--ue 4.18 SK_Inner_Female1.uasset`), two independent Claude `sonnet` cross-family reviews, Claude `opus` canon review (`submit-with-note`), `unreal_canon` sync (sha256 `cacc6782`), `privacy-scan`, and GitHub Actions CI (`47935851234`) + `release.yml` (`47936525574`).
- **Released**: Published `urpackage-org/Unrealizer#82` (`977bea1`), `v0.3.16` tag + all 4 release assets (`https://github.com/urpackage-org/Unrealizer/releases/tag/v0.3.16`).

## Weapon seam plane clipping, 12 showcase mixes, & path cleanup (`v0.3.15`, 2026-12-07)

- **Sutherland-Hodgman seam clipping & weapon frame detection (`mixer/weapon/parts.rs`, `mixer/weapon/mod.rs`)**: Added `append_clipped_triangles` half-space polygon slicing along `stock_cut_t` / `barrel_cut_t` (interpolating normals, UVs, influences, and morph targets cleanly while excluding `Scope`/`Grip`/`Magazine`/`Hands`), cut-plane diameter/anchor snapping (`cut_plane_section`, `joint_anchor_and_diameter`), `dense_cut_t` sparse-tail trimming, horizontal-axis preference (`Z <= 1.15 * horiz_max`), and expanded UT3 `MF` / rear-bone matching (`detect_frame_with_rear`).
- **12 new showcase mixes & 3 Lego breakdowns (`presets.rs`, `docs/recipes/examples/`, `docs/showcases/`, `README.md`)**: Replaced the older 10 showcases with 6 new cross-engine character mixes (`necris-valkyrie`, `iron-commander`, `gold-corrupt-merc`, `cyber-merc-guard`, `heavy-welder-bot`, `krall-bio-mercenary`), 3 Lego-style part breakdown renders, and 6 new tri-era weapon mixes (`tri-era-sniper`, `stinger-rotary-minigun`, `crimson-rocket-cannon`, `plasma-rail-lance`, `lightning-sniper-carbine`, `tactical-assault-shock`) while keeping `night-merc.recipe.json` and `rocket-car.recipe.json` on disk.
- **Public path cleanup (`ue2_real_static_mesh.rs`, `ue2_character_closure.rs`, `docs/testing.md`, `scripts/test_all.py`)**: Scrubbed local workspace paths from tests and docs, updated `weapon_mixer_real.rs::ue1_three_weapon_mix_with_two_projectiles` for post-clipping triangle bounds, and synced `docs/findings.md` mixer audit notes into `unreal_canon` (sha256 `ecfdf8b5`).
- **Verified**: `cargo fmt --check`, `cargo test --workspace`, `scripts/release-prep.py check`, Claude `sonnet` code review, `privacy-scan`, and GitHub Actions CI + `release.yml` (`47914585860`).
- **Released**: Published `urpackage-org/Unrealizer#80` (`6316586`, `v0.3.15` tag + all 4 release assets), Mod Hub `urpackage/urpackage.github.io#31` (`6ac6f33`), and Profile `urpackage/urpackage#14` (`db4caeb`), plus updated local `~/.local/bin/unrealizer*` to `0.3.15`.

## Viewer one-click glTF export, direct `.recipe.json` opening, Quick Export, & MCP Setup (`v0.3.14`, 2026-12-07)

- **One-click glTF export preserving live material/texture edits (`export_mesh_with_materials`, `viewer/src/export.rs`)**: Added `File › Export glTF` (`Ctrl+E`), viewport toolbar, and Details panel buttons plus the `unrealizer_viewer_export` MCP tool (now **29** tools) so users and agents can export the open 3D model or mix with all live texture swaps, RGB tints, blend modes, unlit/two-sided toggles, and active pose baked cleanly.
- **Direct `.recipe.json` opening (`loaders.rs`, `builder.rs`, `weapon_builder.rs`, `app.rs`, `app_bridge.rs`)**: Double-clicking a recipe in the Content Browser, dropping it onto the window, passing it on startup, clicking `Open in Builder` in text view, or passing it to `unrealizer_viewer_open` opens and builds it straight in the Character or Weapon Builder.
- **Content Browser Quick Export (`browser.rs`, `export.rs`)**: Right-click any mesh, texture, sound, package, or archive entry and choose `Quick export` to save glTF, PNG, or audio directly to `Documents/Unrealizer/exports/` in a background thread.
- **One-step AI Assistant setup & Help link fix (`unrealizer mcp setup`, `ai_setup.rs`, `app_actions.rs`)**: Added `unrealizer mcp setup` (with safe `--write` JSON merge, symlink/permission preservation, UTF-8 BOM handling, and first-run `.bak` backup) and `Help › AI Assistant Setup…` in the viewer, and fixed `Help › User guide` (`DOCS_URL` now points to `docs/viewer/README.md` with a unit test guard).
- **Verified**: `cargo fmt --check`, `cargo test --workspace`, `release-prep.py check`, Claude Sonnet cross-family review + fixes, and live GPU E2E (`HumanFemaleA.ukx` material override + `TintedMerc.gltf` export + `night-merc.recipe.json` build + `mcp setup --write`).
- **Released**: Published `urpackage-org/Unrealizer#78` (`v0.3.14` tag + all 4 release assets), Mod Hub `urpackage/urpackage.github.io#29`, and Profile `urpackage/urpackage#13`.

## Built-in MCP server, live 3D viewer bridge, & AI transparency note (`v0.3.13`, 2026-12-07)

- **Unrealizer v0.3.13** published on `urpackage-org/Unrealizer` (`PR #75` merge `2f70543`, release `PR #76` merge `b54d67d`, tag `v0.3.13`, docs `PR #77` merge `2ec01fb`) alongside Mod Hub PR `#26` (`urpackage/urpackage.github.io`, `baecedf`) and profile PR `#12` (`urpackage/urpackage`, `a64e81d`).
- **Built-in MCP server (`unrealizer mcp`)**: Synchronous stdio JSON-RPC 2.0 (`2025-03-26` / `2024-11-05`) server inside `unrealizer-cli` with **28 tools**, **5 read-only resources**, and **5 prompts** covering game install detection, package/archive scanning, inspection, conversion (`gltf`, `ue45`, `ut2004`), texture/audio extraction, character/weapon mixing (`recipe_json`), map building (`starter` / `project_path` / `project_json`), 3D print prep, UnrealScript outline/explain/extract, archive unpacking, batch checks, and inline PNG previews, with logs strictly on `stderr` and `--output-dir` / `--allow-install` sandboxing.
- **Live 3D viewer bridge (`unrealizer-viewer` <-> `unrealizer mcp`)**: Loopback `127.0.0.1` TCP bridge secured by a 256-bit `getrandom` session token (`0600` `viewer-bridge.json`, `--no-bridge` / `UNREALIZER_VIEWER_NO_BRIDGE=1` opt-out) wired into `eframe::App::logic` so agents can auto-launch the viewer, open packages/exports/archives, frame/orbit the camera, switch shading/lighting/backdrops/skeleton overlays, swap/tune slot materials (`model_gen` race guard), scrub skeletal animations, and capture inline `image/png` viewport screenshots (capped at 4M pixels, opt-in overwrite).
- **Review, security audit, & live GPU E2E verification**: Fixed `RUSTSEC-2026-0649` / `RUSTSEC-2026-0650` (`serde_json 1.0.157`), applied Claude Sonnet cross-family review fixes, verified `HumanFemaleA.ukx` (`MercFemaleB`, 2 slots, 89 animations) live on Wayland + AMD Radeon RX 9070 XT with 3 visually inspected screenshots (`initial`, `slate_blue` + bone overlay + frame 5 + slot-0 tint, and `reset`), and added the public AI transparency note to `v0.3.13` release notes, `README.md`, and `docs/mcp.md`.

## Early UE4, Gears of War 1/3, ActorX `.psk`/`.psa`, & prototype compatibility (`v0.3.12`, 2026-12-06)

- **Unrealizer v0.3.12** published on `urpackage-org/Unrealizer` (`PR #73` merge `88c4171`, `PR #74` merge `930c11b`, tag `v0.3.12`) alongside Mod Hub PR `#25` (`urpackage/urpackage.github.io`) and profile PR `#11` (`urpackage/urpackage`).
- **Early UE4 (`4.0`–`4.11`)**: Version-gated `FPackageFileSummary` single-integer `ChunkID` (`278..326`, fixing `ue4=289` `DefaultLitSpriteMaterial.uasset`), `FPropertyTag` (`282`, `441`, `503`, `509`), pre-4.12 `UStaticMesh` `bUseHighPrecisionTangentBasis`, and pre-4.13 `FSkelMeshChunk4` skeletal meshes (`ElementalDemo` `--ue 4.8`: `36` -> `851` converted / `0` failed; `KiteDemo` `--ue 4.8`: `214` -> `1,143` converted / `0` failed; `13,354` UT4 `.pak` files verified readable).
- **Gears of War 1/3 UE3**: Pre-493 `FSoftVertex3` GPU skin skeletal mesh support (`COG_Anya.upk`, `SP_Birds.upk`), Gears 1 double-tag whole-file `.xxx` compressed stream unwrapping (`0x9E2A83C1` default `0x20000`), and Xbox 360 texture untiling for `(373, 0)` and `(689, 10)` (`0` failed and `0` unreadable packages across all `12/12` tested Gears 1/2/3/Judgment archives, with 3 giant shared game packages partial).
- **ActorX `.psk`/`.psa` & loose `.3d`**: Native `.psk`/`.psa` importer (`assets/psk.rs`) wired into `scan` and `convert --to gltf`, including 2002/UT2003 `VTXW0000` `u16 PointIndex + 2` pad (`18/18` NAS `.psk` files convert, `2/2` `.psa` archives scan); case-insensitive and `*_a.3d_nested` sibling lookup in `export-mesh3d` plus padded `0864v` frames (`Kralld.3d`; `22/28` tested `.3d` files convert, `B1EXP_D.3D`, `8ball3_d.3d` fixed).
- **Early prototypes**: `UE1 v54/0` `i32` outer (`FireEffect13.utx`), `UC1 v119/29` package names (`Weapons.ukx`), and `Warfare / Early UE3 LE v180..=194` package tables (`v186/0`, `0` unreadable).
- **Remaining limits**: `Unreal 0.88 v35` opens and converts textures/sounds while 1997 pre-v45 `UMesh` remains unsupported; 5 `unreal_200` chunk/flak `.3d` files use an unimplemented 3-byte vertex stride (`18`/`21`/`48`/`102` byte frames); 1995–1996 pre-package containers and empty server-only sound stubs do not convert.

## Sweep polish, Xbox 360 LZX, HDR/V8U8 textures, & UT3/UT4 skins (`v0.3.11`, 2026-12-06)

- **Unrealizer v0.3.11** published (`PR #71` merge `64cbaf3`, `PR #72` merge `4fcd05d`, tag `v0.3.11`) with Mod Hub PR `#22` and profile PR `#10`: Xbox 360 unpadded odd-uncompressed LZX (`420/420` UT3 `.xxx`), Gears 3 `v805` untiling, `PF_FloatRGBA`/`PF_V8U8` decoding, UT3 SeekFree outer walking, and UT4 `AO`/vector material resolution. Full 13-game sweep (`8,933,072` assets, `17,406` packages, `51,861` renders): **0 asset failures** across Unreal, UT99 (PC/DC/PS2), UT3 (PC/PS3/X360), and UT4.

## Viewer per-slot texture & shader picker (`feat/viewer-material-picker`, 2026-12-06)

- Added per-slot texture, shader, and material choosing and live editing in `unrealizer-viewer` (responding to ModDB user feedback):
  - **🎨 Pick…** window (`material_picker.rs`) with async candidate package discovery, package/export filters, Textures vs. Shaders/Materials filter, and custom package or image path loading.
  - **Content Browser right-click** (`browser.rs`) and **2D preview toolbar** (`🎨 Apply to model` in `app.rs`) to apply textures, shaders, materials, loose images, and archive `.uasset` entries straight to any model slot.
  - **Inline per-slot editor** (`app.rs`): Blend mode (`Opaque`, `Masked`, `Translucent`, `Additive`, `Modulate`), alpha cutoff, RGB tint, `Unlit`, and `Two-sided` toggles, plus per-slot `⟲` and `⟲ Reset all` while preserving camera framing (`viewport.rs`, `scene.rs`).
- Verified with `cargo test --workspace`, `cargo fmt --check`, and `tests/ui_glyphs.rs`.

## Prototype and pre-release archive compatibility (`feat/prototype-archive-compat`, 2026-12-06)

- **Unrealizer v0.3.10** published on `urpackage-org/Unrealizer` with Mod Hub (`urpackage.github.io`), profile README (`urpackage/urpackage`), public docs, and local docs synced.
- Added pre-v55 UE1 package tables and pre-v45 `UObject`/`UDatabase`/`ULevel`/`FSphere` (`v35..v42` and `v55` post-`None` `Parent`/`Group`), early-UE2 `SkeletalMesh`/`MeshAnimation`/`CompMips`/DXT sub-4x4 tail skip (`UTX v83/4`/`v94/14`, `Unreal II E3A v69/635` & `v83/635..763`), prototype BSP layouts (`UT2003 v100/25`, `Unreal Warfare v130..v144`, `Legend U2 v68/7+` & `v69/15+`), and Gears of War 1/2/3/Judgment Xbox 360 support (`BE v374`, `v584`/`v623` summary gates, whole-file `.xxx` LZX unwrapping, `v515+` `BoneColor`, `v806+` `FMultisizeIndexContainer`, packed Xbox 360 GPU vertices).
- Verified across eight extracted prototype sets (`0 failed` packages across all eight): `unreal98-beta.7z` (76 converted / 66 nothing / 0 failed), `Unreal 0.98` (120 checked / 0 failed), `UTX build 763` (88 converted / 16 nothing / 0 failed), `Unreal II 2000-09-12` (334 converted / 66 nothing / 0 failed; 2 truncated on disk), `Unreal II E3A` (103 converted / 7 nothing / 0 failed), `UT2003 927` (245 converted / 11 nothing / 1 partial on empty `TowerRockSet_t` / 0 failed), `Unreal Warfare` (46 converted / 0 failed; 2 corrupt on disk), and Gears 3/Judgment samples (4 converted / 1 nothing / 1 partial on HDR/V8U8 `physmask` / 0 failed).
- **Remaining limits:** earliest 1995–1997 pre-package containers (`Unreal Resource` / `Unrealfile`), console-only assets (Xbox `.xpr`, Dreamcast `.gdi`, PS2 `.lin`), and 1 Gears 3 Xbox 360 `Engine.xxx` multi-chunk LZX variant (`block type 5 is invalid`) / `GEARGAMEKOTH_SF.xxx` 1 mip-size mismatch (`T_COG_Rifle_shell`, 324 converted).

## UE1 short palettes (`claude/ue1-short-palette-8fcab7`, 2026-12-03)

- P8 textures whose `UPalette` holds 1-255 colors now convert; missing entries are padded black (see `docs/findings.md`). UT99 build 222 `UMenu.u` and `UWindow.u` go from partial (61 failed menu textures) to fully converted, and all 95 textures match the reference PNGs.

## Full asset sweep tooling (`test/full-asset-sweep`, 2026-12-03)

- `scripts/sweep.py` now accounts for every export. Each one gets a row in an asset ledger (`ledger/<id>.jsonl`: pass, warn, fail or skipped, with the reason), and `report` adds `MATRIX.md` (game x asset class) and `assets.jsonl`. Test tooling only; the CLI is unchanged.
- New checks: converted glTFs (no triangles, bad bounds, animations without keys, unresolved textures), a pose render of every mesh with a bone animation, tiny renders, transparent textures, silent or very short sounds, and music through `export-sound --all`.
- New sources: `.umd` containers, Dreamcast GD-ROM `.cue` dumps (read straight from the track files), `--standalone` console disc trees, and loose console files (`.lin` / `.dat` linear maps, `.pvr`, `.adx`). `sweep.py all --sources <json>` runs every game `unrealizer support` lists and reports the ones with no files as not tested.
- First runs: UT99 PC (274 packages, 719 renders, 3 minutes), UT99 Dreamcast from the 7z disc dump (257 meshes, 79 maps) and UT99 PS2 (388 textures, 56 maps): 0 failed meshes, maps or sounds; 1 Dreamcast `.PVR` did not decode.
- **First full run (2026-12-03)**: 12 sources, 8.67 million exports, 441,028 asset rows: 262,432 pass, 7,720 warn, 2,403 fail, 168,473 skipped. UT99 PC, Unreal Gold and UT99 PS2 have no failures. 2,085 of the failures are UC1 sounds and static meshes, which the catalog already lists as not done. The rest are in `docs/findings.md` ("Full asset sweep, first full run"): UC2 flat-plane static meshes (66) and maps (37), Unreal II `U2.u` textures (89), and a handful in UT3 Xbox 360 and UT4. UT2003, UDK and UE5 were not tested.
- **UDK added (2026-12-03)**: the 2015-02 release from the Internet Archive (`udkbeta-2015`), unpacked with `7z`, never run. Textures (2,670 of 2,863 convert, 20 fail, 173 skipped), sounds (701) and scripts (2,368 classes) convert. No mesh or map does: its packages are UE3 version 868, and the skeletal reader stops at 806 and the static mesh reader at 685. That is new reader work, so it waits for the freeze to lift. UT2003 and UE5 remain untested.
- **After the first run** (`fix/sweep-report-grouping`): UE4/UE5 archives are checked package by package (`list`, the written file, a textured render, `.umap` through `convert`), failures group by cause with asset names masked, `Default__*` objects are skipped, a render's PNG check retries over NFS, and `all --only` keeps the earlier run's records.
- **Limits**: `render` does not play UE1 vertex animation, so vertex meshes get no pose shot. UE3 `AnimSet` and UE4/UE5 `AnimSequence` packages are listed but not played (no mesh in the package). Texture size is not compared with the package. In a pak, a mesh gets no pose shot and only the one file `batch` writes per package is checked.

## v0.3.0 release (2026-12-03)

- Version bumped to `0.3.0` with `scripts/release-prep.py bump`; ships the v0.3 refinements (Tracks 1-4) and the feature-freeze polish passes below. Synced to `urpackage/Unrealizer` through `release-prep.py public-sync`.

## Feature freeze: bug fixes and UI/UX (from 2026-12-03)

No new features after v0.3. First pass (PR #60) came from clicking through the viewer in a live
window (Xvfb + software Vulkan, 1440x900) and probing the CLI with wrong inputs:

- **Viewer layout**: the right panel no longer grows over the viewport (the Weapon Builder tab used to take the whole window); tabs and the viewport toolbar wrap, the recipe row keeps Load / Save / Copy visible, dialogs open centred.
- **Viewer state**: leaving the Map Builder brings back the asset (or texture) that was open; builders bring the viewport forward over a texture/sound view; the asset returns in the bind pose after a 3D print preview.
- **Viewer clarity**: package badges come from the header (a UC2 `.unr` is no longer badged UT99); package contents are sorted by name with "N viewable of M exports"; untextured meshes say where the skin was looked for; symbols missing from the bundled fonts were replaced (`tests/ui_glyphs.rs` guards this).
- **CLI**: `convert --to ue45` fails clearly when there is no texture to write (it used to print `unimplemented_or_partial` and exit 0); wrong-command errors say what the package holds and point at `scan`; piping into `head` no longer panics.
- **Second pass**: Photo mode's Save to / Render / recipe rows stay pinned at the bottom of the tab (Render used to sit below the fold at 900 px); `convert` on a map sums up unresolved textures by package (DM-Praxis printed 43 names on one line; `map.json` still lists them all); `print` and `render` on a package with no mesh say what it holds and point at `scan`, like `export` does.
- **Not checked**: behaviour on a real GPU, and the builders' preset / install / compile flows, which need game installs.

## v0.3 refinements (`feat/v0.3-refinements`, 2026-12-03)

- **Track 1 — Easier Mixer (`unrealizer-viewer`, `unrealizer-core`)**: part nudges (`offset`/`rotation`/`scale`), 12 embedded showcase presets, portable `.recipe.json` load/save/copy (`<game>:<rel>`), 150ms camera-preserving Live preview, Class selection fix, `WeaponView` selector, and lazy `Retargeter`.
- **Track 4 — Richer UT2004 maps**: terrain `Rotation`/`Inverted`/`EdgeTurnBitmap`/`bHidden`/pan/rotate/axis mapping & corner-aligned `AlphaMap`, Mover brush `poly_flags`, external `Skins`/`MultiSkins`, `SkeletalMeshActor` + `Scale * RotOrigin * (pos - Origin)` baking, and UE1/UE2 `Light` parsing (`ue_light_hsv_to_rgb`).
- **Track 2 — Playable UT2004/UE5 installs & Weapon Mixer UE4/5 sources**: pure-Rust ActorX `.psa` writer, `#exec ANIM DIGEST ... USERAWINFO VERBOSE`, `weapon_files` (`Fire`/`AltFire`/`Pickup` + `AttachmentClass`), `plan_weapon_install`, UE4/5 weapon loading, reserved-package `ucc make` safety guards, non-blocking Viewer Compile UI (Character + Weapon), verified in sandbox `wine UCC.exe make` E2E builds (`NightMerc.u`, `RocketCAR.u`, `TwinCAR.u`).
- **Track 3 — Newer UE5 games**: UE5.4+ `FSharedImage` CPU-copy texture alignment & fallback, IoStore `FIoContainerHeader` + Zen `PackageId`/`ImportedPublicExportHashes` import resolution + World Partition `__ExternalActors__`/`_Generated_` map cell loading, and pure-Rust inline ACL `CompressedTracks` decoder (`ue45::acl`).

## v0.2.2 release (2026-12-02)

- **Diagnostics, bug reporter, update checker & release helper**: rolling 5-session log files (`log_dir`), `TeeWriter` output log capture, `last-crash.txt` panic hook, PII redaction (`<local path>`, Windows/macOS/Linux homes, secrets), optional 64 KiB asset header snapshot, in-app Bug Reporter dialog + pre-filled GitHub issue URL builder (`app.rs`, `diagnostics.rs`), background `urpackage/Unrealizer` GitHub release checker (`updater.rs`), and deterministic `scripts/release-prep.py` version check/bump/staging helper.
- **Cross-engine mixer & viewer animation fixes**: outward area-weighted smooth normals welded across UV seams for UE1/UE2/UC2 placeholder normals (`ir/mesh.rs`, `export/gltf.rs`), UE2/UE3 `load_source` sibling texture search & closure loading (`mixer/mod.rs`, `mixer/weapon/load.rs`), and glTF skin + animation track loading with `CubicSpline`/`Step` interpolation and safe zero-quaternion handling (`viewer/src/anim.rs`, `viewer/src/loaders.rs`).
- **Documentation, screenshots & showcase recipe pack**: refreshed viewer screenshots (`docs/viewer/*.png`), 10 cross-engine showcase mixes (`5` UT2004+UT3 characters, `5` UT99+UT2004+UT3 weapons) with shareable `.recipe.json` files and 1920x1080 renders, plus generated example gallery (`docs/recipes/examples/index.html`).

## v0.2.1 release (2026-12-02)

- UT2004 & UE2 material graph support (`Shader`, `FinalBlend`, `Combiner`, `ColorModifier`, `ConstantColor`, `FadeColor`, `TexModifier`s, `MaterialSwitch`, `MaterialSequence`, `ScriptedTexture`, `Cubemap`) across cross-package `.utx`/`.usx`/`.ukx` references.
- Alpha and texture decoding fixes: DXT5/BC3 alpha interpolation rounding, DXT3/DXT5 opaque color palettes, UE2 `bMasked`/`bAlphaTexture`/`bTwoSided`, and `TEXF_P8` masked/zero-alpha palette handling.
- 3D viewer & glTF export upgrades: opaque/masked, translucent, additive, and modulate render passes with `alpha_cutoff` and unlit shading, `alphaCutoff`/`doubleSided`/`emissiveTexture` glTF export, plus UE1 `PF_UNLIT`, Unreal II `.gem` shader flags, UT3 material blend/clip/unlit support, and UE4/UE5 `OpacityMaskClipValue`/`MSM_Unlit`/`BasePropertyOverrides`.

## v0.2.0 release (2026-12-02)

- Full cooked UE4 support (plus early UE5 readers), Blender add-on updates, and `.pak`/`.utoc` tree browsing.
- Desktop viewer upgrade: double-click image/audio/UnrealScript/text viewers and editors, 5 persistent UI themes (`Slate`, `Light`, `Warm Paper`, `High Contrast`, `Unreal Dark`), 7 viewport backdrops + custom color picker, bright studio lighting presets with camera fill light, exposure slider, `Clay` shading mode, and background-adaptive grid/overlays.
- Full-corpus fixes & E2E verification across all 7 installed Unreal games (`478/478` maps, `426/426` static mesh packages including UC2 `v140`, `416/416` texture packages / `17,088` PNGs including UC2 `TEXF_V8U8`/`TEXF_L6V5U5`/`TEXF_V16U16`/`TEXF_A8`/`TEXF_R5G6B5`, `318/318` audio packages / `13,121` clips, `9/9` workflows, UT3 StaticMesh `print`/`render`, UE4/5 `export-texture --all`, and `1,270` PC characters & weapons).

## UE4/UE5 games (2026-12-01, full UE4 support milestones 1–5)

Reads `.pak` v1-v11 (with natural patch sorting) and IoStore/zen archives (`--game`, `--aes-key`),
plus unversioned cooked files (`--ue`, `--usmap`, and automatic UT4 `4.16/4.15` hybrid detection).
Converts static meshes, skeletal meshes, cooked `USkeleton` + `UAnimSequence` (`--anim`),
`Material`/`MaterialInstanceConstant` PBR parameters & textures, `USoundWave` audio (Ogg/Opus/PCM->WAV),
and `.umap` levels (`StaticMeshComponent`, `Instanced`/`HISM`/`FoliageInstancedStaticMeshComponent`,
`SkeletalMeshComponent`, `LandscapeComponent` heightmaps, and punctual/sky lights) across the CLI
(`convert`, `export-mesh`, `export-texture`, `export-sound`, `scan`, `batch`, `print`, `render`),
Character Mixer, 3D Viewer (`.pak`/`.utoc` tree browsing, textured meshes, `.umap` preview, UE4/5 menu),
and Blender add-on. Checked on repak's 48 sample paks, real UT4 `.pak` (`Bio_Rifle_1p` + `Idle_BIO`/`Shoot_BIO`
verified in Blender 5.3, `Example_Map` 59/60 placements, `CTF-Face` 2,229/2,334 placements + 147 lights),
UE5.1 Clay meshes and textures, UE4.18 Code Vein (`SK_Inner_Female1`), and Bloodstained (`m01SIP_000_BG.umap`,
211 placements, 30 lights). Still open: ACL-compressed UE5 `AnimSequence`, World Partition streaming cells,
and UE5.4+ CPU-copy textures.

See [docs/ue4-ue5.md](docs/ue4-ue5.md).

> **Canon review note (2026-12-01):** Older stage summary lines below stating Stage 03 UE4/UE5 static mesh reading ("not started"), GUI ("no UE4/5 meshes ... yet"), and Stage 05 ("real UT3/UE4/UE5 sound samples") are superseded by the UE4/UE5 milestones above.

## Resume here (2026-11-29)

Restored from the NAS pack again on 2026-11-29. Phase C is merged (PR #31).
Phase D (D1–D2 merged in PR #33; D3a on `feat/d3-ue5-skeleton-writer`):

- **D1** (done): two real UE 5.7 editor samples in `test-assets/ue5/`
  (`female_common_Skeleton.uasset`, `female_common.uasset`) and the verified
  layout doc `stages/01-foundation/references/ue4-ue5-package-layout.md`.
- **D2** (done): exact UE4/UE5 summary, import and export table reader (no
  stride guessing) and a cooked writer that emits the verified -7 / ue4 522
  layout. `tests/ue5_real_packages.rs` checks both real samples.
- **D3a** (done 2026-11-29): UE5 `Skeleton` export payload reader and
  writer (`assets::ue5::skeleton`). The real UE 5.7 sample decodes and
  re-encodes byte for byte; MercFemaleA's 39 bones survive IR -> UE5
  Skeleton -> IR. Includes the UE 5.4+ complete-type-name property tags.
- **D3b** (next): wrap that payload in a full -9 / ue5 1018 `.uasset`
  (summary, names, imports, one Skeleton export) and check it in a UE 5.x
  editor. Then SkeletalMesh, then AnimSequence (needs a fresh UE 5.x editor
  save; the NAS projects have none).

Still open for C: the UE 5.8 Interchange import (UE 5.8 is offloaded to the
NAS). Spec:
[docs/superpowers/specs/2026-09-17-one-character-e2e.md](docs/superpowers/specs/2026-09-17-one-character-e2e.md).
Hard-won facts: [docs/findings.md](docs/findings.md) (synced to the Unreal
canon with `scripts/sync_project_canon.py`).

Tracer: `test-assets/HumanFemaleA.ukx` named mesh `MercFemaleA` (39 bones,
89 anims, 2490 verts, 2 Opaque PBR slots). First export is `MercFemaleB`
(31 bones) — use `read_character_named` / `load_ue2_closure(..., Some("MercFemaleA"), ...)`.
Skins: `PlayerSkins.utx` from the live UT2004 install
(`~/.steam/steam/steamapps/common/Unreal Tournament 2004/Textures/`, read only;
`~/Projects/Unreal` was cut down 2026-10-14 and now holds only `extracted/UC2004`, a reference tree). Do not use `DemoPlayerSkins.utx` for this tracer.

API: `unrealizer_core::convert::character::load_ue2_closure`, then
`export::gltf::export_closure`. CLI: `convert <ukx> --to gltf --asset MercFemaleA
--skins <PlayerSkins.utx> -o <dir>`. `validate_closure` still treats `texture_ref` as a slot index; do not
call it on real UE2 closures.

Evidence: `stages/03-geometry/output/2026-09-17-character-closure-phase-a.md`,
`stages/05-materials/output/2026-09-17-character-closure-phase-b.md`.

## Blender add-on (2026-12-01)

`blender/unrealizer_import/`: File > Import > Unreal Package runs the CLI and imports the
glTF with Blender's importer. Routes: `convert --to gltf` (maps, UE1 LodMesh, UE2/UE3
skeletal, UE4/UE5 `.uasset`/`.umap` + `--game`/`--ue`/`--usmap`/`--aes-key`/`--anim`; one mesh or all),
`export-mesh` (UE2 static), `export-mesh3d` (UE1 `.3d`). Verified on `blender/tests/test_cli.py`
(including `Bio_Rifle_1p` + animations and Code Vein `SK_Inner_Female1.uasset`) and the `bpy` 5.3 wheel.
Limits: UE2 skins need `--skins`; ACL UE5 animations are not supported yet.

## Map / character / weapon converters (started 2026-11-30)

Goal: `convert --to gltf` for maps, characters and weapons across UT99 and
UT2004 first.

- **UT2004 weapons**: already worked through the UE2 character path
  (`Weapons.ukx --asset Flak_1st --skins WeaponSkins.utx`: 34 bones, 8 anims,
  textures resolved).
- **UT99 weapons and characters** (done): UE1 `LodMesh` / `Mesh` reader
  (`assets::ue1::read_vertex_mesh_export`) with vertex animation exported as
  glTF morph targets plus one `weights` animation per `AnimSeq`. CLI:
  `convert <pkg.u> --asset <Mesh> --to gltf [--skins <utx>] -o <dir>`. All
  542 meshes in UT99 `BotPack.u`, `UnrealShare.u` and `UnrealI.u` convert;
  outputs pass the Khronos glTF validator with 0 errors. Player models
  (Soldier, Commando, ...) get their skins from the player class
  (`DefaultSkinName`), with the skin package found in `Textures/`.
- **UT99 maps** (in progress): `convert <Map.unr> --to gltf [--search <dir>] -o <dir>`
  writes `<Map>.gltf/.bin`, `textures/*.png` and `map.json`. BSP polygons
  (visible surfaces only) become one world mesh with per-texture materials;
  actors become child nodes with transform and `extras.class`; actors with a
  `Mesh` get the mesh placed (first frame). Textures and meshes in other
  packages are found by name next to the map and in `../Textures`,
  `../System`, `../StaticMeshes`, plus `--search` dirs. DM-Deck16: 4687
  triangles, 749 actors, 28/28 BSP textures. Pickups and decorations get
  their mesh from class defaults (walked across packages), movers get their
  brush geometry. DM-Deck16: 71 actors drawn.
- **Stock map batch (2026-12-01)**: all 83 UT99 and all 131 UT2004 maps
  convert with 0 failures. UT99: 947k BSP triangles, 5651 actors drawn,
  5049 textures resolved / 337 unresolved. UT2004: 1.07M BSP triangles,
  122,773 actors drawn, 9248 textures resolved / 345 unresolved. Khronos
  validator: 0 errors on every map checked (213 of 214).
- **UT2004 maps** (in progress): same command on `.ut2`. UE2 BSP read with
  its own node/surf layout; `StaticMeshActor`s place their static mesh;
  `Shader`/`FinalBlend`/`Combiner` materials resolve to their diffuse
  texture; UE2 class defaults give pickups their static meshes; UE2 static
  meshes now carry their per-section materials. CTF-Magma: 2037 BSP
  triangles, 223 actors drawn, 41 textures, Khronos validator 0 errors.
  Terrain converts (heightmap, holes, dominant painted layer per quad;
  ONS-Torlan: 30,930 triangles, validator clean). Not yet: layer blending, `Skins` overrides, skeletal-mesh actors (banners),
  emitters.

## Stage 01 — Foundation: ✅ Complete

Binary I/O, package parsing, and chunk decompression for all five engine
generations.

- `binary/` — endianness-aware `BinaryReader`/`BinaryWriter`
- `package/` — header, name/import/export tables, compact index, primitives,
  object refs, `.uasset` + `.uexp` pairing
- `compression/` — zlib, LZO, and LZX chunk decompression
- CLI — `unrealizer info`, `unrealizer list`

Audit:

| Criterion | Status |
|-----------|--------|
| Compact index round-trips (0, 1, -1, 127, 128, 16383, 16384, i32::MAX, i32::MIN) | ✅ |
| `info` prints correct metadata for one package per engine generation (UE1–UE5) | ✅ |
| `list` shows correct class names and object names | ✅ |
| No panics on truncated or corrupted input | ✅ |

Real samples: UE1 (`test-assets/ue1/`, including `Male1Skins.utx`) and
UT3 `test-assets/CH_Krall_Cine.upk` (v512, tables only — no inline
`Texture2D`). UE4/UE5 still have no third-party `.uasset` in
`test-assets/`; the cooked writer is round-tripped through our own
reader. See `shared/test-packages.md`.

## Stage 02 — Textures: ✅ Complete (v1 hub)

Texture deserialization, codecs, mipmap generation, export, and package
writing.

- Shared UE1/UE2 `UTexture` reader (`assets/texture.rs`): P8, raw RGB(A),
  L8, and DXT1/3/5 payloads -> RGBA8, full mip chains, palette resolution,
  `read_all_textures` batch API, UE1 `bHasComp` compressed-mip skip
- UE3 `UTexture2D` reader (`assets/ue3/texture.rs`): property list +
  inline `FByteBulkData` mip tail, `EPixelFormat` ordinal mapping; streamed
  `.tfc` bulk data reported as a clear unsupported error
- UE4/5 `UTexture2D` reader (`assets/ue4/texture.rs`): cooked platform-data
  loop, `FByteBulkDataHeader` (inline + `PayloadAtEndOfFile`-with-no-fixup),
  pixel-format-string mapping; `.ubulk`/compressed/UE5.4 CPU-copy data
  reported as clear unsupported errors. UE5 shares this layout (no per-mip
  `cooked` bool). Cross-checked against CUE4Parse source
- Generic property-tag parser (`package/property_tag.rs`): UE1-3
  compact-index tags + UE4/5 `FName`-pair tags with `HasPropertyGuid`
  handling — the groundwork `UObject::Serialize` needs before any class's
  custom binary tail
- UE4/5 package-header fixes (`package/header.rs`): `FileVersionUE5` field
  (missing before, silently shifted every field for real UE5 content) and
  the three historical custom-version container formats
- Codecs: `codecs/texture/` — P8 (+ `encode_p8` via `color_quant`), raw
  RGB(A), L8, BC1/2/3 (DXT1/3/5, hand-rolled + validated), and BC4/5,
  BC6H, BC7, ETC1/2, ASTC, PVRTC (via `texpresso`/`texture2ddecoder`),
  with generation-aware format-code resolution (UE1: 6/7 = DXT3/DXT5 vs
  UE2: 7/8; per UEViewer `GetTexturePixelFormat`)
- Mipmap regeneration (`convert/texture.rs`, Lanczos3 down to 1x1) and
  export (`export/texture.rs`) to PNG, TGA, and EXR (LDR upcast)
- Export: `unrealizer export-texture <package> [object] -o <out> [--mip N]`
  for every generation, with `--all` batch (UE1/UE2) and format chosen by
  output extension
- UE4/UE5 cooked `UTexture2D` writer (`convert/write/ue45.rs`): empty
  property list, strip flags, `bCooked`, one `PF_B8G8R8A8` platform-data
  entry with inline bulk mips. Export payloads are appended after the
  import table; `DependsOffset` marks that boundary so the import-stride
  heuristic does not swallow pixel data. Header offset patches are i32
  (an 8-byte `usize` patch previously smashed the next field).
- `unrealizer convert --to ue45` routes the named (or first) texture
  through `convert_texture` and writes a re-parseable `.uasset`.
- Generic UE3 package tables (validated on UT3 `CH_Krall_Cine.upk`):
  `HeadersSize` + i32 `PackageGroup`, i32 FNames, export tail
  (ComponentMap / ExportFlags / NetObjectCount+Guid / U3unk6C).

Validated against real assets: **all 119 texture exports** in the shipped
UT99 files decode end-to-end (7 skins in `Male1Skins.utx`, 112 textures in
`UPak.u`), covering square and non-square (128x256) mip chains that clamp
at 1x1, a degenerate single-mip 1x1 texture, and PNG round-trips. UE2
(DXT1/P8/L8) and the corrected UE1 RGB8/DXT5 code mappings are covered by
synthetic fixtures + codec unit tests until real UE2 assets are uploaded
(see `shared/test-packages.md`). UE3/UE4/UE5 deserializers, the property
parser, and the header fixes are covered by synthetic fixtures + regression
tests (cross-checked against CUE4Parse/UEViewer source) until real
`.upk`/`.uasset` samples are uploaded.

Since then, real **UE2/UC2** assets have been validated: **419 textures**
exported cleanly from `UC2PlayerPictures.utx` (195) and
`UC2PlayerSkins.utx` (224) — full mip chains, RGBA8 data, verified as real
image content (thousands of unique colors, alpha). This surfaced and fixed
a real-world gap: UC2 packages omit the `Format` property on textures, so
the reader now infers the pixel format from the base mip's byte count when
`Format` is absent (4Bpp -> RGBA8, 3Bpp -> RGB8, 1Bpp -> P8 with the
engine's grayscale-palette fallback, 0.5Bpp block-aligned -> DXT1), and
palette-less P8 textures get the default grayscale ramp (UC2
`UTexture::PostLoad` behavior) instead of failing. Known follow-up: a real
UT2004 package (`WarfareFonts.utx`) fails on an FString property with a
lone-surrogate UTF-16 — pre-existing, unrelated to the texture pipeline.

Audit progress:

| Criterion | Status |
|-----------|--------|
| Extract a UE1 P8 texture, export to PNG, visually verify | ✅ (t_blue, 256x256, 9 mips) |
| Extract a UE3 DXT5 texture, export to PNG, compare to UEViewer | ✅ `BlueDefense` from `EnvyEditorResources.upk` (32×32 DXT5, 6 mips, LZO bulk) |
| Convert UE1 .utx texture to UE4 .uasset, load in UE4 editor | ✅ convert path writes a cooked `.uasset`; decoded mips round-trip. Cooked packages are not editor-source — import the companion PNG in UnrealEd. |
| Round-trip: UE4 texture -> IR -> UE4, mip data is binary identical | ✅ decoded RGBA8 mips (IR is always RGBA8; DXT bytes are not preserved) |

Out of v1 hub scope: UE1/2/3 package writers, true HDR (f32) IR path,
`.tfc`/`.ubulk`/compressed bulk data, virtual textures, UE5.4+ CPU-copy
platform data, uncooked `SourceArt` for editor `.uasset` load.

## Character E2E — Phase A: ✅ Complete

Named UE2 closure loader `convert::character::load_ue2_closure` plus
`ue2::read_character_named`. Tracer `HumanFemaleA.ukx` mesh `MercFemaleA`:
**39 bones**, 89 anims, 2490 verts, 2 slots (`MercFemaleABodyA`,
`MercFemaleAHeadA`). First export in that package is `MercFemaleB`
(31 bones) — unnamed `read_character` is the wrong mesh.

Skins are imports from `PlayerSkins.utx` (105 MB under `~/Projects/Unreal`,
not in `test-assets/`). `DemoPlayerSkins.utx` uses different names
(`MercFem1_Body`) and does not resolve MercFemaleA slots.

`validate_closure` still treats `IrMeshMaterial.texture_ref` as a slot
index; real UE2 refs are package `ObjectRef`s. The loader does not call it.

## Character E2E — Phase B: ✅ Complete

Closure materials are now the PBR `ir::material::IrMaterial` (the stub type
is gone). `translate_legacy_to_pbr` maps real `EPolyFlags` (`PF_Masked`
0x02, `PF_Translucent` 0x04, `PF_Modulated` 0x40, `PF_AlphaBlend`
0x20000) and records roughness **0.8** / metallic **0.0**. Diffuse names
land on `base_color_map`. MercFemaleA's two slots are Opaque. Fidelity
`report.defaulted` lists those two defaults.

Spec: `docs/superpowers/specs/2026-09-17-one-character-e2e.md`.

## Character E2E — Phase C: 🟡 Blender-proven (UE 5.8 Interchange pending)

`unrealizer convert <ukx> --to gltf --asset <Mesh> --skins <utx>... -o <dir>`
loads the named UE2 closure and writes `<Mesh>.gltf`, `<Mesh>.bin`,
`textures/<Tex>.png` and `closure.json` (manifest + fidelity report).
`gltf::export_closure` adds one PBR material per mesh slot (tint, roughness,
metallic, alpha mode) and a `baseColorTexture` per resolved slot texture;
each section primitive points at its slot. `export_character` output is
unchanged. MercFemaleA: 2490 verts, 39 bones, 89 anims, 2/2 skins resolved.

Proof (interim): `scripts/blender-gltf-proof.py` imports the folder headless
in Blender 5.2.2 — skinned mesh, 39-bone armature, 89 actions, both textures,
`Idle_Rest` deforms the mesh — and renders a still. Evidence:
`stages/03-geometry/output/2026-10-20-character-gltf-phase-c.md`. Open: the
spec's UE 5.8 Interchange import.

## Stage 03 — Geometry: ✅ v1 complete (UE4/5 StaticMesh + collision hulls post-v1)

- UE1–UE3 skeletal meshes → IR → glTF (tested)
- UE1 vertex meshes (`.3d`) → IR → glTF with morph targets (tested)
- UE2 `UStaticMesh` → IR (float vertex/UV streams, sections, dropped kDOP
  collision tail) → FBX 7.4 ASCII and glTF 2.0 (`export/fbx.rs`,
  `gltf::export_mesh`, `unrealizer export-mesh -o out.fbx|out.gltf`;
  real UT2004 `EffectMeshes.usx` / `GeneralStatic.usx` v126; `PD_Hell.un2`
  is Unreal II v110 / pre-112)
- Real UE2 character: `HumanFemaleA.ukx` (v125) → 31-bone skeleton, glTF
- FBX exporter handles static and skinned meshes from `IrSkeletalMesh`
  (unit-tested both paths)
- UE3 (UT3) static meshes → glTF with diffuse textures (followed across
  cooked packages) and `RB_BodySetup` convex/box collision as `UCX_` nodes;
  all 1,967 UT3 environment meshes validate (2026-12-01). Static meshes
  (UE2/UE3) write back to UT2004 as ASE + TGA + `#exec` script
  (`convert --to ut2004`, untested in `ucc`).
- UE4/UE5 static mesh reading, cooked mesh writer, character→FBX: not
  started. Real UT3 (v512) skeletal meshes,
  animations, textures and sockets convert to glTF: all 27 stock weapon
  meshes and the `CH_Krall_Cine` meshes (2026-12-01). See `stages/03-geometry/CONTEXT.md`.

## Stage 04 — Animation: ✅ v1 complete (ACL / UE4 AnimSequence writer post-v1)

- UE1–UE3 keyframed animation → IR → glTF (tested)
- Real UE2: `HumanFemaleA.ukx` 89 sequences / 31 bones
- Decompression codecs (RemoveLinearKeys, BitwiseCompress, ACL),
  retargeting, re-compression: post-v1

## Stage 05 — Materials: ✅ v1 complete (UE3 expression graph post-v1)

- `IrMaterial` PBR canonical form + `translate_legacy_to_pbr`
- UE1 texture → PBR (Opaque, roughness 0.8) tested on `Male1Skins.utx`
- Cooked Material `.uasset` payload still a placeholder

## Stage 06 — Audio: ✅ v1 complete (openmpt render / SoundWave writer post-v1)

- `unrealizer export-sound <pkg> [obj] [--all] [--wav]` (2026-12-01): every
  `Sound`/`Music` in UE1/UE2 `.uax`/`.umx` (structured read; all 85
  `AmbOutside.uax`, 4 `PlayerFootSteps.uax`, `Chizra1.umx` → `.s3m`), UE3
  `SoundNodeWave` (raw WAV or PC Ogg bulk data), UE4/5 `SoundWave` (WAV/Ogg
  found by signature in the export or `.ubulk`). `--wav` decodes Ogg Vorbis
  in pure Rust (lewton) and renders tracker music via `openmpt123`/`ffmpeg`.
- `unrealizer pack-sound <wav|ogg...> --to ut99|ut2004 [--group G] -o Pkg.uax`
  writes a sound package (v69 / v128) that our reader round-trips byte for byte.
- Open: in-game check of written `.uax`; real UT3/UE4/UE5 sound samples (none in
  `test-assets/`); console codecs (XMA, MSF, Xbox ADPCM for UC2) and Bink Audio.

## Stage 07 — Archives: ✅ v1 complete (IoStore / encrypted PAK post-v1)

- `archive::pak` lists/extracts the Unrealizer `UPAK` test format
- `unrealizer batch` exports every `.utx` in a directory to PNG

## Stage 08 — Integration: ✅ CLI v1 complete (Tauri GUI / Nanite post-v1)

- CLI: info, list, browse, export, export-mesh, export-mesh3d, export-texture,
  export-sound, pack-sound, convert, batch, mix, games, weapon-info
- Character part mixer (prototype, 2026-12-01): `mixer::{summarize, mix}` +
  `games::{detect_installs, plan_character_install, apply_install}`, CLI `mix`
  and `games`. Proven by `tests/mixer_real.rs` (UT2004 head/arm swaps; a UT2004
  body rebound onto the UE 5.7 skeleton). Installs into UE5 projects as glTF;
  UT99/UT3/UT4 installs are planned but blocked on package writers.
  See [docs/character-mixer.md](docs/character-mixer.md).
- Mixer round 2 (2026-12-01): seams weld along cut rings; `export::psk`
  (ActorX, read back exactly in `tests/psk_real.rs`); UT2004 installs write
  PSK + `#exec` import script + skins + `.upl`, built by the game's
  `ucc make` (not yet run in UT2004).
- Weapon part mixer (prototype, 2026-12-01): `mixer::weapon::{load_weapon,
  load_projectile, mix_weapon, write_weapon_folder}`, CLI `mix` (weapon
  recipes) and `weapon-info`, viewer Weapon Builder tab. Splits weapons into
  body/barrel/stock/scope/grip/magazine/hands, places parts by anchors, follows
  skinned and UE1 vertex animation, pairs fire modes with any projectile class
  or mesh. Proven by `tests/weapon_mixer_real.rs` (UPak.u UE1 weapons, UT2004
  Cannons.ukx, cross-engine mixes). UE4/5 sources and UE3 class defaults
  pending. See [docs/weapon-mixer.md](docs/weapon-mixer.md).
- Fidelity notes on `ConvertedPackage`; convert `--report`
- CI: `cargo test --workspace`
- GUI: `unrealizer-viewer` (2026-12-01), an egui + wgpu 3D asset viewer with
  an Unreal-editor theme. Opens UE1/UE2/UE3 meshes through the core readers
  and converted glTF; content browser tree (folders, detected game installs,
  packages, meshes), details, output log, view modes,
  skeleton overlay, animation playback, UT99 maps, RMB+WASD fly camera, and
  a Character Builder panel over the part mixer (build, export, install),
  and a Weapon Builder panel over the weapon mixer (build, export).
  Limits: no UE4/5 meshes or UE2/UE3 maps yet. See
  [docs/viewer/README.md](docs/viewer/README.md).
- Nanite, plugin system: post-v1

### v1 CLI surface — M1 (done)

- New CLI commands `unrealizer browse` and `unrealizer convert`, both with `--json` output mode for AI/automation use.
- `IrMaterial` added to the IR layer (`ir/material.rs`) and a conversion stub module (`convert/material.rs`) so materials have a place to live before the first target-package writer.
- `info`/`list` honor the new `--json` flag.
- Test suite added for `browse`/`convert` dispatch and JSON output.

### v1 writer skeleton — M2 start (done)

- `ConvertedPackage` builder added in `convert/write/mod.rs`: shared in-memory bag for a target-engine package under construction (target, source path, warnings/errors, body bytes, export entries, fidelity note).
- UE4/UE5 package writer skeleton in `convert/write/ue45.rs`: `write_material` and `write_texture` entry points. Texture payloads were placeholders at this checkpoint; replaced 2026-09-17 (see Stage 02 cooked writer). Material payloads remain placeholders.
- Library re-exports: `ConvertedPackage`, `write_material`, `write_texture`, `convert_material`, `convert_texture` from `unrealizer_core` so the CLI and GUI call the same surface.
- `convert_material` / `convert_texture` dispatcher in `convert/mod.rs` routes to the `ue45` writer; unknown targets return a clear `NotImplemented` error.
- `Package` helpers for the convert path: `export_by_name`, `texture_by_name(package, raw, name)`, `material_by_name` (stub, not-implemented), and a top-level `package::read_package` helper. New error variants `MissingExport` and `NotImplemented` added to `ParseError`.
- CLI `convert --to ue45` opens the source package, routes a texture export through the library, and writes the converted package to `--output`.
- `supported_targets()` updated to list `ue45`; test updated accordingly.

### UE4/UE5 package writer body — M2 (done)

- Real UE4/UE5 `.uasset` serialization in `convert/write/ue45.rs`: writes a full `FPackageFileSummary` header (modern -7 legacy file version, optimized custom-version container, folder name, package flags, name/export/import counts and offsets, depends offset), a name table (fixed-length FStrings), an export table (one entry per `ExportEntry`, with placeholder compact indices/flags/serial size), and an empty import table.
- `write_package(&ConvertedPackage) -> Result<Vec<u8>>` is the core entry point: builds the header with backpatched offsets (total header size, name offset, export offset, import offset), writes the name table, writes the export table, and writes the import table position.
- `materialize_material` / ` materialize_texture` build a `ConvertedPackage` from an `IrMaterial` / `IrTexture` with a minimal name table and a placeholder export entry; `write_material` / `write_texture` combine materialization + `write_package` and stash the bytes in the package body.
- The written packages parse back through the existing `Package::parse` path (header + name table + export table round-trip; export entries carry placeholder indices so the parser doesn't choke — real name/index wiring comes with per-export uobject serialization).
- Test suite: writer produces the package tag, produces bytes large enough for header+name+export tables, material/texture write paths return a package with a body and a fidelity note, and the material/texture round-trip writes are structurally consistent.
- Known v1 limitation at this checkpoint: export table indices were placeholders (0); per-export UObject payloads were not yet written. **2026-09-17:** texture exports now write a cooked `UTexture2D` (`PF_B8G8R8A8`, inline mips) and payloads are appended after the import table. Material payloads remain placeholders. See Stage 02.

> **Canon review note (2026-11-29):** Stage 01 'UE4/UE5 still have no third-party .uasset' is stale: test-assets/ue5/ holds two real UE 5.7 editor saves (D1). The cooked writer now writes payloads after the depends map (summary, names, imports, exports, depends, payloads), not right after the import table, and per docs/findings.md it is not yet UE-loadable, so the Stage 02 'load in UE4 editor' tick means re-parse plus PNG import only.
