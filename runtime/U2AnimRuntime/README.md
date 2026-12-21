# U2AnimRuntime

> **Status (2026-12-19): experimental.** It compiles and binds for four characters. The owner reviewed round 5 and found it not yet 1:1 with original Unreal II. Rounds 6 and 7 changed the gun holds and added HeavyArmor, and the owner has not judged them yet. See `docs/findings.md`, sections "Golem round 5 outcome" to "Golem round 7".

Optional UnrealScript animation layers for Unreal II characters ported to UT2004 3369/3374. The runtime needs a generated rules class for each supported mesh. **The four source classes alone register no characters.** The [generator contract and example](SPEC.md) describe the required class names, slots, timings and bone axes.

## Build and enable

Use a **disposable UT2004 build copy** with the stock packages, compiler and a working `System/UT2004.ini`. Run these commands from the repository root. Set `UT` to the absolute path of that copy. The JSON reports go to a separate directory.

```sh
cargo build -p unrealizer-cli
U2="$HOME/.local/share/Steam/steamapps/common/Unreal II The Awakening/Meshes/Characters"
UT=/tmp/UT
target/debug/unrealizer port-ut2004 "$U2/MarineMedium/MarineMediumBody.gem" --from unreal2 --name MarineMedium --golem-bake --golem-rules-uc --ut2004 "$UT" --compile -o target/compile/MarineMedium
target/debug/unrealizer port-ut2004 "$U2/Aida/Aida.gem" --from unreal2 --name Aida --golem-bake --golem-donor-agent MercFem --golem-rules-uc --ut2004 "$UT" --compile -o target/compile/Aida
target/debug/unrealizer port-ut2004 "$U2/SkaarjLight/SkaarjLight.gem" --from unreal2 --name SkaarjLight --golem-bake --golem-rules-uc --ut2004 "$UT" --compile -o target/compile/SkaarjLight
```

Each port writes the four runtime sources, one mesh subclass, the character sources and the System records. `--compile` registers the runtime and character under `[Editor.EditorEngine]`, rebuilds the shared package including prior subclasses, then builds and verifies the character. Linux 3374 uses `System/UCC make -nohomedir`. Keep the entire source tree between builds. A precompiled runtime alone cannot preserve other characters' rules. The CLI replaces the shared sources on each run and rejects duplicate subclass names ignoring case. To rebuild the same character, remove its previous generated subclass from the disposable copy first.

For manual builds omit `--compile`, merge the staged package directories and System records from `-o` into the build copy, and append `EditPackages=U2AnimRuntime` and each character's `EditPackages=<Name>` after XGame. Remove old generated binaries in the copy before running `ucc make -nohomedir` from System. UCC skips existing packages.

Ship **one matching** `System/U2AnimRuntime.u`, `U2AnimRuntime.ucl` and `U2AnimRuntime.int` with all character `.u` and `.upl` files and any generated KarmaData assets. The UCL registers the mutator in the UT2004 cache. The INT provides the English menu text. Distribute the records to clients with the pack. Add the following to the host's and standalone demo recorder's `System/UT2004.ini` for the example pack.

```ini
[Engine.GameEngine]
ServerPackages=U2AnimRuntime
ServerPackages=MarineMedium
ServerPackages=Aida
ServerPackages=SkaarjLight
```

Enable **Unreal II animation runtime** in the mutator list or append `?Mutator=U2AnimRuntime.U2AnimMutator` to the map URL. In an existing list, append the class with a comma. For demo playback install the matching versions and character records. The recording must contain the director. The explicit runtime ServerPackages entry was necessary in the standalone recording test even with `bAddToServerPackages=True`.

Without the mutator the character uses its normal baked UT slots. An unregistered mesh, a short-name collision with the wrong object path, or an optional species mismatch never gets a driver.

## Execution model

All `U2AnimMutator` instances share one always-relevant `U2AnimDirector` with dirty-only replication, no replicated movement and no custom RPCs or properties. A dedicated server supplies this marker and keeps native pawn animation for game logic. The standalone player, listen host and each simulated client including a demo viewer run the director's timer. Every 0.1 s it checks dynamic pawns and attaches one local driver with `RemoteRole=ROLE_None` per eligible pawn. Successful mesh lookups stay cached. Failed lookups retry after five seconds. Late joins, respawns and client-specific mesh choices use the same path. The driver uses fixed-size per-frame state. No pawn scans, string construction, dynamic array growth or object creation occur in its Tick.

The driver leaves `bPhysicsAnimUpdate` on. In the exported UT2004 scripts, `Engine.Pawn` reserves 2 through 11 for physics animation. Native `UpdateMovementAnimation` dispatches ground, airborne and swimming updates. `XGame.xPawn` uses channel 0 for full-body state, wall dodges, double jumps and directional hits. Its `StartFiring` and `SetAnimAction` use channel 1. `StopFiring` changes FireState and `AnimEnd(1)` handles the idle transition. Disabling native updates would also change how the pawn handles jumps, landings and movement.

| Channels | Ownership |
|---|---|
| 0, 2–11 | Native base, movement, air and notifications. |
| 1 | Native weapon clock. The driver mutes the weight of handled actions while preserving playback and AnimEnd. |
| 12 | Generated movement cycles or weighted standing idle. |
| 13 | Turn, takeoff, dodge, flip or landing envelope. |
| 14–18 | Synchronized upper copies for Spine1, Spine2, neck and both clavicles. Three mask levels need five physical stages because each AnimBlendParams takes one subtree. Already masked clips use only 14. |
| 19 | Directional Spine1 hit reaction. |

