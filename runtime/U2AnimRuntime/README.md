# U2AnimRuntime

Optional UnrealScript animation layers for Unreal II characters ported to UT2004 3369/3374. The runtime needs a generated rules class for each supported mesh. **The four source classes alone register no characters.** The [generator contract and example](SPEC.md) describe the required class names, slots, timings and bone axes.

## Build and enable

1. In a disposable UT2004 build tree, put this directory beside `System`. Add the generated `U2AnimRules_<MeshObjectName>.uc` files to `U2AnimRuntime/Classes`. Keep the baked character packages independent of the runtime.
2. In `System/UT2004.ini`, append `EditPackages=U2AnimRuntime` under `[Editor.EditorEngine]` after XGame. Run `ucc make -nohomedir` from System in a clean build tree. The Linux 3374 command is `./UCC make -nohomedir`. Distribute the resulting matching .u and mutator .ucl with the character assets and .upl files.
3. List the runtime under `[Engine.GameEngine]` on the host and any standalone demo recorder. Include character packages for server distribution as needed. The second entry is optional when the Marine is already installed.

```ini
[Engine.GameEngine]
ServerPackages=U2AnimRuntime
ServerPackages=U2R4MarineBake
```

4. Enable **Unreal II animation runtime** or append `?Mutator=U2AnimRuntime.U2AnimMutator` to the map URL. In an existing mutator list, append the class with a comma. No pawn, controller, game type or UTComp edits are required. A forced stock model remains stock on that viewer.
5. For demo playback, install the matching package versions and character records. The recording must contain the runtime director. The explicit runtime ServerPackages entry was necessary in the standalone recording test even with `bAddToServerPackages=True`.

Without the mutator the character uses its normal baked UT slots. An unregistered mesh, a short-name collision with the wrong object path, or an optional species mismatch never gets a driver.

## Execution model

`U2AnimMutator` spawns one always-relevant `U2AnimDirector` with dirty-only replication, no replicated movement and no custom RPCs or properties. A dedicated server supplies this marker and keeps native pawn animation for game logic. The standalone player, listen host and each simulated client including a demo viewer run the director's timer. Every 0.25 s it checks dynamic pawns, caches successful and failed mesh lookups and attaches one local driver with `RemoteRole=ROLE_None` per eligible pawn. Late joins, respawns and client-specific mesh choices use the same path. The driver uses fixed-size per-frame state. No pawn scans, string construction, dynamic array growth or object creation occur in its Tick.

The driver leaves `bPhysicsAnimUpdate` on. In the exported UT2004 scripts, `Engine.Pawn` reserves 2 through 11 for physics animation. Native `UpdateMovementAnimation` dispatches ground, airborne and swimming updates. `XGame.xPawn` uses channel 0 for full-body state, wall dodges, double jumps and directional hits. Its `StartFiring` and `SetAnimAction` use channel 1. `StopFiring` changes FireState and `AnimEnd(1)` handles the idle transition. Disabling native updates would also change how the pawn handles jumps, landings and movement.

| Channels | Ownership |
|---|---|
| 0, 2–11 | Native base, movement, air and notifications. |
| 1 | Native weapon clock. The driver mutes the weight of handled actions while preserving playback and AnimEnd. |
| 12 | Generated movement cycles or weighted standing idle. |
| 13 | Turn, takeoff, dodge, flip or landing envelope. |
| 14–18 | Synchronized upper copies for Spine1, Spine2, neck and both clavicles. Three mask levels need five physical stages because each AnimBlendParams takes one subtree. Already masked clips use only 14. |
| 19 | Directional Spine1 hit reaction. |

The driver reads channel transitions and restarts, `AnimAction`, physics, velocity, `HitFxTicker` and health. It never calls PlayFiring, PlayWeaponSwitch or AnimEnd, writes AnimAction, or sends action messages. Extra copies disable notifies to avoid duplicate footsteps. Recognized taunts, typing and unmapped upper actions yield ground control. Mods that use these same high stages or override the stock channel conventions need coordination.

The default Armor look chain temporarily disables `bDoTorsoTwist`. Native 3374 `SetTwistLook` uses a root rotation and the same pitch/4 and negative twist/3 components on three direction controllers. This differs from Armor's four targets. The driver clears the old controls, uses local controller rotation or signed replicated ViewPitch, clamps pitch to ±14500 Unreal units and applies U2's forward-velocity correction to a 100 UU view ray. A local integration may assign `U2AnimDriver.HeadTarget` for independent gaze. The optional Skaarj rule turns the pelvis and counter-rotates the torso.

A driver exits on mesh or instance change, death, tear-off, driving, disabled physics animation or leaving walking/falling physics. It restores the prior twist flag and clears its own weights and controllers only on the original mesh instance. UT owns swimming, vehicles, death and ragdolls. No Karma impulse, hitbox, movement or damage code is installed.

## Verification and limits

The source was checked against exported `Engine.Actor`, `Engine.Pawn`, `UnrealGame.UnrealPawn`, `XGame.xPawn`, U2's `AnimationControllerBase` and `U2Pawn`, the Armor and Skaarj GAL, and the local Golem agent analysis. The [bake design](../../docs/superpowers/specs/2026-12-16-golem-agent-bake.md) and [findings](../../docs/findings.md#unreal-ii-golem-agents-runtime-animation-layer-2026-12-16) describe the source data.

- Linux 3374 UCC compiled the package and temporary example subclasses. A commandlet resolved the Marine, Aida and Skaarj test meshes. A headless DM-Rankin Marine probe exercised idle, turn, switch, fire, jump, land, dodge and hit layers. It sampled pitch-driven bone movement, synchronized upper stages, the held dodge frame and restoration on stock mesh change. Death during a burst entered PHYS_KarmaRagdoll and removed the driver. A recorded standalone demo rebound the driver during playback with the runtime in ServerPackages. Stock loading-screen and demo spectator warnings appeared during headless replay.
- Native Windows 3369 compilation, live UTComp, a real dedicated/listen client pair, visual pose comparisons and ragdoll appearance remain unverified. For a multiplayer check, use two viewers with different model choices, join mid-match, record and replay, switch characters, enter a vehicle and die during rapid fire. Check for duplicate sounds, stuck overlays, script warnings and changes to stock players.
- This is a cosmetic approximation. UT exposes sampled state. Very short or coalesced events can be missed. Turn intent is estimated from planted yaw, ordinary dodges from launch speed, and hit direction from the latest FX record or native hit sequence. Health-only hits use a front flinch. Random choices are local and can differ on replay.
- Exact NodeLook2 space conversion, smoothing, simultaneous action priority and Skaarj twist calibration need comparison with original U2 poses. Autonomous NPC gaze selection and U2's collision-driven partial ragdoll hits are unavailable from the stock pawn signals. The synthesized hit slots and optional gaze target cover those cases approximately.
