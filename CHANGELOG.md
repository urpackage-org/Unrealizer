# Changelog

Every Unrealizer release, newest first, from its release notes. Downloads are on [Releases](https://github.com/urpackage-org/Unrealizer/releases).

## v0.3.38 (2026-12-30)

Unrealizer v0.3.38 fixes missing or mismatched materials, animation errors and skin-weight reporting across UE1–UE5 conversions.

- PSK and PSA exports keep shared material edges and smoothing groups intact. Weight transfer preserves distinct texture IDs and names, even when two materials share a texture. Ambiguous bone names now produce an error instead of merging tracks.
- UC2 imports find companion animation files relative to the source package. A damaged optional Common set now produces a warning and leaves the character usable.
- The viewer and glTF exporter keep UE3–UE5 normal and glow maps on the right material slots. Unlit signs keep their colour, brightness and cutouts when the same image supplies the base and glow. For separate maps, glTF embeds a combined image for external viewers and keeps the originals.
- For glTF, `convert`, `batch`, `export-mesh` and the UE4/5 level exporter report how many vertices lost weight at the four-joint limit and the largest share discarded. Invalid joint references fail before the exporter can overwrite an existing texture.
- Direct UE4/5 glTF conversion and viewer scene export now finish writing temporary files before replacing an existing export. The next export to the same files recovers an interrupted batch. If another program saves during rollback, Unrealizer keeps the edit and reports where it saved the backup. Use a filesystem that supports atomic moves and replacements. Use a regular file for `--report` on these conversions.
- UE1 meshes keep more of their original surface flags. This release also fixes loose weapon triangles and fallback textures for wet and ice surfaces.

Rust callers using full struct literals need to supply the new fields on `IrSkeletalMesh`, `GltfStats`, `MapClosure` and `StaticMeshClosure`. See [the conversion notes](https://github.com/urpackage-org/Unrealizer/blob/v0.3.38/docs/findings.md#ue1ue5-conversion-audit-2026-12-29) for measured limits and examples.

## v0.3.37 (2026-12-27)

Unrealizer v0.3.37 unlocks Unreal Championship 2 Xbox compact sound banks and external weapon animations, hardens glTF 2.0 color export and UE5.9 compatibility, addresses 50 CodeQL security and code-quality alerts across Rust and Python, and updates core Rust dependencies.

What changed:
- Classic Xbox console parity (UC2 / UC1): added compact XACT WBND v3 entry support (`assets/xact.rs`), unlocking 177 previously unreadable UC2 `.xwb` banks (7,211 WAVs across 182 of 183 banks, with clean `Unsupported` reporting for WMA), added UC2 Xbox `_uma.xpr` external animation loading (`assets/ue2/anim.rs` and `xpr.rs`, unlocking 376 animations across 24/24 `XboxAnimations/K_Weapons.ukx` weapons), and updated `docs/games.md` / game catalog notes for UC1, UC2, and UE5.
- glTF 2.0 and UE5.9 compatibility: clamped `baseColorFactor`, `roughnessFactor`, and `metallicFactor` to `[0.0, 1.0]` with finite-float guards, kept `alphaCutoff` finite and `>= 0.0` (no upper bound in glTF 2.0), folded HDR `KHR_lights_punctual` light color peaks into `intensity` to preserve hue and satisfy the Khronos glTF validator, added finite scaled light `range` and position guards, and returned a clear `Unsupported` diagnostic for uncooked UE5 `AnimationSequencerDataModel` sequences with no cooked compressed tracks.
- Security and code quality: addresses 50 CodeQL alerts across Rust (bounded loopback bridge test reads, renamed UI widget ID parameters, test vector helpers, explicit format args) and Python scripts/Blender add-on (context-managed file I/O, dead code removal, clean exception handling), and updated `tracing`, `tracing-subscriber`, `oozextract`, `libc`, and `ab_glyph` in `Cargo.lock`.

## v0.3.36 (2026-12-25)

Unrealizer v0.3.36 is a deep stability and accuracy release fixing over 70 issues across file safety, UE1 to UE5 asset readers, UT2004 character porting, the 3D viewer, UnrealScript editing, CLI/MCP, 3D printing, and release scripts.

What changed:
- File safety and output protection: shared `OutputGuard` checks now protect inputs and foreign files across CLI, viewer exports, mixers, builders, movie renders, and UT2004/UT3 compiles against symlinks, path detours, and Windows NTFS hard links, and failed image/file saves keep the previous file intact.
- UE1 to UE5 readers and exports: fixed UE1 rigged-mesh axes, placement (`MeshScale`, `MeshOrigin`, `RotOrigin`), skeletal weight bounds, tilted-actor smooth normals, masked loose PCX skins, hidden-only `.3d` rejection, and placed rigged actors in UE1 maps; fixed UE2 grouped animations, colors, and Unreal II Golem rules/runtime; fixed UE3 animation set discovery, materials, collision boxes, and batch static mesh conversion; improved UE4/UE5 optional top mips, UE4.23 to 4.25 animations, landscapes, materials, and `scan` version prompts; fixed glTF/FBX importer compatibility, FBX texture vertical orientation, and surround sound channel order and lengths.
- UT2004 porting, retargeting, and mixing: made UT99 ports, borrowed clips, and UE1 vertex-to-skeletal bakes deterministic across runs; improved precision weapon grips, bone-loop validation, team colors, heads, and ragdolls; fixed loose head/armor attachment placement, weapon empty-slot name reservation, and Map Builder scale, yaw, and textures.
- Viewer, UnrealScript editor, CLI, MCP, and 3D print: preserved UTF-16 and UTF-8 BOM script encodings and external edits, bound compile approvals to their exact plan, wired Save & Quit conflict modals, reserved builder export folders, preserved exact export indexes, fixed morph clips and background audio prep, matched Photo Mode `game_scale` to recipes, preserved user arguments in `unrealizer mcp setup`, and added rigged UE1 (including `ecaMesh`) 3D printing plus shared-corner hole filling with repeatable outputs.
- Scripts and packaging: pinned base commit SHAs before automated PR edits in `scripts/release.py`, rechecked live branch tips before deleting refs in `tidy-branches`, documented `PREFIX` uninstall usage in `packaging/linux/install.sh`, and expanded unit test coverage across helper scripts.

## v0.3.35 (2026-12-24)

Unrealizer v0.3.35 is a broad stability and bug-fix release covering file safety, UT2004 character porting, UE1 to UE5 asset reading, the 3D viewer, CLI/MCP, and 3D printing.

What changed:
- File and game-install safety: protected stock UT2004 Karma ragdolls (`Human.ka`, `Alien.ka`, `Bot.ka`, `Skaarj.ka`, `jugg.ka`, `intro.ka`) and stock `.upl` lists from accidental overwrite, added pre-staging ownership checks for character/weapon mixers and builders, restored `.u` backups when a failed `ucc` compile leaves a partial file, preserved clean `UT2004.ini.bak` backups, and rolled back newly added `EditPackages` lines on failed compiles.
- UT2004 character porting: fixed precision-mode weapon orientation and verifier barrel-axis checks, emitted all 13 UT2004 attachment tags in precision mode, resolved UE2 `AnimNotify_Script` footstep notify names (`PlayFootStepLeft`/`PlayFootStepRight`) with gait retiming, emitted the `SkeletonMesh = None` link-gun Karma crash guard for custom-ragdoll ports even without `--voice`, and fixed `--compile` exit codes and `--strict` compiled round-trip checks.
- Maps, textures, and UE1 to UE5 readers: restored Unreal II terrain heightmaps and native `FTerrainLayer` parsing, restored UT2003 `v117/25` and `v119/25` packed static mesh materials, preserved UE4/UE5 mirrored actor transforms and `bAbsolute*` attachment flags, prevented same-named textures from collapsing into one PNG in glTF/map exports, guarded cyclic import tables, and fixed UE3 (`Fixed32NoW`, `VariableKeyLerp`, `ConstantKeyLerp`, `PrePivot`, `MaterialInstanceTimeVarying`, section bounds) and UE4/UE5 (Zen import alignment, `Texture2D` writer import, UE4.21 to 4.25 animation fallback, pre-4.12 struct arrays, additive animation guard, non-unit bind scale, `bUseRawDataOnly`, raw bone map, UE5.4+ control bytes, in-package static mesh materials) edge cases.
- Retargeting and mixing: preserved single-spine rotation, made weight-transfer welding seam-aware with normal tie-breaking, switched rest-pose alignment to deterministic dual-quaternion blending, merged modified weapon fire modes without dropping untouched modes, deprioritized IK/helper bones in rig landmark matching, and respected `--asset` for UE1 mixer sources.
- Viewer, CLI, MCP, and 3D print: added unsaved-edit confirmation for closing script tabs or quitting the viewer (including minimized windows and Map Builder-stashed text), preserved recipe metadata and cleared Undo history on recipe loads, fixed Matinee shot-file overwrite paths, fixed archive World Partition loading, `Level` row double-clicks, oversized texture clamping, and scene ID caching, disambiguated colliding `batch` outputs, returned clean errors on >4 MiB MCP replies and missing `browse --object` targets, avoided MCP restart path collisions, and fixed `print <weapon recipe.json>`.

## v0.3.34 (2026-12-22)

Unrealizer v0.3.34 brings UT2004 character porting into the 3D viewer, fixes native file picker start folders on Windows and Linux, and updates core dependencies.

What changed:
- **Viewer Character Porting tab (`Port to UT2004`)**: pick any UE1–UE5 character source, choose Auto, Precision (UE1–UE5), or Unreal II Golem Bake (`.gem`), run porting on a background thread with a live PASS/WARN/FAIL/SKIP report card, open the staged folder, or preview the exported `.glb` directly in the viewport. Includes preflight overwrite/collision guards, symlink-safe atomic staging, and a shared UT2004 install compile lock.
- **Native OS file picker fix**: dialog start folders now normalize to full absolute paths (without Windows `\\?\` verbatim prefixes) so both Windows Explorer and Linux XDG Desktop Portal open in the right directory when launched with relative paths.
- **Dependency updates**: upgraded `thiserror` to `2` and `sha2` to `0.11`.

## v0.3.33 (2026-12-21)

- Merged Unreal II Golem bake (`--golem-bake`), `U2AnimRuntime`, DXT1/DXT5 `TexAlpha` compression, safe animation pruning, and `TexAlpha` masked `FLAGS=2` for UT2004 weapons.
- Enforced Clippy `-D warnings`, SPDX headers, Photo Mode + Builder AccessKit accessibility labels, LZX fast-path unit tests, and Linux CI Vulkan golden render verification.

## v0.3.32 (2026-12-16)

Unrealizer v0.3.32 brings UE1-UE5 animation export and rig math to 1:1 parity, and exports characters at real-world scale by default.

What changed:
- Smooth glTF rotations: every rotation key is normalized, hemisphere-aligned, and subdivided with exact SLERP whenever a step exceeds 15 degrees so glTF playback matches Unreal.
- Bone scale and animation curves: bind scale and animated ScaleKeys now carry through UE4/UE5 (raw, compressed, and ACL including additive scale), Unreal II Golem, glTF, FBX, and the viewer. UE4/UE5 raw and cooked float/morph curves export to glTF weights and extras.
- Unified skeleton math: internal rigs now use standard unconjugated quaternions across every reader, exporter, viewer, mixer, and converter, with legacy ActorX child conjugation isolated at file boundaries.
- Real-world physical scale by default: glTF and FBX exports now apply each engine's physical unit size (and UE2 MeshScale) so UE1-UE5 characters land at true human height in Blender and UE5. Pass `--scale raw` to `unrealizer convert` if you want raw 1 UU = 1 cm coordinates instead.

## v0.3.31 (2026-12-15)

### What's Changed
* fix(port-ut2004): emit explicit MESH SCALE/ORIGIN for precision ucc make compile (v0.3.31) by @urpackage in https://github.com/urpackage-org/Unrealizer/pull/152

## v0.3.30 (2026-12-15)

### What's Changed
* feat(port-ut2004): UE1-UE5 mathematical precision character porting solver (v0.3.30) by @urpackage in https://github.com/urpackage-org/Unrealizer/pull/151

## v0.3.29 (2026-12-15)

### What's Changed
* docs: add UP badge to showcase and viewer images by @urpackage in https://github.com/urpackage-org/Unrealizer/pull/149
* Vertex-to-skeletal animation converter & v0.3.29 by @urpackage in https://github.com/urpackage-org/Unrealizer/pull/150

## v0.3.28 (2026-12-14)

### What's Changed
* Add canvas size presets and logo overlay controls to Movie and Photo modes by @urpackage in https://github.com/urpackage-org/Unrealizer/pull/146
* feat(ue3): ancestor/sibling .tfc discovery and UDK v868 catalog refresh by @urpackage in https://github.com/urpackage-org/Unrealizer/pull/147
* Export/MCP parity, classic console extras, and v0.3.28 by @urpackage in https://github.com/urpackage-org/Unrealizer/pull/148

## v0.3.27 (2026-12-14)

### What's new in v0.3.27

- **UE 5.6+ IoStore AES-CTR:** Reads `EncryptionIVs` and decrypts directory indexes and container blocks.
- **ACL animations:** Supports stripped-keyframe clips (`has_stripped_keyframes`) and database-split animation packages (`UAnimationCompressionLibraryDatabase`).
- **Nanite and uncooked static meshes:** Decodes Nanite-only UE5 meshes without a fallback LOD (`Nanite::FResources`), plus uncooked `FRawMesh`, `FMeshDescription` (`FPackageTrailer`), and cached editor render data.
- **Uncooked UE4.13+/UE5 skeletal meshes:** Reads editor `SoftVertices` and `FSkeletalMeshModel` meshes, including UE 5.4+ class serialization headers.
- **Textures, cubemaps, and arrays:** Reads uncooked UE5 `FEditorBulkData` textures and extended pixel formats alongside multi-layer `TextureCube` and `Texture2DArray` assets.
- **UE5 SoundWave audio:** Reads modern UE5 flags, cue points, `FStreamedAudioChunk` `SEEK` tables, `UEOPUS` (Ogg Opus framing), `BINKA`, `ADPCM`, and raw `.rada` extraction.

Formats without public sample files in this repository are verified against deterministic synthetic test fixtures.

## v0.3.26 (2026-12-13)

Cross-game UT2004 character port parity across UT99, Unreal Championship 2, and UT3, plus a fix for the `View > UI Scale` menu cutoff in the viewer.

Everything here is still in testing. Check what you convert before you share it, and please [report problems](https://github.com/urpackage-org/Unrealizer/issues).

- **Viewer `View` menu & `UI Scale` fix (#122):** Moved **Shading**, **Backdrop**, and **Model Lighting** into submenus under **View**, made drop-down menus scroll cleanly in short or scaled-up windows, and moved the custom backdrop color picker into its own submenu so dragging a color keeps the menu open.
- **UT99, UC2, and UT3 character port fixes (50/50 playable parity):**
  - Enforced UE3 `AnimSet` translation rules (`bAnimRotationOnly`, `UseTranslationBoneNames`, and `ForceMeshTranslationBoneNames`) so foreign bone offsets like `UT3WeldingRobotSB`'s neck track do not stretch meshes.
  - Clamped foreign `*_Common` donor child-bone translation stretch in UC2 ports (`UC2SecurityBot1SB`, `UC2brockSB`).
  - Restored missing skins on 7 UT3 crowd and cinematic characters (`KrallCrowd01..03`, `TwinSoulsCrowd01..02`, `TwinSoulsCineMaleA/B`).
  - Smoothed coarse 2–12 frame loops (`2x` midpoint slerp/lerp), healed loop quaternion spikes, stabilized near-collinear elbow poles (`UT99SoldierSB`), and kept horizontal quadruped barrels (`UT99TCowMeshSB`) rigid on the torso while blending lower legs.
- **Parity tests:** Added `parity_perfection.rs` and `scripts/parity_gate.py`.

## v0.3.25 (2026-12-13)

Full Unreal II character porting fixes for UT2004, plus cleanup from a full feature pass across CLI, viewer, and MCP tools.

Everything here is still in testing. Check what you convert before you share it, and please [report problems](https://github.com/urpackage-org/Unrealizer/issues).

- **Unreal II UT2004 character ports (all 36 characters):** All 30 Golem `.gem` characters and 6 U2XMP `.ukx` characters now match stock UT2004 speed, facing, stance, floor height, weapon hand placement, and energy shaders. Story and alien characters with custom rigs (Aida, Isaak, Kai, Neban, Tosc, Hawkins) keep their native clips and retarget missing UT2004 slots in world space.
- **UT3 modular pack handling:** `unrealizer port-ut2004` now picks the full body mesh in mixed UT3 character packs (like `CH_IronGuard_Male.upk`) instead of a modular accessory piece, defaults custom torso/head pairs to the torso, and prints clear `--asset` and `mix` instructions on modular-only packs (like `CH_Corrupt_Male.upk`).
- **UnrealScript error help:** `unrealizer script explain` now covers `Unrecognized member`, `Unrecognized class`, and `Unknown property` compiler errors.

## v0.3.24 (2026-12-13)

UI scaling, and MCP setup for opencode, Qoder and Jan. Both were asked for in [Discussion #103](https://github.com/urpackage-org/Unrealizer/discussions/103). Thanks, Gusher.

Everything here is still in testing. Check what you convert before you share it, and please [report problems](https://github.com/urpackage-org/Unrealizer/issues).

- **UI Scale:** View > UI Scale makes the whole interface bigger or smaller, from 75% to 300%. Auto is the default. It keeps your system's scaling, or picks 125% on 1440p and 200% on 4K if the system doesn't scale apps. Ctrl+= and Ctrl+- change the size, and Ctrl+0 resets it. `unrealizer-viewer --ui-scale 150` sets it at launch.
- **opencode, Qoder and Jan:** `unrealizer mcp setup --client opencode`, `--client qoder` or `--client jan` prints the config for that app. Add `--write` and it edits opencode's or Jan's config for you. The viewer's Help > AI Assistant Setup has them too. Steps are in [docs/mcp.md](https://github.com/urpackage-org/Unrealizer/blob/main/docs/mcp.md).

## v0.3.23 (2026-12-13)

Fixes for the early prototype format readers.

Everything here is still in testing. Check what you convert before you share it, and please [report problems](https://github.com/urpackage-org/Unrealizer/issues).

- Early prototype files now show their real skins, face the right way, stand in their rest pose and play their animations. That covers UE1 vertex meshes, early rigged UE1/UE2 meshes, and early UE3 and uncooked UE4 assets. In a test of 461 sample items, 459 render and export. The other 2 have incomplete source files.
- Infiltrator bodies still show white, because their colours come from a material setup Unrealizer can't read yet.

## v0.3.22 (2026-12-13)

Character porting, movie mode, early prototype formats, and an AES key fix.

Everything here is still in testing. Check what you convert before you share it, and please [report problems](https://github.com/urpackage-org/Unrealizer/issues).

- Clicking the AES key box in the UE4/5 menu used to close the menu. It now stays open until you click outside, press Esc or press Apply, and Enter applies the key. The View and brightness menus had the same problem with their sliders.
- UT2004 character porting (new): `unrealizer port-ut2004` brings characters from UT99, UC1, UC2, Unreal II and UT3 into UT2004 with ragdolls, team colour skins and voices, and `verify-ut2004` checks the result. See [docs/ut2004-porting.md](https://github.com/urpackage-org/Unrealizer/blob/main/docs/ut2004-porting.md).
- Movie mode (new): film a map's own cutscenes, a turntable or a two-fighter scene, and save it as MP4, WebM or MOV. See [docs/movie.md](https://github.com/urpackage-org/Unrealizer/blob/main/docs/movie.md).
- Prototype formats (new): 1995-98 Unreal resource files and loose `.3d` meshes, early Unrealfile packages, Unreal Warfare skeletal meshes, the earliest UE3 packages, and uncooked UE4 editor assets.
- The README and guide say how far each feature has been tested.

## v0.3.21 (2026-12-10)

Easier browsing and a cleaner layout in the 3D viewer on Windows and Linux.

- Native system file and folder pickers now work from File > Open File (`Ctrl+O`), File > Open Folder (`Ctrl+Shift+O`), the folder bar, the builders, Photo Mode, and 3D Print.
- Opening the app with nothing loaded shows a Home screen with Open buttons, your detected games, and Recent Files (also under File > Recent Files).
- Content Browser search now looks inside closed subfolders and includes quick filters for All, Models, Maps, Textures, and Audio.
- The Activity Log starts folded into the bottom status bar to leave more room for the 3D view, and exports pop up a notification with an Open Folder button.
- Right-side tabs use shorter names so they fit cleanly, duplicate Export buttons are merged into one, technical labels like "Bind pose" and "Bounds (uu)" are plainer, and View > Text Size scales the interface between 85% and 140% (`Ctrl+=`, `Ctrl+-`, `Ctrl+0`).

## v0.3.20 (2026-12-09)

Faster rendering, Photo mode and exports. Output is unchanged.

- Photo mode renders 12–21% faster and the Render button no longer freezes the window. The preview stays smooth while you move the camera.
- Floor shadows are computed on the GPU, and models are reused between frames instead of re-uploaded.
- Map exports are faster: UT2004 1.06 → 0.49 s, UT99 0.48 → 0.10 s, UT3 1.46 → 0.61 s.
- Batch conversion opens shared packages such as player skins once per process instead of once per mesh (UT2004 Animations 6.5 → 3.8 s).
- Release builds use thin LTO: a smaller binary and less memory.

Remaining speed ideas are in docs/performance.md.

## v0.3.19 (2026-12-08)

- Added `convert --to fbx` for UE1–UE3 skinned characters. It writes a binary FBX with the mesh, skeleton, bind pose, and every skin weight, with no 4-influence cap, so Unreal Engine 5 imports the original weights unchanged.
- Skeletal animations are exported too. `<Name>.fbx` holds every animation as a take for Blender and other DCC tools. `<Name>_Anims/<Seq>.fbx` holds each animation on its own for Unreal, which imports all takes in a file at one frame rate.
- Animation keys are baked to every frame using quaternion slerp, and each file uses a standard FBX frame rate that Unreal reads correctly. Animations whose source rate has no standard FBX mode (35, 45, or 51 fps) are listed in `unreal_import_rates.json`. Enter that rate in Unreal's "Custom Bone Animation Sample Rate" setting when importing them.
- Added checker scripts for Blender (FBX vs glTF positions, bones, weights, and animated vertices) and for UE 5.9 (headless Interchange import plus skin-weight and animation-pose comparison).
- Tested on 11 characters with 763 animations in UE 5.9:
  - No skin influences were lost.
  - Every animation imported with the right length and frame count.
  - Bones were within 0.05 mm, except a few frames where Unreal's FBX reader snaps a rotation near 90°. The worst of those is 1.1 mm, and the checker reports them separately.

## v0.3.18 (2026-12-08)

- Replaced the third-party BC6H decoder with a pure-Rust implementation and added ASTC block and HDR void-extent validation so malformed texture blocks error cleanly instead of crashing.
- Added support for early Steam Unreal II packages (`v110`, licensees `1331` and `1585`), including `lic=1331` `FBspSurf` flags, `lic=1585` inline static meshes, and zero-size empty mesh detection.
- Added UDK (`v868`) static mesh and map support: compact `FkDOPBounds`, extra `v823`/`v829`/`v859` headers, 32-bit index buffers, `v691` state frames, 60-byte `FBspSurf`, automatic `Content/` and `Engine/Content/` package discovery, and 8-byte header detection so UE3 `.umap` files stay on the legacy map loader.
- Fixed Unreal Championship 1 (`v119`) Xbox static meshes by skipping the 24-byte quantization header and reading binary `Materials` arrays natively so meshes load with their materials.
- Distinguished genuinely empty UE4/UE5 `SoundWave` stubs from missing external `.ubulk` files using typed `EmptyAsset` errors, so stripped `.pak` stubs skip cleanly without hiding lost `.ubulk` files.
- Cleared all remaining workspace Clippy lints (`cargo clippy --workspace --all-targets -- -D warnings`).

## v0.3.17 (2026-12-08)

- Fixed UE1 and UE2 `TEXF_RGBA8` textures decoding with swapped red and blue channels, and tamed overly bright UE2 sphere-env `Shader` roughness when diffuse maps are present.
- Hardened file path and filename handling for Windows (`< > " | *`, DOS reserved names like `CON`/`NUL`, and path traversal in glTF export, script extraction, and map builder).
- Fixed Windows viewer and CLI quirks: stripped `\\?\` paths in `unrealizer games` and Explorer launches, hid the console window when opening `unrealizer-viewer.exe`, unified Windows config and bridge paths, added rename retries, and resolved the AMD Windows parallel GPU test deadlock.
- Guarded UE3 animation, UE4/UE5 mesh, and block-texture decoders against malformed headers or panics, kept playback state intact when toggling viewer layers, capped 16K Photo Mode memory budgets, and fixed 3D Print bed/voxel edge cases and v1 recipe support.
- Added property-based tests (`proptest`), expanded `cargo-fuzz` targets, and enabled `cargo-deny` dependency and license checks in CI.

## v0.3.16 (2026-12-07)

- Added a `--style cinematic` portrait mode for Photo Mode and `unrealizer render` with 3-point softbox lighting, soft shadows, AgX tone mapping, HDR bloom, and f/2.2 Depth of Field focused on the closest eye or head bone.
- Matched unit scales and character shaders to each Unreal Engine game (Unreal/UT99 and PS2 ports, UE2 specular masks, UT3 alien and Necris skin scatter, and UE4/UE5 PBR assets).
- Wired missing normal and glow maps for UE3 and UE4/UE5 characters, plus close-range Depth of Field scaling for weapons and small props.

## v0.3.15 (2026-12-07)

- Weapon mixes now clip triangles cleanly along the stock and barrel cut planes, improve muzzle and rear detection across UT99, UT2004, and UT3 weapons, and anchor donor sizes at the seam so swapped parts fit without stray spikes.
- Added 12 new cross-engine character and weapon showcase mixes (plus 3 Lego-style part breakdowns) across the viewer presets, README, and example recipe gallery.
- Removed leftover local folder paths from tests and docs.

## v0.3.14 (2026-12-07)

Unrealizer v0.3.14 adds one-click glTF export from the 3D viewer, direct `.recipe.json` opening, Content Browser Quick export, an MCP setup helper, and a fix for the User guide link.

### 3D viewer and export
- **One-click glTF export (`Ctrl+E` / `File -> Export glTF`):** Exports the open 3D model or mix to `Documents/Unrealizer/exports/` while keeping live texture swaps, color tints, blend modes, alpha cutoffs, unlit/two-sided flags, and the active pose. The new `unrealizer_viewer_export` MCP tool (29 tools total) exposes the same export to AI assistants.
- **Open `.recipe.json` files directly:** Double-click a recipe in the Content Browser, drop it onto the window, pass it at launch, click **Open in Builder** in text view, or open it via `unrealizer_viewer_open` to load and build it in the Character or Weapon Builder.
- **Content Browser Quick export:** Right-click any mesh, texture, sound, package, or archive entry and pick **Quick export** to save glTF, PNG, or audio into your exports folder.
- **User guide link fix:** `Help -> User guide` now opens a working viewer guide page.

### MCP setup helper
- **`unrealizer mcp setup` and `Help -> AI Assistant Setup...`:** Prints or copies ready-to-use MCP configs for Claude Desktop, Antigravity, Cursor, VS Code, and Claude Code. Passing `--write` with a specific client safely merges the `unrealizer` entry into existing JSON configs while preserving symlinks, file permissions, and a `.bak` backup of the original file.

### A note on AI

AI was used to help build Unrealizer and write the code. I designed what the program does, and I plan to keep maintaining it.

Starting in v0.3.13, you can plug Unrealizer into an AI assistant if you want, or ignore AI completely and just run the 3D viewer and commands yourself. Everything runs locally either way, and you can turn off the live viewer bridge with `--no-bridge`.

## v0.3.13 (2026-12-07)

Unrealizer v0.3.13 adds a built-in Model Context Protocol (`mcp`) server and a live 3D viewer bridge so AI assistants can inspect packages, convert and mix assets, and drive an open viewer window directly.

### Built-in MCP server (`unrealizer mcp`)
- Exposes 28 tools, 5 read-only resources, and 5 workflow prompts over newline-delimited JSON-RPC 2.0 (`2025-03-26` and `2024-11-05`) inside the single `unrealizer` executable, with logs written strictly to `stderr`.
- Covers installed game discovery, package scanning and header inspection, asset conversion (`gltf`, `ue45`, `ut2004`), texture and audio extraction, character and weapon mixing with inline `recipe_json`, map building (`starter`, `project_path`, or inline `project_json`), 3D print preparation, UnrealScript outline and extraction, archive unpacking, batch checks, and inline `image/png` showcase renders.
- Sandboxes relative and default file outputs under `--output-dir` (`UNREALIZER_MCP_OUTPUT_DIR`) by default, blocks `..` traversal and dangling symlinks, requires `--allow-install` before touching game or UE5 project folders, and isolates every tool invocation in its own subprocess with a configurable timeout.

### Live 3D viewer bridge
- Connects `unrealizer mcp` to a running `unrealizer-viewer` window (or auto-launches `unrealizer-viewer` on demand) so agents can open packages and archives, orbit or frame the camera, switch shading, backdrops, lighting rigs, grid, or skeleton overlays, swap or tune slot materials, scrub skeletal animations, and capture live viewport PNG screenshots.
- Listens only on `127.0.0.1` with a 256-bit per-session token written to `<config_dir>/unrealizer/viewer-bridge.json` (`0600` on Unix). Pass `--no-bridge` or set `UNREALIZER_VIEWER_NO_BRIDGE=1` to disable the bridge.

### Documentation & setup
- Added client configuration instructions for Claude Desktop, Claude Code, Cursor, VS Code, Gemini CLI, and Antigravity in [docs/mcp.md](docs/mcp.md).

### A note on AI

AI was used to help build Unrealizer and write the code. I designed what the program does, and I plan to keep maintaining it.

Starting in v0.3.13, you can plug Unrealizer into an AI assistant if you want, or ignore AI completely and just run the 3D viewer and commands yourself. Everything runs locally either way, and you can turn off the live viewer bridge with `--no-bridge`.

## v0.3.12 (2026-12-07)

Unrealizer v0.3.12 expands support across early UE4 builds, more UE3 package versions, loose ActorX `.psk`/`.psa` and `.3d` models, and early UE1, Unreal Championship 1, and early UE3 package versions.

### Early UE4 (4.0–4.11)

- Version-gated early UE4 package headers (`ChunkID` single integers before engine version 326), property tags (`StructProperty` GUIDs, `PropertyGuid` flags, and `Set`/`Map` inner tags), pre-4.12 static mesh precision flags, and pre-4.13 skeletal mesh chunks (`FSkelMeshChunk4`).
- Elemental Demo (`--ue 4.8`) goes from 36 to 851 converted packages with 0 failures, and Kite Demo (`--ue 4.8`) converts 1,143 packages with 0 failures.

### More UE3 package versions

- Added pre-493 `FSoftVertex3` GPU skin skeletal mesh decoding.
- Added double-tag compressed package stream unwrapping for UE3 Xbox 360 `.xxx` packages and Xbox 360 texture untiling for `v373/0` and `v689/10`.

### ActorX .psk/.psa and Loose .3d Models

- Added native ActorX `.psk` skeletal mesh and `.psa` animation importing to `unrealizer scan` and `unrealizer convert --to gltf`, including 2002/UT2003 ActorX `u16` vertex indices with alignment padding (`18/18` tested `.psk` files convert).
- Fixed case-insensitive and `*_a.3d_nested` sibling lookup in `export-mesh3d`, and added padded `.3d` frame stride decoding for Unreal `0864v` (`Kralld.3d`).

### Early package versions

- Added support for Unreal `v54/0` package outers (`FireEffect13.utx`), Unreal Championship 1 `v119/29` package names (`Weapons.ukx`), and early UE3 `v180..=194` package tables.

## v0.3.11 (2026-12-06)

Unrealizer v0.3.11 fixes Xbox 360 package decompression and texture untiling, FloatRGBA and V8U8 texture decoding, and missing UT3 and UT4 skins and materials found in our 13-game sweep, alongside a new per-slot material picker in the 3D viewer.

### 3D Viewer

- Added a floating material, shader, and texture picker window that lets you search packages and exports or load custom texture files directly onto any model slot.
- Added right-click slot assignment in the Content Browser and 2D texture viewer toolbar.
- Added inline blend mode, alpha cutoff, RGB tint, unlit, and two-sided controls with per-slot and reset-all actions.

### Xbox 360

- Xbox 360 LZX decompression skips the extra alignment byte after odd-sized uncompressed blocks, unlocking all 420 Unreal Tournament 3 Xbox 360 `.xxx` packages, with a guard for out-of-range match offsets.
- UE3 `v805` Xbox 360 packages are recognized for texture untiling.

### Textures

- Added `PF_FloatRGBA` IEEE-754 half-float decoding with HDR tone-mapping across UE3, UE4, and UE5 (unlocking `Landmass_M.uasset` in UT4).
- Wired `PF_V8U8` signed normal-map decoding across UE3, UE4, and UE5, including Xbox 360 16-bit byte swapping (unlocking UDK normal maps).

### Materials and skins

- UT3 SeekFree (`_SF.upk`) and `.ut3` map material resolution walks exported `Package` outer chains when resolving cross-package textures and keeps `required` flags intact on character manifests.
- UT4 materials recognize ambient occlusion texture slots so AO maps are never mistaken for diffuse textures, and read base material vector color parameters when no diffuse texture is bound.

## v0.3.10 (2026-12-06)

Unrealizer v0.3.10 adds support for more early package versions, gives Unreal Championship 2 characters and props their default skins, and cleans up a few viewer messages.

### Early package versions

- Early UE1 package versions: reads pre-v55 package tables, legacy object and level layouts, and v55 textures and palettes.
- Early UE1-layout (`v69`-`v94`) and UE2 (`v100`-`v144`) package versions: supports their map geometry layouts, early skeletal meshes and animations, compressed mip fallback textures, and tiny trailing DXT mips.
- More UE3 Xbox 360 package versions: supports whole-file compressed streams, updated summary headers, packed Xbox 360 skeletal mesh vertices, and 32-bit index buffers.
- Batch runs skip unreadable subfolders cleanly instead of stopping early.

### Unreal Championship 2 and viewer fixes

- UC2 characters load their default skins automatically, and gibs, effect meshes, and small pickups pick up their skins too.
- The UC2 ShenuCycle now draws solid instead of see-through.
- Map Builder warns when a brush texture name is not in the game.
- Script extraction says plainly when a package contains no UnrealScript.

## v0.3.9 (2026-12-05)

Unrealizer v0.3.9 makes the viewer easier for first-time modders: plainer wording, a hint when no games are found, a next step after every save, and a new guide page on moving your work into the real Unreal editors.

### Easier for beginners

- The viewer uses plain words. Package summaries read like `8 of 33 objects can be opened`, hover hints say what an object is and what double-clicking does, and "mesh" is now "model" throughout.
- When no Unreal game is found, GAME INSTALLS still shows and tells you to drag your game's folder onto the window or type its path.
- The Content Browser opens in the folder you used last time. Started from a shortcut with nothing saved, it opens your home folder.
- After each save, the Output Log says what to do next with the file (open it in Blender, drag it into UE5, compile and start the game, and so on). Double-click the line to open its folder, or right-click to copy the path.
- Map Builder: select a texture in the Content Browser and press Use under a brush's Texture to apply it.

### User guide

- New page, [Moving to Unreal Editor](https://github.com/urpackage-org/Unrealizer/blob/main/docs/guide/unreal-editor.md): which editor goes with which game, how each Unrealizer tool maps to it, and how to bring models into UE5 and maps into UnrealEd.
- The guide now tracks the current version, and the Map Builder bot paths step is corrected.

## v0.3.8 (2026-12-05)

Unrealizer v0.3.8 adds a step-by-step user guide and fixes dark UT2004 skins and see-through UT99 textures.

### User guide

- New [user guide](https://github.com/urpackage-org/Unrealizer/blob/main/docs/guide/README.md) for people who have never modded a game: install, a first 10-minute walkthrough, every viewer panel, the builders, Photo Mode, 3D printing, the Map Builder, UnrealScript, every shortcut and CLI command, and troubleshooting. Each step has a screenshot.
- Help > User guide and Report a Problem > Open GitHub Issue now open your browser. In v0.3.7 they did nothing.

### Fixes

- UT2004 skins with chrome or armour sheen are no longer too dark. Their environment-map reflections now show in the viewport and Photo Mode.
- UT99 textures no longer show as see-through in the texture view or in PNG and glTF exports.
- Right-click > Use in Character, Weapon or Map Builder now adds the asset. Before, you still had to press Add.

## v0.3.7 (2026-12-05)

Unrealizer v0.3.7 adds undo, an action search, and links to missing packages.

### Viewer

- Undo and redo in the Map Builder, Character Builder and Weapon Builder: Ctrl+Z, Ctrl+Shift+Z or Ctrl+Y, or the buttons at the top of each panel. Each builder keeps 100 steps.
- Ctrl+K opens an action search. Type part of a name ("map", "wire", "undo") and press Enter. Recent actions come first.
- New Edit menu, and shortcuts: Ctrl+1 Viewer, Ctrl+2 UnrealScript, Ctrl+F asset search, Ctrl+P 3D Print, Ctrl+Q Quit.
- A greyed-out action says on hover why it can't run.
- When a skin is missing, the Materials panel names the texture packages it needs, each linked to Unreal Archive.
- Toolbar, Map Builder and search fields now have names for screen readers.

### CLI

- `convert` on a map and `batch` link each missing package to its Unreal Archive page (UT99, UT2004, UT3) or a site search.
- `batch-report.json` records the SHA-256 of every input and output, plus the settings used.

### Testing

- Every PR now runs `cargo audit` and scripted click-through tests of the viewer.

## v0.3.6 (2026-12-05)

Unrealizer v0.3.6 makes the viewer easier to use and fixes the bugs found by the new automated tests.

### Viewer

- Every panel works the same way: hover says what double-click does, double-click opens or plays, right-click lists every action, Esc steps back.
- Details panel: double-click a material to open its texture (right-click for normal, roughness and glow maps, or save as PNG). Double-click the source line to find the file in the Content Browser. Double-click a sound to play it.
- Content Browser: right-click menus on package objects, files, folders and game installs. Send a mesh straight to Photo Mode, 3D Print or a builder.
- Map Builder: double-click an item to point the camera at it. Delete removes the selection.
- UnrealScript editor: right-click classes, tabs and problems. Middle-click closes a tab.
- If the GPU is lost at startup, the viewer restarts on OpenGL.

### Fixes

- UE2 meshes whose skin weights were stripped now animate.
- The UT2004 Skaarj no longer gets two animation tracks on one bone.
- A map with no geometry exports a valid glTF.
- Mixing a recipe that needs Unreal Gold's `UPak.u` names the missing file.

## v0.3.5 (2026-12-04)

Unrealizer v0.3.5 brings better Photo Mode renders and fixes the bugs found by testing on a real GPU and real game installs.

### Photo Mode

- Shadows from the key light, on the subject and on the floor, plus ambient occlusion. Turn them off with the Photo panel checkbox or `render --no-shadows`.
- Normal maps from UT3 and UE4/UE5 materials, in Photo Mode and the viewport.
- Metal/roughness shading with reflections, and glow maps. UT3 character glow now survives conversion and mixing.
- A filmic tone curve, and a three-point Studio light that no longer draws a white halo around every silhouette.
- `--shot front` now shows the front. It used to show a side profile.
- The showcase gallery is re-rendered with the new look, and the Skaarj Corrupt mix now uses the real Skaarj body.

### Fixes

- UT3 scripts compile on Linux through Proton.
- Sounds play on Windows. UT3 Ogg sounds play and show a waveform.
- UT2004 weapons with shader materials no longer render see-through.
- UT3 maps load full-size textures, and huge sky domes no longer throw off map framing.
- Unreal II maps show their placed static meshes, with textures.
- The UnrealScript tab opens on the game of the open package.
- Renders, mixes, maps, prints and exports save to `Documents/Unrealizer` by default.
- Character and weapon builders: imported skins resolve in game, the default weapon preset works on a stock UT99, and both builders fit a 900 px window.
- Batch counts an asset that was saved empty in its package as a note, not a failure.

## v0.3.4 (2026-12-04)

Unrealizer v0.3.4 is a bug-fix release. We ran every supported game we have files for through a full asset sweep and fixed what broke.

### What changed

- Unreal Championship 2 static meshes no longer drop their last two triangles, so flat pieces like sky planes, puddles and glass now show up (66 meshes). UC2 development maps (package versions 123 to 132) load (37 maps).
- UT99 menu textures with palettes under 256 colors convert. The prototype build 222 has 61 of them.
- UT3 Xbox 360 textures: 7 that failed now decode, and 4 gradients that came out striped are smooth.
- Unreal II textures saved with no pixel data are reported as empty and skipped, not failed.
- Dreamcast PVR textures in small VQ format decode.
- `batch` writes every page of a UE4/UE5 font, not just the first (16 UT4 pages).
- When a sound can't be read, the error says why.
- `scripts/sweep.py` now writes a per-asset ledger and a game by asset class summary, reads console disc dumps, and runs every installed game with `sweep.py all`. Results of the first full run are in `docs/findings.md`.

## v0.3.3 (2026-12-04)

Unrealizer v0.3.3 is a bug-fix update. It fixes problems found in UT2004 meshes, maps and batch export.

### What changed

- **Shapeless UT2004 models:** Skeletal meshes that keep their geometry only in LOD data used to load with no vertices. They now build from LOD 0, which fixed every affected mesh we tested.
- **Viewer crashes:** Empty meshes no longer crash the renderer. Very large maps now render, because GPU buffers are split when they pass the device limit.
- **Vehicle and prop tilt:** The viewer applies pitch and roll from `RotOrigin`, so meshes stored on their side stand upright.
- **UE2 maps:** Static meshes inside large maps parse correctly (meshes that are empty in the original files now say so). Maps saved with package version 121 load. Terrain with 8-bit heightmaps is built.
- **Batch export:** Static meshes keep their textures. `--search` looks in subfolders and falls back to the detected game install. Cubemaps are skipped with a note, and the report gives a reason for every item it could not convert.
- **New sweep tool:** `scripts/sweep.py` runs conversion, renders, and script extraction over a whole game install and writes a pass/fail report with contact sheets. See `docs/sweep.md`.

## v0.3.2 (2026-12-03)

Unrealizer v0.3.2 is a bug-fix update for UT2004 characters and meshes that use bare `bAlphaTexture` skins or `Combiner` materials.

### What changed

- **UT2004 `bAlphaTexture` depth sorting:** Bare `UTexture` assets with `bAlphaTexture=True` always write depth in UE2, whereas Unrealizer previously treated every one of them as soft translucent surfaces (`BLEND` without depth writes). Solid skins with cutout hair, fishnets, or armor fins now classify as `MASK` (or `OPAQUE` when every pixel is opaque), fixing inside-out triangle sorting on stock UT2004 skins (`MercMaleB`, `AlienFemaleB`), while genuinely semi-transparent skins such as ghosts stay `BLEND`.
- **UT2004 `Combiner` materials:** `Combiner` nodes no longer inherit translucency, two-sidedness, or stray self-illumination from child textures, and `CO_Add_With_Mask_Modulation` now modulates `Material1` (typically an environment map) by `Mask` and adds it onto `Material2` (diffuse). This restores missing heads, solid suits, and metallic sheen on characters and stock UT2004 vehicles.
- **Viewer/core parity:** The 3D viewer now uses the same legacy `PolyFlags` and texture flag rules as glTF export.

## v0.3.1 (2026-12-03)

Unrealizer v0.3.1 is a quick bug-fix update for UT2004 characters and meshes that use alpha-tested `FinalBlend` materials.

### What changed

* UT2004 `FinalBlend` depth sorting: Materials using `FB_AlphaBlend` or `FB_AlphaModulate_MightNotFogCorrectly` together with `AlphaTest=True` and depth writes enabled (`ZWrite=True`, the UE2 default) now render as depth-writing masked cutouts in the 3D viewer and export as `MASK` in glTF. This fixes scrambled triangle ordering on custom UT2004 character heads, hair, and outfits (such as the KOF XIV Model Pack), while keeping `ZWrite=False` or non-alpha-tested `FinalBlend` materials translucent.

## v0.3.0 (2026-12-03)

Unrealizer v0.3.0 makes the mixers easier to use, builds playable UT2004 characters and weapons, converts more of each UT2004 map, and reads newer UE5 games.

### What changed

* Character and Weapon Mixer: move, rotate and scale each part, start from 12 built-in presets, and load, save or copy `.recipe.json` files. The preview updates live and keeps your camera.
* UT2004 installs: the viewer writes ActorX `.psa` animations and runs `ucc make` in the background to build a mixed character or weapon. UE4 and UE5 weapons work as Weapon Mixer donors.
* UT2004 maps: terrain rotation, flipped and hidden quads, layer panning, alpha maps, mover brushes, external skins, skeletal mesh actors and lights now convert.
* UE5: UE5.4+ CPU-copy textures, IoStore imports, World Partition map cells and ACL-compressed animations now load.
* Fixes: the viewer's right panel no longer covers the viewport, builders bring back the asset you had open, and CLI errors say what the package holds and which command to use.

No game files ship with Unrealizer.

More downloads and the showcase gallery are on the [urPackage Mod Hub](https://urpackage.net/#showcases).

## v0.2.2 (2026-12-02)

Unrealizer v0.2.2 adds built-in bug reporting, update checks, cross-engine mixer fixes, and 10 sample recipes combining parts from UT99, UT2004, and UT3.

### What changed

* **Bug reporter and session logs:** Under `Help -> Report a Bug...`, you can preview or copy a markdown report with local paths, usernames, and AES keys redacted automatically, optionally include an asset header snapshot, and open a pre-filled GitHub issue. The viewer keeps the last 5 session logs plus a crash file if something panics.
* **Update checker:** Under `Help` or `Settings`, Unrealizer can check GitHub releases for new versions without blocking the viewport.
* **Cross-engine mixer and animation fixes:** Fixed smooth outward normals welded across UV seams for UE1/UE2/UC2 meshes, wired sibling `.utx` and UE3 closure textures into `mixer::load_source`, added pickup-view support for UT99 donor weapons, and added `CUBICSPLINE`, `STEP`, and safe quaternion handling for glTF skeletons and animations.
* **10 cross-engine showcases & gallery:** Added 5 character mixes and 5 weapon mixes with shareable `.recipe.json` files (`docs/recipes/examples/index.html`) and posted the full pack in [Show and Tell Discussions](https://github.com/urpackage-org/Unrealizer/discussions/1).

Browse downloads and the showcase gallery on the [urPackage Mod Hub](https://urpackage.net/#showcases).

## v0.2.1 (2026-12-02)

Bug-fix update for Unreal Engine 1 through 4, focused on UT2004 shaders, alpha transparency, and cross-engine material handling.

### Fixes & Improvements

- UT2004 shader and material graph support: Export and inspect `Shader`, `FinalBlend`, `Combiner`, `ColorModifier`, `ConstantColor`, `FadeColor`, `TexModifier`, `MaterialSwitch`, `MaterialSequence`, `ScriptedTexture`, and `Cubemap` chains in `.utx`, `.usx`, and `.ukx` packages, including cross-package references.
- Alpha maps and texture decoding: Fixed DXT5/BC3 alpha interpolation rounding and DXT3/DXT5 opaque color palettes, added UE2 `bMasked`, `bAlphaTexture`, and `bTwoSided` handling, and fixed paletted `TEXF_P8` masked and all-zero-alpha palettes.
- 3D viewer transparency and unlit materials: Added separate opaque/masked, translucent, additive, and modulate render passes with `alpha_cutoff` and unlit shading, plus 2D shader inspector summaries and textured `.usx`/`.upk` mesh loading.
- Cross-engine material polish: Wired UE1 `PF_UNLIT` BSP flags and `ScriptedTexture` `SourceTexture` viewing, Unreal II `.gem` shader flags, UT3 `Material`/`MaterialInstanceConstant` blend modes, `OpacityMaskClipValue`, `TwoSided`, `MLM_Unlit`, and emissive/opacity slots, plus UE4/UE5 `OpacityMaskClipValue`, `MSM_Unlit`, and `BasePropertyOverrides` parsing.
- glTF export fidelity: Exports `alphaCutoff` for masked materials, `doubleSided` for two-sided surfaces, and `emissiveTexture`/`emissiveFactor` for unlit materials.

## v0.2.0 (2026-12-02)

Open-source asset converter, 3D viewer, and character/weapon mixer for Unreal Engine 1 through 4, by **urPackage**.

### What is new
- **Cooked UE4 support and early UE5 readers:** Open `.pak` (v1–v11) and IoStore (`.utoc`/`.ucas`) archives, unpack textures and `USoundWave` audio, convert static meshes, skeletal meshes, animations (`--anim`), materials, and `.umap` scenes, and import straight into Blender or 3D print (`unrealizer print`). Includes automatic UT4 detection, AES key support, and `.usmap` unversioned mappings.
- **UI themes and clearer 3D viewing:** Pick from five saved themes (`Studio Slate`, `Studio Light`, `Warm Paper`, `High Contrast`, `Unreal Dark`) in the top `Theme` menu. The 3D viewport starts against a brighter studio grey backdrop with seven backdrop presets, a custom color picker, four model lighting presets with soft front fill light, a live brightness slider, and a texture-free **Clay** view mode.
- **Double-click viewers and editors:** Double-click textures, audio clips, text configs, or UnrealScript files in the browser to inspect or edit them inside the app.

### Fixes
- Early Unreal Championship 2 static meshes (`v140`) and UC2 texture formats (`TEXF_V8U8`, `TEXF_L6V5U5`, `TEXF_V16U16`, `TEXF_A8`, `TEXF_R5G6B5`) now decode cleanly.
- Unreal Tournament 3 static meshes work in `unrealizer print` and `unrealizer render`.
- Batch texture export (`export-texture --all`) supports UE4 and UE5 packages.
- Unreal II modular `AttachStaticMesh` characters/weapons and `.gem` handling work across print, render, and mix workflows.

## v0.1.0 (2026-12-01)

An open-source converter, 3D viewer, and asset mixer for classic Unreal Engine games, by **urPackage**.

### What stands out
- **Character & Weapon Mixer:** Mix heads, torsos, arms, hands, legs, and feet, weapon bodies, barrels, stocks, grips, and custom projectiles inside the 3D viewer or CLI (`unrealizer mix`). Mixes save as compact `.recipe.json` files (`unrealizer recipe check`) with zero copyrighted game data inside, so players and modders can share custom builds easily.
- **Classic Unreal Engine Support (UE1–UE3 + Consoles):**
  - **UE1:** Unreal Gold, UT99 PC, UT99 PS2 (`.umd`, `.lin`, AICA audio), and UT99 Dreamcast (`.u`, `.unr`, `.utx`, `.pvr`, `.adx`, `.dat`).
  - **UE2:** Unreal Championship 1, UT2003, UT2004, Unreal II (`.un2`, `.gem`), and Unreal Championship 2 (Xbox).
  - **UE3:** Unreal Tournament 3 PC, PS3 (big-endian `.xxx`, zlib, RSX textures, `.msf` audio), and Xbox 360 (big-endian `.xxx`, LZX, tiled textures, `.xma` audio).
  - **UE4 / UE5:** Early reader code remains in the repo and is paused for this release.
- **Extras included:** Interactive 3D viewer + Map Builder + Showcase Photo Mode + UnrealScript workspace, Blender add-on, 3D-printable STL/3MF export (`unrealizer print`), batch export, and UT2004 `.usx` static mesh export (`--to ut2004`).