In the 3374 export, `Engine.Pawn` replicates both `Health` and `HitFxTicker` reliably without an owner restriction. `FireState` is local. Simulated `xWeaponAttachment.ThirdPersonEffects` calls `StartFiring` or `StopFiring` from the replicated `FlashCount`. The driver checks native channel playback and uses the flash count at a proxy loop boundary to catch a missed stop. It restores channel 1 when the native idle resumes and the action layer clears.

The driver reads channel transitions and restarts, `AnimAction`, physics, velocity, `HitFxTicker` and health. It never calls PlayFiring, PlayWeaponSwitch or AnimEnd, writes AnimAction, or sends action messages. Extra copies disable notifies to avoid duplicate footsteps. Recognized taunts, typing and unmapped upper actions yield ground control. Mods that use these same high stages or override the stock channel conventions need coordination.

Rules written by a bake that had a stock body to copy carry `bStockArms=True`. Their clips already hold the gun as UT2004 does, so upper-body channels blend in pawn space and the view ray gets no velocity lead. Either one would pull the gun off the aim while the hips swing.

The default Armor look chain temporarily disables `bDoTorsoTwist`. Native 3374 `SetTwistLook` uses a root rotation and the same pitch/4 and negative twist/3 components on three direction controllers. This differs from Armor's four targets. The driver clears the old controls, reads the same signed `ViewPitch` as `SetTwistLook` (a bot's controller rotation carries no pitch), clamps pitch to ±14500 Unreal units and applies a horizontal forward-velocity correction to a 100 UU view ray. A local integration may assign `U2AnimDriver.HeadTarget` for independent gaze. Skaarj lateral runs clear the upper layer. Pelvis twist stays disabled because the GAL provides no angle.

Swimming, climbing a ladder and flying pause the layers. The same driver resumes on walking or falling if the mesh, instance and species still match. A mesh, instance or species change, driving or disabled physics animation ends the binding. On live pawns the driver restores the prior twist flag and clears its own weights and controllers on the original mesh instance. Death, tear-off and ragdoll teardown leave the pose and twist flag untouched. No Karma impulse, hitbox, movement or damage code is installed.

## Headless binding check (Linux 3374)

Use the three names above plus a HeavyArmor port named `MarineHeavy` (`MarineHeavy/MarineHeavyBody.gem`), or edit `Models` in the probe. `Models(3)` must be the heavy one. In the disposable copy place [CheckBindings.uc](Tests/CheckBindings.uc) in `U2Probe/Classes` and append `EditPackages=U2Probe` after the runtime. Set `RenderDevice=Engine.NullRenderDevice` under `[Engine.Engine]` and disable forced default characters. From System run

```sh
./UCC make -nohomedir
SDL_VIDEODRIVER=dummy SDL_AUDIODRIVER=dummy ./UT2004 'DM-Rankin?Game=XGame.xDeathMatch?Mutator=U2AnimRuntime.U2AnimMutator,U2Probe.CheckBindings?QuickStart=True?NumBots=0?MinPlayers=1' -nohomedir -nosound -windowed -res=640x480 -ini=UT2004.ini -log=Probe.log -unattended -nullrender
grep 'U2PROBE' Probe.log
```

Expect the cache name and four `U2PROBE PASS` lines with matching rules, mesh and species, a playing channel-12 idle and the raw rifle burst. The probe checks all action, turn and idle clips, playback on channels 12–19, burst release back to the weapon hold, a repeated shot, stance changes during a burst or a turn, a taunt, director reuse, a deferred landing and pause/resume. It switches the local pawn using UPL records and exits automatically. Run standalone because a dedicated server only provides the director marker. Exclude the test mutator from the pack.

## Verification and limits

The source was checked against exported `Engine.Actor`, `Engine.Pawn`, `UnrealGame.UnrealPawn`, `XGame.xPawn`, U2's `AnimationControllerBase` and `U2Pawn`, the Armor and Skaarj GAL, and the local Golem agent analysis. The [bake design](../../docs/superpowers/specs/2026-12-16-golem-agent-bake.md) and [findings](../../docs/findings.md#unreal-ii-golem-agents-runtime-animation-layer-2026-12-16) describe the source data.

- Linux 3374 UCC compiled the runtime and all four generated subclasses with zero errors and warnings. The headless binding check passed for all four meshes, three runs in a row (2026-12-19). A commandlet resolved the Marine, Aida and Skaarj test meshes. A headless DM-Rankin Marine probe exercised idle, turn, switch, fire, jump, land, dodge and hit layers. It sampled pitch-driven bone movement, synchronized upper stages, the held dodge frame and restoration on stock mesh change. Death during a burst entered PHYS_KarmaRagdoll and removed the driver. A recorded standalone demo rebound the driver during playback with the runtime in ServerPackages. Stock loading-screen and demo spectator warnings appeared during headless replay.
- Checked: compiling and a live server with the retail Windows 3369 `UCC.exe` (under wine), side-by-side films against stock, and ragdoll appearance on Linux 3374. Still unverified: the Windows client's picture, live UTComp and a real dedicated/listen client pair. For a multiplayer check, use two viewers with different model choices, join mid-match, record and replay, switch characters, enter a vehicle and die during rapid fire. Check for duplicate sounds, stuck overlays, script warnings and changes to stock players.
- This is a cosmetic approximation. UT exposes sampled state. Very short or coalesced events can be missed. Turn intent is estimated from planted yaw, ordinary dodges from launch speed, and hit direction from the latest FX record or native hit sequence. Health-only hits use a front flinch. Random choices are local and can differ on replay.
- Exact NodeLook2 space conversion, smoothing, simultaneous action priority and Skaarj twist calibration need comparison with original U2 poses. Autonomous NPC gaze selection and U2's collision-driven partial ragdoll hits are unavailable from the stock pawn signals. The synthesized hit slots and optional gaze target cover those cases approximately.
