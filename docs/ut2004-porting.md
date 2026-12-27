# Mathematical UT2004 Character Porting (`port-ut2004` & `verify-ut2004`)

Unrealizer can port characters from **UT99 / UE1**, **Unreal Championship 1 (UC1)**, **Unreal Championship 2 (UC2)**, **Unreal II (Golem `.gem`)**, and **Unreal Tournament 3 (UE3)** into ready-to-compile **UT2004** player packages, calibrated mathematically against your installed stock UT2004 characters.

You supply your own legally owned game files ([LEGAL.md](../LEGAL.md)).

> **Still in testing.** Character porting works, but it isn't perfect yet. Check each port in game before you share it, and please report anything that looks wrong.

---

## Quick examples

### UT99 / UE1 (vertex-animated `LodMesh` or Bonus Pack 4 `SkeletalMesh`)

```sh
unrealizer port-ut2004 "<UT99>/System/BotPack.u" \
  --asset Soldier \
  --skins "<UT99>/Textures/SoldierSkins.utx" \
  --name UT99Soldier -o ./out/UT99Soldier
```

*In testing.* Soldier, SGirl, Commando, FCommando, Boss and the Skaarj (`TSkM`) get Epic's matching PS2 skeleton and skin weights (PS2 files from `UNREALIZER_UT99_PS2_DIR`, `--anim-pkg`, or the usual project folder). Every bone pose of every frame is then solved from the PC vertex animation, so the port plays the PC moves. Measured over every vertex of every frame, the result is 0.13 to 0.46 UU off the original on average, with a worst frame of 2 to 7.5 UU (`bench_ps2_anims_vs_pc_vertex_anims`).

`--ps2-clips` plays Epic's PS2 animations instead. They are different moves from the PC ones: 15 to 17 UU off on average (about a fifth of the body height), up to about 100 UU on deaths, and the PS2 set has no `Walk`, `LookL` or `WaveL`.

UT99's own deaths fill UT2004's four death slots: each of `DeathF`, `DeathB`, `DeathL` and `DeathR` gets the UT99 death (`Dead1`..`Dead11`) that falls the same way as stock's, leaving out the decapitation and foot-gib deaths when there are enough others. UT99 ports keep their own footing; `--stock-footing` moves idle, walk, run and turn clips onto stock UT2004's footing frame by frame, as other games do by default.

The port still adapts some moves for UT2004: rifle stances get the stock grip (`--keep-source-grip` turns this off), walks and runs play at UT2004's speeds, and slots UT99 has no clip for (directional jumps, wall dodges, slides) come from stock UT2004.

Other UE1 vertex models extract a neutral standing frame, align to the matching stock UT2004 skeleton (`HumanMaleA`, `HumanFemaleA`, `SkaarjAnims`, or `Bot`), compute smooth anatomical bone-segment weights (up to 4 bones per vertex with left/right limb isolation), and retarget the stock UT2004 animations.

### Unreal Championship 1 (loose `.ukx` or `XBoxGame.umd`)

```sh
unrealizer port-ut2004 "<UC1>/XBoxGame.umd" \
  --from uc1 --package HumanFemaleA.ukx --asset EgyptFemaleA \
  --name HebenyUC1 -o ./out/HebenyUC1
```

### Unreal Championship 2 (auto-merges `*_Body` + `*_Head` + `*_Common` anims)

```sh
unrealizer port-ut2004 "<UC2>/Animations/K_Female.ukx" \
  --asset lauren_body \
  --skins "<UC2>/Textures/T_CharacterSkins.utx" \
  --name Lauren -o ./out/Lauren
```

UC2 ports automatically pair `*_Body` with its companion `*_Head` onto UT2004's 2-slot material layout (`Body=0`, `Head=1`), merge `*_Common` animations, overlay `b_hair*` tracks onto `Idle_Rest` for character-select preview, and bind UT2004's left-hand akimbo socket (`TAG="bip01 l hand"`) onto the real UC2 bone (`nf_b_hand_L` / `sk_b_hand_L`).

### Unreal II (Golem `.gem` + companion `*Anims.gem` + `.utx`)

```sh
unrealizer port-ut2004 "<U2>/Meshes/Characters/MarineLight/MarineLightBody.gem" \
  --anim-pkg "<U2>/Meshes/Characters/Biped/ArmorAnims.gem" \
  --skins "<U2>/textures/GlmCharactersT.utx" \
  --name MarineLightU2 -o ./out/MarineLightU2
```

Unreal II ports rename `Merc *` / `MercHeavy *` / `Skaarj *` / story (`Aida*`, `NeBan*`) bones onto `Bip01 *` / `Bone_weapon`, resolve attached heads through `AttachBlueprint` and shared `CommonBlueprint` entries, move `OpacityFallback` energy-field triangles onto `DXT=5 ALPHA=1` alpha-blended textures, prefer rifle (`LG`) stance clips over pistol (`SM`) clips, keep Unreal II's own movement clips (`--keep-source-clips`, on by default for Unreal II) with upright upper body, turned stances, side-on rifle chest twist, and strafing chests turned back toward the aim (with upper-body smoothing opt-in only), match locomotion playback rates to UT2004 speeds, detect real footstep notifies, and synthesize a seated `Vehicle_Driving` pose.

#### Opt in to Golem agent timing

```sh
unrealizer port-ut2004 "<U2>/Meshes/Characters/MarineMedium/MarineMediumBody.gem" \
  --from unreal2 --golem-bake --ut2004 "<UT2004>" -o ./out/MarineMedium
```

