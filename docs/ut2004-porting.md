# Mathematical UT2004 Character Porting (`port-ut2004` & `verify-ut2004`)

Unrealizer can port characters from **UT99 / UE1**, **Unreal Championship 1 (UC1)**, **Unreal Championship 2 (UC2)**, **Unreal II (Golem `.gem`)**, and **Unreal Tournament 3 (UE3)** into ready-to-compile **UT2004** player packages, calibrated mathematically against your installed stock UT2004 characters.

You supply your own legally owned game files ([LEGAL.md](../LEGAL.md)).

---

## Quick examples

### UT99 / UE1 (vertex-animated `LodMesh` or Bonus Pack 4 `SkeletalMesh`)

```sh
unrealizer port-ut2004 "<UT99>/System/BotPack.u" \
  --asset Soldier \
  --skins "<UT99>/Textures/SoldierSkins.utx" \
  --name UT99Soldier -o ./out/UT99Soldier
```

Vertex-animated UT99 models extract a neutral standing frame, align to the matching stock UT2004 skeleton (`HumanMaleA`, `HumanFemaleA`, `SkaarjAnims`, or `Bot`), compute smooth anatomical bone-segment weights (up to 4 bones per vertex with left/right limb isolation), and link the stock UT2004 `MeshAnimation`.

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

Unreal II ports rename `Merc *` bones onto `Bip01 *` / `Bone_weapon`, prefer rifle (`LG`) stance clips over pistol (`SM`) clips, apply zero-phase upper-body mocap smoothing while keeping pelvis and legs anchored, match locomotion playback rates to UT2004 speeds, detect real footstep notifies, and synthesize a seated `Vehicle_Driving` pose.

### Unreal Tournament 3 (`.upk` / `.xxx` + external `AnimSet` `.upk`)

```sh
unrealizer port-ut2004 "<UT3>/UTGame/CookedPC/Characters/CH_Krall_Cine.upk" \
  --asset SK_CH_Krall_Cine_Male01 \
  --anim-pkg "<UT3>/UTGame/CookedPC/Characters/CH_AnimKrall.upk" \
  --name KrallUT3 -o ./out/KrallUT3
```

UT3 ports merge compatible external `AnimSet` packages (`--anim-pkg`), map UT3 gameplay sequences onto UT2004 `xPawn` slots, append UT2004's 16 required alias leaf bones without altering original UT3 vertex weights, and pin unkeyed PhysX cloth and hair tracks to their exact `.psk` bind translation so UE2 ActorX never collapses them to `(0,0,0)`.

UT3 custom characters often split into parts that each carry their own material (for example `*_Torso` with the body texture and `*_Head` with the head texture). Port the body part with `--asset` and add the head part with `--head`; it is merged as skin slot 1 (`FaceSkin`). A mesh that still has only one material reuses its body skin as `FaceSkin`, which the UT2004 player record needs.

**UT99 Boss (Xan):** the PC `BotPack.u :: Boss` vertex mesh has no matching PS2 skeleton or UV layout, so the automatic UT99 path gives poor deformation. Port a hand-rigged UT3 version instead, for example the Xan Mk I from the "UT99 Robots for UT3" pack, which keeps its UT3 weights and plays UT3's human animations:

```sh
unrealizer port-ut2004 CH_UT.upk --from ut3 --asset SK_CH_XanMk1_Torso --head SK_CH_XanMk1_Head \
  --anim-pkg "<UT3>/UTGame/CookedPC/Characters/CH_AnimHuman.upk" --name XanBoss --keep-source-grip -o ./out/XanBoss
```

`--keep-source-grip` keeps Xan's own UT3 rifle hold. The automatic stock-grip fix raises his arms while
his big shoulder pads stay on the collarbone, which looks squashed.

---

## Automatic mathematical calibration

When a UT2004 install is detected (or passed via `--ut2004 <DIR>`), `port-ut2004` measures the closest stock archetype (`HumanMaleA.MercMaleD`, `HumanFemaleA.MercFemaleA`, `SkaarjAnims.Skaarj2`, `Jugg.JuggMaleA`, or `Bot.BotA`) and runs:

1. **Quarter-turn facing alignment:** Compares the character's horizontal left-to-right body axis against stock UT2004 and snaps `RotOrigin.Yaw` in 90-degree increments so the character always faces `+X` forward.
2. **Scale and floor grounding:** Solves `MESH SCALE` and `MESH ORIGIN` so standing height and foot-sole Z match the stock archetype, and anchors grounded run/walk/crouch loops to the floor.
3. **Quaternion continuity and loop seams:** Normalizes non-unit rotations and removes antipodal sign flips (`dot < 0`) so UE2 quaternion slerp never twists limbs backwards mid-clip.
4. **Weapon basis calibration:** Aligns `Bone_weapon` barrel aim (`dot -> 1.000`) on Biped-family rigs.
5. **Two-bone IK vehicle seating:** Synthesizes `Vehicle_Driving` directly in pawn space when missing or unseated, keeping hands and feet level on controls and pedals.
6. **Gait speed and footstep notifies:** Matches locomotion cycle rates to UT2004 speeds (`440 UU/s` run, `176 UU/s` walk/crouch) and inserts `PlayFootStepLeft` / `PlayFootStepRight` notifies at real foot-landing frames.
7. **Retail 3369 `.upl` safety:** Prevents stock roster name collisions (auto-suffixing `_UT99`, `_UC1`, `_UC2`, `_U2`, `_UT3`), checks required fields and duplicate names, and flags any `Menu=` value other than `""` or `"SP"` (non-standard `Menu=` values hide characters behind a question mark on retail 3369; `port-ut2004` emits an empty `Menu=""` by default). Note: `--anim-pkg` accepts both external UT3 `AnimSet` `.upk` files and companion Unreal II `*Anims.gem` files.

---

## Compiling and binary verification (`--compile` & `verify-ut2004`)

Add `--compile` to stage directly into your UT2004 install (or a sandbox copy passed with `--ut2004 <DIR>`), register the package, run `ucc make`, automatically patch any zeroed multi-material `FMeshMaterial.TextureIndex` entries on the compiled `.u`, and verify the built binary:

```sh
unrealizer port-ut2004 "<UT99>/System/BotPack.u" \
  --asset Soldier --skins "<UT99>/Textures/SoldierSkins.utx" \
  --name UT99Soldier --ut2004 "<UT2004>" --compile --strict
```

You can also run the standalone verifier on any existing UT2004 character `.ukx` or `.u` package (including community mods or your own packs):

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