The bake reads the embedded agent (Aida) or follows the body's script imports to Armor, HeavyArmor, MercFem or Skaarj under `Characters/Biped`. For loose files, pass the matching `*Anims.gem` through `--anim-pkg` and keep its `*AnimsAgent.gem` beside it. The command stages the files under `-o`. Omit `--golem-bake` for the usual calibrated port.

Each UT2004 slot represents a fixed action. MarineMedium's `RunF` starts at frame 5 of `RunFrwd02_SS`. The source keys and child script are at 30 fps. The parent `A_S_RunFrwd` advances at 21 fps and GAL applies `rate 0.89`, giving **18.69 fps** and **0.856073 s** per 16-frame cycle. The bake uses GAL's movement sounds for footsteps, duck walks for crouch movement and the normal landing branch.

For Aida, use a donor to supply directional movement, turns, combat, armed overlays, flips and rolls. Her armed standing idles also come from the donor, because her own were animated with empty hands. She keeps her own unarmed idles, gestures and head tracking. Without a donor she keeps her story movement. The option accepts a sibling `*AnimsAgent.gem` path with its matching `*Anims.gem`, or the family name `MercFem`, `Armor`, `HeavyArmor` or `Skaarj`. Donor keys bind to the character's skeleton by shared biped bone names. Golem clips store changes from the resting pose they were animated on, so the bake also needs the donor's body file beside its animations (for example `MercFemLight/MercFemLightBody.gem`). It swaps that resting pose in and scales body travel by leg length. If the body file is missing, the report says so and borrowed arms can splay.

```sh
unrealizer port-ut2004 "<U2>/Meshes/Characters/Aida/Aida.gem" \
  --from unreal2 --name Aida --golem-bake --golem-donor-agent MercFem \
  --golem-rules-uc --ut2004 "<UT2004>" -o ./out/Aida
```

The bake preserves the source clips and reparents thighs from Spine to Pelvis. A bind or keyframe change of 0.0001 UU or 0.01° fails that conversion. UT2004 attachment leaves are appended afterward. With a UT2004 install, every armed clip keeps Unreal II's legs, body and timing but takes the arms of the stock clip with the same name: same barrel direction, same place from the shoulders, both hands on the gun. Run and walk arms are matched to the same foot. The `righthand` alias points to `ut_righthand`, fixed in `Bip01 R Hand` where stock has its own gun bone, sized to the hand. `bake_report.json` names the stock clip and the furthest a wrist stayed from its place (`stock_arms`), and parity skips those arm bones. Weapon_Switch runs at UT2004's speed. Without an install the gun hangs under `handpointR02`, fitted to the fingers in `Idle_Rifle`. The mesh is rescaled to the stock `MESH SCALE`, because UT2004 multiplies weapon offsets by it. Offline builds still emit the alias. The bake skips grip and seat IK, gait retiming and posture changes. Stock grip, seat and foot speed comparisons in `port_report.json` can therefore fail independently of source parity.

#### Reading the bake report

Both Golem JSON sidecars stay under `-o`, including during `--compile`. Choose a directory separate from the install root. In `<Name>.bake_report.json`, `agent` and `donor_agent` identify the files. Each `slots.<sequence>` records its own agent, action, source, lower integer and exact start frames, reversal, `rate` in fps, `duration_s`, envelope and any deviation. Ordered `playback` entries record the source frame object, source/child/parent script clocks, GAL rate, signed multiplier, phase and loop settings.

The gate samples the original tracks in seconds and reads the exported PSA back on its reparented skeleton. It checks the original joint order, parents and world bind pose, allowing only the thigh moves to Pelvis. It compares every original joint in common mesh-world coordinates before pawn placement, excluding added socket leaves. The reference uses the named fixed base poses for held and masked actions. Live transitions between arbitrary poses, aiming, pawn speed and engine compression remain outside this measurement.

- `parity` contains `frames`, `joints`, `effective_fps`, `duration_s`, `reference_duration_s`, `max_position_error_uu`, `mean_position_error_uu`, `max_rotation_error_deg`, `mean_rotation_error_deg` and `passed`. Means cover all joint-frame pairs. Cycle duration is frame count divided by fps.
- Each measurement records `position_tolerance_uu` (0.001), `rotation_tolerance_deg` (0.01° or 0.5° for envelopes) and `duration_tolerance_frames` (0.5). Errors must stay below both pose tolerances. The PSA rate must match the slot rate and the frame count must equal `reference_frames`, the reference duration rounded to the nearest output frame.
- `measured_slots` must be positive and every measurement must pass. A parity failure stops the bake before staging files, even without `--strict`. The error identifies the failing slot. Successful reports have `parity_passed=true`.
- `deviation_skipped` counts the five synthesized flinches and permitted stock fills for the active agents. Each skip is logged with its reason and has `deviation=true` and `parity=null`. An unexpected skip fails the bake. Without a stock baseline, unfilled slots stay absent.

#### Runtime rules schema v1

`<Name>.anim_rules.json` records the selected GAL branches. Its scalars are `schema_version` (1), `idle_min_s`, `idle_max_s`, `min_is_turning_rate` (Pawn default 1000) and `fire_blend_s` (0.07538).

`--golem-rules-uc` stages the shared runtime, `U2AnimRuntime/Classes/U2AnimRules_<Name>Mesh.uc` and the mutator's System files. With `--compile`, the CLI rebuilds the runtime and character in the selected UT2004 tree. Keep all characters in the same disposable build tree to accumulate rules. A duplicate rules filename, including a case-only match, stops staging. To regenerate a character, remove its previous generated subclass from the build copy first. See the [runtime contract](../runtime/U2AnimRuntime/SPEC.md) for the UnrealScript fields and [build and distribution instructions](../runtime/U2AnimRuntime/README.md) for the three commands and server setup.

| Array | Fields and interpretation |
|---|---|
| `actions` | Strings `sequence`, `runtime_sequence`, `agent`, `agent_action`, `gal_action`. Times `blend_in_s`, `hold_s`, `blend_out_s`, `duration_s` and clock `fps`. Flags `looping`, `wait_blend_out`, `upper_body`, `sync_anim_all`, `baked_envelope`, `baked_mask`. Zero exit time means no separately timed exit. Use the incoming action's blend when changing states. |
| `idle_pool` | Strings `stance`, `sequence` and integer `weight`. Draw within a stance. Armor uses equal weights and 2–5 s delays. Aida uses 3/1/1 and 3–5 s. Zero delay fields mean the branch has no random timer. |
| `turns` | Integer `min_deg` and `min_rot_units`, strings `left_seq`, `right_seq` and the flag `clear_anim_upper`. Once turning in place, select the largest matching threshold from 0/45/90/135°. The supported slots reuse the same pair across buckets. A port built beside a UT2004 install may add one row with `crouched: true` and `min_deg` 0 for the stock crouched turns. |
| `aim` | Strings `agent`, `solver`, `bone`, `target`, `clamp_base`, float `blend_in_s`, flags `affect_children`, `relative`, `local_origin`, `use_default`, `process_blend`. `clamp_deg`, `scale` and `speed` are three-element arrays. XYZ carries pitch/yaw/0 for NodeLook2 and roll/pitch/yaw for NodeLook. Clamp values are symmetric magnitudes. |
| `upper_mask` | Integer `layer`, string `bone`, floats `alpha`, `effective_alpha`. Stack three layers. Spine1 gets 0.5, Spine2 adds 0.5 for 0.75 effective, then the neck and both clavicle roots get 1.0. Group the three full-weight rows under layer 3. |
| `strafes` | Strings `sequence`, `gal_action`, `child`, `pivot`, `counter_root`, floats `start_frame`, `yaw_deg`, flags `clear_anim_upper`, `has_yaw`, `baked`. Skaarj runs clear AnimUpper. The list is empty when the port uses the stock body's side steps, which is the normal case with a UT2004 install present. No constant yaw was found. `has_yaw=false` means unknown, with JSON null and runtime twist disabled. Pelvis and Spine identify potential runtime twist and compensation roots. |
| `footsteps` | Strings `sequence`, `event_name`, normalized `phase` and elapsed `time_s`. The import script already emits these notifies. |

Use `sequence` for the standalone UT2004 version. To blend against live movement, select `runtime_sequence` and look up its own fps and duration. Apply the original action's envelope and mask once. Hold the first key of raw dodge and stationary landing poses. Play directional lands through their normal envelope. For example, Armor dodge enters over 0.4 s, holds 0.4 s and exits over 0.2 s. A normal landing enters over 0.1 s and holds 0.1 s. MercFem flips play through. The runtime plays the pre-masked combined switch. The individual `U2_LG_Deactivate` and `U2_LG_Activate` clips are kept only in a port built without a UT2004 install. With stock arms they are removed. Ambient run overlays synchronize their starting phase to AnimAll and retain their own playback clock.

### Unreal Tournament 3 (`.upk` / `.xxx` + external `AnimSet` `.upk`)

```sh
unrealizer port-ut2004 "<UT3>/UTGame/CookedPC/Characters/CH_Krall_Cine.upk" \
  --asset SK_CH_Krall_Cine_Male01 \
  --anim-pkg "<UT3>/UTGame/CookedPC/Characters/CH_AnimKrall.upk" \
  --name KrallUT3 -o ./out/KrallUT3
```

UT3 ports merge compatible external `AnimSet` packages (`--anim-pkg`), map UT3 gameplay sequences onto UT2004 `xPawn` slots, append UT2004's 16 required alias leaf bones without altering original UT3 vertex weights, and pin unkeyed PhysX cloth and hair tracks to their exact `.psk` bind translation so UE2 ActorX never collapses them to `(0,0,0)`.

UT3 custom characters often split into parts that each carry their own material (for example `*_Torso` with the body texture and `*_Head` with the head texture). Port the body part with `--asset` and add the head part with `--head`; it is merged as skin slot 1 (`FaceSkin`). A mesh that still has only one material reuses its body skin as `FaceSkin`, which the UT2004 player record needs.

**UT99 Boss (Xan):** the PC `BotPack.u :: Boss` mesh does not share the PS2 UV layout, so its PS2 weights are matched in 3D and its stock-grip and seated-driving checks only reach WARN (right hand 9% of height from stock). For a hand-rigged alternative, port a UT3 version, for example the Xan Mk I from the "UT99 Robots for UT3" pack, which keeps its UT3 weights and plays UT3's human animations:

```sh
unrealizer port-ut2004 CH_UT.upk --from ut3 --asset SK_CH_XanMk1_Torso --head SK_CH_XanMk1_Head \
  --anim-pkg "<UT3>/UTGame/CookedPC/Characters/CH_AnimHuman.upk" --name XanBoss -o ./out/XanBoss
```

Xan uses the automatic stock grip (owner, 2026-12-11: "Go with the closer to stock"), 1% of height from
stock against the release pack's 15%. `--keep-source-grip` keeps his own UT3 rifle hold instead; it was the
earlier choice because the stock grip raises his arms while his shoulder pads stay on the collarbone.

---

## Automatic mathematical calibration

When a UT2004 install is detected (or passed via `--ut2004 <DIR>`), `port-ut2004` measures the closest stock archetype (`HumanMaleA.MercMaleD`, `HumanFemaleA.MercFemaleA`, `SkaarjAnims.Skaarj2`, `Jugg.JuggMaleA`, or `Bot.BotA`) and runs:

1. **Quarter-turn facing alignment:** Compares the character's horizontal left-to-right body axis against stock UT2004 and snaps `RotOrigin.Yaw` in 90-degree increments so the character always faces `+X` forward.
2. **Scale and floor grounding:** Solves `MESH SCALE` and `MESH ORIGIN` so standing height and foot-sole Z match the stock archetype, and anchors grounded run/walk/crouch loops to the floor.
3. **Quaternion continuity and loop seams:** Normalizes non-unit rotations and removes antipodal sign flips (`dot < 0`) so UE2 quaternion slerp never twists limbs backwards mid-clip.
4. **Weapon basis calibration:** Aligns `Bone_weapon` barrel aim (`dot -> 1.000`) on Biped-family rigs.
5. **Two-bone IK vehicle seating:** Synthesizes `Vehicle_Driving` directly in pawn space when missing or unseated, keeping hands and feet level on controls and pedals. Every seated clip (source or synthesized) is then moved so the pelvis sits at stock's seated height above the floor, scaled by body height, so the driver sits on the seat instead of floating over it. Finally every seated clip is matched to stock frame by frame (`align_vehicle_seat`): hands, knees and feet go to stock's pelvis-relative places scaled by Idle_Rest height (the measure `portcheck` uses). Each leg picks the knee/foot placement with the lowest summed error on its own bone lengths; digitigrade legs (UT3 Krall) aim the thigh at stock's knee and bend knee and hock to put the foot on stock's.
6. **Gait speed and footstep notifies:** Matches locomotion cycle rates to UT2004 speeds (`440 UU/s` run, `176 UU/s` walk/crouch) and inserts `PlayFootStepLeft` / `PlayFootStepRight` notifies at real foot-landing frames. Notifies are written as `#exec ANIM NOTIFY` lines **after** `#exec ANIM DIGEST` (before it, ucc drops them silently).
6a. **Core slot fill:** Stock moves the character lacks (`TurnL/R`, `Rifle_Aimed/Burst`, `Biggun_*`, `Crouch_Aimed/Burst`, `WallDodge*`, `DoubleJump*`, `Weapon_Switch`, `Hit*`) are filled from the character's own nearest clip; hits with no source get a short synthesized flinch. Swim clips are not invented (UC2 has none).
6b. **Stock timing parity:** Run/walk/crouch loops are retimed so planted-foot speed matches the stock archetype (no foot slide), and dodges, jumps, hits and weapon switch are retimed to within 10% of stock length.
6c. **Clips that cannot fit (Unreal II, U2XMP and other generic UE2 sets):** a source clip is set aside and stock's clip is moved onto the skeleton instead when it is a held pose where stock's moves (Unreal II dodges), a movement loop with the trunk turned over 35 degrees (Unreal II strafes), a loop whose stride needs under 0.67x or over 1.5x speed, or a timed one-shot under half or over twice stock's length. The port report names each swap and why. A stock loop moved onto a short-legged body keeps pace up to 1.25x, then splits the gap between step rate and foot slide, capped at 1.5x. Facing is solved from the forward run first (the planted foot of `RunF` slides straight back), the idle stance second.
6c. **Per-frame weapon hold:** In the hold clips (`Idle_Rifle`, `Idle_Biggun`, `*_Aimed`, `*_Burst`, `Crouch_*`) the gun hand and support hand are solved by two-bone IK to where the stock archetype holds the gun, frame by frame, scaled by height, with the elbow pole aimed at stock's elbow. `--keep-source-grip` turns this off (Xan Boss used it until 2026-12-11; his UT3 shoulder pads ride up a little under the stock grip).
6d. **Player sex:** `.upl` `Sex=Female` is set from the same name/skeleton guess used to pick the stock archetype (catches UT99 `SGirl`/`FCommando`, UC1 `*Fem*`, UC2 heroines).
7. **Retail 3369 `.upl` safety:** Prevents stock roster name collisions (auto-suffixing `_UT99`, `_UC1`, `_UC2`, `_U2`, `_UT3`), checks required fields and duplicate names, and flags any `Menu=` value other than `""` or `"SP"` (non-standard `Menu=` values hide characters behind a question mark on retail 3369; `port-ut2004` emits an empty `Menu=""` by default). Note: `--anim-pkg` accepts both external UT3 `AnimSet` `.upk` files and companion Unreal II `*Anims.gem` files.

---

## Compiling and binary verification (`--compile` & `verify-ut2004`)

Add `--compile` to stage directly into your UT2004 install (or a sandbox copy passed with `--ut2004 <DIR>`), register the package, run `ucc make`, automatically patch any zeroed multi-material `FMeshMaterial.TextureIndex` entries on the compiled `.u`, and verify the built binary:

```sh
unrealizer port-ut2004 "<UT99>/System/BotPack.u" \
  --asset Soldier --skins "<UT99>/Textures/SoldierSkins.utx" \
  --name UT99Soldier --ut2004 "<UT2004>" --compile --strict
```

You can also run the standalone verifier on any existing UT2004 character `.ukx` or `.u` package (including your own packs):

```sh
unrealizer verify-ut2004 "<UT2004>/Animations/MyPack.ukx" \
  --mesh MyChar --upl "<UT2004>/System/MyPack.upl" --strict
```

### Verification checks

| Check | What it verifies |
|---|---|
| `scale` | Standing height vs matched stock UT2004 archetype |
| `ground` | Idle sole height and worst grounded locomotion floor drift (`UU`) |
| `weapons` | Right-hand hold position and `Bone_weapon` barrel aim dot product (on Biped rigs) |
| `vehicles` | Mean and worst joint deltas in `Vehicle_Driving` against stock UT2004 |
| `animations` | Core UT2004 slot coverage, antipodal quaternion sign flips, and loop seams |
| `foot_slide` | Median planted stance-foot backward ground speed during `RunF` vs UT2004's `440 UU/s` pawn run speed |
| `fmesh_materials` | Binary `FMeshMaterial.TextureIndex` validity on multi-material meshes (`.ukx`/`.u`) |
| `retail_3369_imports` | Static import scan rejecting OldUnreal-only dependencies (`PlayerSounds2`, etc.) |
| `upl` | Quoted-comma `.upl` parser checking missing fields, duplicates, retail locks, and stock name clashes |

Pass `--json` before either command (`unrealizer --json verify-ut2004 ...` or `unrealizer --json port-ut2004 ...`) for machine-readable output, or call `unrealizer_verify_ut2004` / `unrealizer_port_ut2004` through the [MCP server](mcp.md).

## Full 5-game visual + retail-3369 engine soak test (sandbox)

Run the end-to-end verification matrix across UT99, UC1/UE2, UC2, Unreal II, and UT3 in an isolated sandbox (never touching the live Steam install):

```sh
python3 scripts/verify_ut2004_sandbox_matrix.py [--ut99-roster] [--cases-json extra.json [--only-extra]] [--keep-sandbox]
```

`--ut99-roster` adds the PC UT99 SGirl, Commando, FCommando and Boss meshes. `--cases-json` adds your own cases (a JSON list of objects with `label`, `name`, `from`, `source`, `asset`, `head`, `skins`, `anim_pkgs`), and `--only-extra` runs just those.

The harness compiles all five ports via `port-ut2004 --compile`, checks all 8 binary metrics (including `foot_slide`), renders a 5x3 visual contact sheet (`Idle_Rifle`, `RunF`, `Vehicle_Driving`) directly from the compiled `.u` binaries, and boots a live retail-3369 UT2004 dedicated server (`wine UCC.exe server`) with a probe mutator verifying `.upl` roster visibility, `DynamicLoadObject` mesh/skin/species loads, live `xPawn.Setup`, and animation playback.

---

## Team skins

Every port gets `<BodySkin>_0..3` (red, blue, green, gold) and, when the face slot has team art, `<FaceSkin>_0..3` plus `TeamFace=1` (`ut2004_port/team.rs`). Team-coloured slots are moved to skins 0 and 1, because UT2004's `SpeciesType.SetTeamSkin` only swaps those two. Each game keeps its own method:

| source | how |
|---|---|
| UT99 `<skin>T_0..3`, Unreal II `<stem>_Red/_Blue/_Green/_Gold` | the game's own four textures |
| UT3 `_VRed_`/`_VBlue_`, UT2004/UC1 `<skin>_0/_1` | red and blue as shipped; green and gold are the red art hue-rotated inside the red-vs-blue region to 120 and 60 degrees (UC2 `TeamInfo` hues). This is how UT99 built its own four (checked: 5-10/255 mean error vs UT99's real green and gold) |
| UC2 `<stem>_Team` | UC2 `TeamSkinShader.psh`: `lerp(team, team * c0, saturate(128 * team.a))` with UC2 `TeamInfo` colours, alpha from the neutral skin. The shader's self-illumination from the same selector is not carried over |

`port_report.json` lists `team_skins` (method, sources, region share, hue rotation). The sandbox soak calls `SetTeamSkin` for all four teams and checks the pawn's skins.

## Base `.utx` textures vs UrGLDrv `.upbr` PBR packs (2026-12-26)

Public character packs must keep real, DXT-compressed textures (`DXT1`/`DXT5`, keeping `MASKED=1` / alpha channels intact) inside their regular `.utx` files rather than replacing them with empty shells or stub pointers to UrGLDrv `TexturesPBR/` `.upbr` packs:

- **Multiplayer package matching:** For packages a UT2004 server lists or requires (`ServerPackages`), clients and server must share the same or a network-compatible `.utx` package build (UE2 matches package GUID/generation). UrGLDrv clients cannot substitute an unconformed stub `.utx` against a server running full `.utx` files for stock-renderer players.
- **Stock renderer & fallback compatibility:** Stock renderers (`OpenGLDrv`, `D3DDrv`, `D3D9Drv`) and clients without the optional PBR pack ignore `TexturesPBR/` completely. Under UrGLDrv, `SidecarDiffuse=False` restores the `.utx` diffuse, while `SidecarPBR=False` alone disables `_N`/`_ORM`/`_E` and INI overrides but leaves `_D` active (both must be off for full `.utx` fallback).
- **Engine & UrGLDrv runtime reliance (UrGLDrv behavior verified in `UrGLDrv/src/abi/linux_3374/material_translate.cpp` and `src/gl/sidecar_pbr.{h,cpp}`):** UE2 cannot reference `.upbr` packs natively. The engine loads `.utx` objects first (including character portraits, which UrGLDrv renders through the normal texture path with no portrait-specific logic), and UrGLDrv resolves sidecars at render time by `Package.TexName` (`ReadObjectPackageAndName` -> `SidecarStore::Resolve`). `IsPlainStaticTexture` gates whether `_D` may replace a `UTexture`, `AspectMismatch` logs a warning (without rejecting `_D`) if aspect ratios differ, and `ApplySidecarDiffuse` preserves original `.utx` cutout/alpha masks whenever an opaque `_D` sidecar has no alpha channel (keeping original diffuse if no free stage/node can hold the required alpha). Clamp modes and material/shader/combiner trees also come from `.utx`.
- **Private UrGLDrv-only caveat & size strategy:** Shipping the same shrunk stub `.utx` to every client still satisfies package matching, but stock-renderer players see the poor stub textures, so stubs only make sense in a closed UrGLDrv+PBR-only setup (which still needs valid texture names, material trees, engine-loaded portraits, recommended matching aspect ratios, and intact alpha masks). To save space safely for public packs, compress base `.utx` textures with DXT and distribute GPU-compressed `.upbr` packs (`BC4`/`BC5`/`BC7`/`DXT`, aliasing shared `_N`/`_ORM` maps via `NormalFrom`/`OrmFrom`) as separate optional downloads.

## Moves the source has none of

If a source has no clip at all for a stock slot (UC2 has no swimming), `SwimF/B/L/R` and `Swim_Tread` are stock's clips moved onto the character's skeleton (`motion.rs::retarget_stock_clip`): pelvis and spine take stock's change of orientation and height-scaled move, spine and arm/leg segments point where stock's do, head/hands/feet take stock's orientation change. The port notes the largest segment angle off stock (UC2 Lauren: 0.36 deg).

## Port voices

`python3 scripts/port_voice_spec.py --out <dir>` writes one voice spec per lineup port from the release packs' own voice and sound-group classes (UT99: `UT99Voice_*` + `voice_map.json`; UT3: `Voice_UT3_*` + `Effort*`; UC2: `Voice_UC2_*` + `SoundGroup_UC2_*`; U2: `U2Voice_*` + `U2SG_*`; UC1: stock female merc voice + UC1's fuller pain/death list). Then `port-ut2004 ... --voice <dir>/<Name>.json`; the sandbox matrix takes `--voices <dir>`.

The port gets `<Pkg>Voice`, `<Pkg>SoundGroup` (the species' stock group with the spec's sounds on top) and `<Pkg>Species`, and its `.upl` gets `Species=<Pkg>.<Pkg>Species` and `Voice="<Pkg>.<Pkg>Voice"`. Sounds from the packs' packages are copied into the port's `.u` (group = role) and levelled per clip to the stock median of their role; stock sounds the pack points at stay references. Mapping: UT99 Soldier/PS2 Male -> Male Two, SGirl -> Female Two, Commando -> Male One, FCommando -> Female One, Boss and UT3 Xan -> Boss (UT3 has no Xan voice set), Krall -> Krall Scythe, U2 Marine -> M21 Marine (MarineMedium), UC2 Lauren -> Lauren.

## Port effects

The same spec carries an `fx` block: the code-driven effects each game's release pack wires in its species `Setup`, so the port triggers them the way the pack (and the source game) does. `port_voice_spec.py` reads the pack species chain (base to leaf), keeps the effect statements (helpers spawned on the pawn, footsteps by floor, spawn-in / de-res effects, body-impact sounds, gib group) and drops the ones about the pack's own mesh, skins or records. Classes that test the pack's mesh by name (UC2 `UC2MotionEffects`, `UC2RaidenBodyFX`, `UC2Footsteps`) are copied into the port as `<Pkg>_<Class>` with the test pointing at the port's mesh; the rest are used from the pack's `.u` (`#exec OBJ LOAD`). The species gets a static `Setup` that runs these lines after `Super.Setup`.

- UC2 (Lauren, Raiden): per-surface footsteps, double-jump bursts on hands and feet, landing puffs, cold breath (Raiden), Raiden's pulsing lightning shell (`K_Male.Raiden_FX`, animated by the owner), UC2 head gibs.
- UT3 Krall: UT3 spawn-in and de-res, body-impact sounds, footstep rhythm (`UT3FootstepCadence`), the FX controller, Krall gibs.
- U2 Marine: per-surface U2 footsteps, U2 spawn effect, body impacts, U2 gibs.
- UC1: `UC1PawnFX` (UC1 death moves and de-res).
- UT99 (the pack only sets gibs): footsteps from UT99's own `TournamentPlayer.FootStepping`, one of `BotPack.FemaleSounds` stone02/04/05 at random on every floor, levelled to stock's step loudness (`footsteps` in the spec).

Ragdoll: each port gets its own, built from its source game's physics data (`ka.rs`), written as `KarmaData/<Pkg>.ka` and named in the record (`Ragdoll=<Pkg>`). The spec's `fx.ragdoll_source` names the source (`ka` file or UE3 package, `asset`, extra `chains`):

| Port | Source | Extra |
|---|---|---|
| UC2 Lauren | UC2 `KarmaData/RagDolls.ka` `Lauren` (24 parts, her tails) | |
| UC2 Raiden | UC2 `RagDolls.ka` `Anubis` (UC2 gives him the male ragdoll) | loincloth chains `FrontLoin`, `RearLoin` |
| UC1 | UC1's own `Human.ka` `Female2` (Xbox disc, UT2003-era shapes) | ponytail |
| UT3 Krall | UT3 `CH_AnimKrall.upk` PhysicsAsset (32 bodies, 11 cloth flaps) | |
| Xan | UT3 `CH_AnimHuman.upk` `SK_CH_BaseMale_Physics` | |
| UT99 (no ragdolls in UT99) | UT2004 `Human.ka` `Male2` / `Female2` | SGirl, FCommando ponytails |
| U2 Marine | U2 `Player/PlayerRagdoll.gem` (U2 gave Marines none; they share the player's skeleton) | |

Fitting keeps the source's shapes, masses, joint types, limits and child-side joint frames; scales lengths by the port's size against the source's (median over joints); rebuilds every `PART` frame and the parent side of every joint (`POS2`, `*_AXIS2`) from the port's bind pose, so each joint starts at rest. Ragdolls are in engine space: ActorX `.psk` files are Y-mirrored against it (import mirrors them back), so the port's bones are mirrored before fitting. The notes give the largest joint-frame change against the source (UC2 Raiden 5 degrees; Krall 32 at the forearms, whose bind pose differs from the gameplay mesh the PhysicsAsset was made on). Unreal II Golem ragdolls (`GemRagdoll`) are read by `ka.rs::from_golem_ragdoll`: 16 shaped solids (boxes, capsules) of 66 plus the 4 shapeless ones between them (spine, spine2, clavicles) as bodies without geometry, hinge joints with U2's limits (knees 0-90, elbows 0-115 degrees); parts touch only the world (U2's capsules overlap). UE3 PhysicsAssets are read by `assets/ue3/physics.rs`: shapes in Unreal units, joint positions already x0.02, swing/twist limits in degrees (unlimited = 2.6 rad); masses follow shape volume and sum to 1 like UT2004's own; cloth bodies touch only the world. Extra chains are thin light capsules on loose cones that touch only the world. Unreal II ragdolls are matched by the template roles of their joint tree and fitted bone by bone (`fx.ragdoll_source.skeleton` names the `.gem` with the bind skeleton when the ragdoll file has none). Without a source the port falls back to the first installed ragdoll whose bones the mesh has (`ragdoll.rs`); when neither the source's ragdoll nor an installed one fits (a stock ragdoll with a bone the mesh lacks closes UT2004 on death), `ka.rs::auto_ragdoll` builds one from the skeleton: a capsule on each main bone (no nubs, ends, fingers, toes, face or helper bones, none shorter than 4% of the body) on a cone joint to its nearest kept parent. `unrealizer ragdoll <src> --asset A --psk P.psk --name N [--mesh-scale k] [--skeleton S.gem] -o X.ka` fits one ragdoll on its own (appending to `X.ka` replaces a same-id asset).

Live check: `scripts/verify_ut2004_fx_client.py` (after the matrix with `--keep-sandbox`) runs the OldUnreal 3374 Linux client on a private Xvfb display (effects only spawn where the game draws, so the dedicated-server soak cannot see them), spawns every port and logs and photographs: helpers after `Setup`, a real double jump, the spawn-in effect, gibs, then each death one at a time (UT2004 keeps only 4 ragdolls and drops the oldest) with a close-up of the body and its head-to-root span before and after. `--gib-odd` gibs the other half. `--names Raiden,UC2RaidenSB` puts the pack's Raiden beside the port's. `--bots ROUNDS [--record SECONDS]` plays (and films) a bot match as the ports. `--lineup ANIMS.txt --names A,B` stands stock Natron and Sphinx beside the named ports in open air, loops each listed animation on all of them and films it from the front, the side and above (`lineup.mp4`); `scripts/lineup_review.py strips` turns a film into sheets, `compare` stacks a before and an after film in step.

## Release packs vs ports

`scripts/release_lineup.py --matrix <matrix_report.json> --sandbox <sandbox> --out <dir>` runs `portcheck` once per port and once per matching release-pack character and writes a side-by-side table. Last run: [ut2004-port-lineup.md](ut2004-port-lineup.md).

---

## Status (2026-12-11, local only)

Checked against the porting checklist (`~/Projects/ut2004-port-check`, `portcheck check` with a `[reference]` pin per port), 12-character sandbox (UC2 Raiden added 2026-12-11):

- timing PASS on every port (Lauren's swim now filled); scale PASS 11/11; team skins PASS (all four colours, live `SetTeamSkin` check 11/11); weapons within 4% of stock on every port (Xan Boss on the stock grip since 2026-12-11); vehicles PASS on every port (0.3-2.5% of height; UT3 Krall 5.4%, hands kept clear of the snout).
- Retail 3369 soak: 11/11 load, animate and switch team skins.
- Against the release packs (9 pairs; same status ranked by the measured gap to stock): ports better on 38, release better on 0, same on 16. The 16 ties are exact by the checklist's own rule: scale (any idle height inside the stock range passes) and team skins (4 of 4 colours on both). Xan Boss moved to the stock grip (owner, 2026-12-11): weapon hold 0-1% of height vs the pack's 15%/22%.
- Footing: idle, walk, run and turn clips get stock's lowest point and stock's average footing (`motion.rs::match_stock_floor_track`, step 5e2, phase-free: the clip's own bob is moved and scaled), so `portcheck` ground is at most 1.9 UU on every port (packs 2.2-8.8).
- Sound: every port has its own voice (taunts, orders, acks) and effort sounds (pain, death, jumps, landings) from its source game, as the release packs mapped them, built into the port's own `.u` and levelled to stock UT2004 loudness per role. `portcheck` sound PASS on all 9 lineup ports, every role within 0.4 dB of stock (see "Port voices" below). Live probe: all 11 load their voice class and play their own pain and death sounds.
- Precision pass (2026-12-11, owner "all 5"):
  1. Weapon-hold clips take stock's frame count and rate, so every stock sample lands on a solved key: gun hand 0% of height from stock on every port (was up to 4% between keys). Footing runs three passes.
  2. Gameplay attach points: ports get every tag UT2004 script asks for (`righthand` gun, `head` headshot zone, `spine`, `lthigh`/`rthigh`, `lfarm`/`rfarm`, `lfoot`/`rfoot`, `lshoulder`/`rshoulder`) as `ut_*` helper bones whose frame equals the stock bone's at Idle_Rifle frame 0 (since 2026-12-22 `head`, `spine`, `lthigh`/`rthigh` and `lfarm`/`rfarm` point at weighted joints instead, so `HideBone` works) (`motion.rs::add_stock_sockets`, step 5g; `righthand` uses stock's `128,64,64` rotator). Before this the ports had none, so the third-person gun fell back to the mesh root. The gun hand turns the way stock's does on every hold frame. Live check (probe holds each pawn in Idle_Rifle frame 0 and reads the tags a tick later): all 11 ports attach all 12 tags; gun socket 0.0 degrees from stock on every port.
  3. `portcheck` samples every frame (max of both clips' frame counts, at least 16) and vehicles reports the worst frame.
  4. Seat: the pelvis may tilt (12 degrees pitch, 6 roll) when that brings knees and feet closer to stock's; spine keeps its orientation. Vehicles 0.2-1.9% of height (was 0.3-2.5%); Krall 5.3%.
  5. Compiled read-back (`verify.rs::compare_compiled_to_ir`, `compiled_roundtrip` check after every compile): ucc's import and digest move a joint at most 0.22 UU and 0.38 degrees on the matrix. That is the floor; pass is set at 0.5 UU / 1 degree.
- Ragdolls (2026-12-11): every port has its own `KarmaData/<Pkg>.ka` from its source game (UC2 `RagDolls.ka`, UC1's disc `Human.ka`, UT3 PhysicsAssets with Krall's 11 cloth flaps, U2's player Golem ragdoll for the Marine, UT2004's own human ragdoll for UT99) plus flopping chains (Raiden's loincloth, UC1 / SGirl / FCommando ponytails). Live 3374 client, one death at a time: 12/12 go to a Karma ragdoll, no crash or assert, head-to-root span within 3% on 9 ports (Xan curls up to 62%, Krall stretches out of his hunch to 122%); close-ups of every body lying on the ground.
- Support hand: 0% of height off its stock place on the gun on every port (was 0-7%, Xan worst). Two causes: the same between-key error as the gun hand (fixed by the stock frame count), and arms too short to reach (Marine): `motion.rs::reach_with_clavicle` swings the clavicle toward the target first when it is beyond 99.5% of arm reach.
- Effects (2026-12-11, owner "extra fx like Raiden lightning and jumping particles and breathing etc all linked code"): every port runs its game's effect code (see "Port effects"). Live 3374 client, 12 ports: all helpers spawn; double jump fires UC2's bursts (Necris for Lauren, Raiden's for Raiden; UT3 Krall's dodge burst); spawn-in uses each game's effect (UT3 `UT3TransOutRed`, U2 `U2SpawnEffectRed`); 48 gibs; all 12 die with no crash. Raiden's lightning shell draws and pulses on the port exactly as on the pack's Raiden (same mesh, both `LastRenderTime` live, same on/off timing). Retail soak 12/12; lineup better 43 / worse 0 / same 17.
- Unreal II movement & look parity (2026-12-12): Unreal II ports keep their own movement clips (`--keep-source-clips`, default on for Unreal II and U2XMP roster), stop spinning on turns/strafes (`turn_whole_clip`, eye-based facing fallback, strafe chest twist back), stand the upper body up and turn the chest side-on to the gun in rifle clips before placing both hands, turn off default upper-body smoothing (Blender audit across 28 ports: weights within 0.05 mean, own clips under 2 deg), resolve heads via `CommonBlueprint`, and render energy-field shaders (`OpacityFallback` + team mask) alpha-blended (`DXT=5 ALPHA=1`).
- Open: UC1 has no matching release character for the stock-merc test asset; U2 pack has no MarineLight (compared with MarineMedium).

## Whole rosters

`python3 scripts/port_roster.py unreal2 --out <dir> [--only A,B] [--ut2004 <sandbox> --compile]` ports a game's whole roster in one go: 36 Unreal II characters (8 Marine Light variants, Marine Medium / Heavy, 3 Izanagi, 3 Merc Fem, 3 Skaarj, colonists, the story characters and the 6 U2XMP classes). Each entry names its source file and variant, animation set and the game's own ragdoll; voice, sounds and effects come from the U2 release pack's classes via its `xplayersU2Chars.upl` record (`port_voice_spec.py`). Writes `specs/`, one port per character and `roster_report.json` (result, warnings, ragdoll). Unreal II body variants mount the head their blueprint names (`AttachBlueprint`), from the head or helmet file. Story characters, which U2 never gave team colours, take the pack's derived team skins with `--team-skins <dir>` (`<SlotTexture>_Red|Blue|Green|Gold.png`).

Add `--golem-bake` (Unreal II only) to give each character Unreal II's own animation timing and the `U2AnimRuntime` rules. It covers 27 of the 36. Kai, Neban and Tosc are skipped because no shared agent fits their bodies, and the six U2XMP classes because they have no Golem agent. Run the port without the flag for those nine. With `--ut2004` it replaces that character's old rules class in the sandbox first.
