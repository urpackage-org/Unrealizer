# Golem runtime binding, 2026-12-16

Built from the isolated checkout at `4259a7f` plus the runtime integration changes. The [three port commands and headless probe](../../../runtime/U2AnimRuntime/README.md) ran against a private Linux 3374 copy at `/tmp/UT` backed by the worktree. The Unreal II and UT2004 installs were read-only.

| UPL character | Discovered class in U2AnimRuntime | Actions | Idles | Turns | Look nodes |
|---|---|---:|---:|---:|---:|
| MarineMedium | U2AnimRules_MarineMediumMesh | 47 | 6 | 8 | 4 |
| Aida with MercFem | U2AnimRules_AidaMesh | 47 | 3 | 8 | 6 |
| SkaarjLight | U2AnimRules_SkaarjLightMesh | 47 | 5 | 8 | 4 |

- Native UCC reported zero errors and zero warnings for the three character packages, runtime with all subclasses and separate test mutator. Compiled read-back found zero missing clips.
- Standalone DM-Rankin resolved the mutator cache record with both the UCC-exported UCL and the supplied UCL. The test switched the local xPawn using UPL records. For each mesh the director's cached rules matched a live driver, all action, turn and idle clips existed, channel 12 played a weighted idle and the raw `U2_Rifle_Burst` loop reached weight 1. No script warnings appeared in either final run.
- A recursive byte comparison with the pre-change CLI matched all seven ordinary MarineMedium files. The [previous PSA and PSK hashes](2026-12-16-golem-bake.md) still match. The JSON rules for MarineMedium and SkaarjLight also matched. Aida's four Dodge runtime names now select the authored flip instead of a spare held pose.
- The test exercises discovery and playback, without measuring rendered pose parity, client replication or Windows 3369. The stock verification still flags hand placement on all three, seating on Aida and SkaarjLight and gait speed differences. The [mapping notes](../../../runtime/U2AnimRuntime/SPEC.md) explain the approximations, including disabled Skaarj leg twist.

## Review follow-up on Linux 3374

A fresh UCC build of the runtime, all three generated rules classes and CheckBindings reported zero errors and zero warnings. The standalone probe passed on all three characters without script warnings. It checked channels 12–19 and burst release, spawned and removed a second mutator, and directly exercised the deferred landing and pause/resume transitions.

- Exported `Engine.Pawn` lines 317–337 declare reliable `Health` and `HitFxTicker` replication without an owner check. `XGame.xPawn` lines 1164–1233 maintain `FireState` in simulated functions. `XGame.xWeaponAttachment.ThirdPersonEffects` calls them using the replicated flash count.
- `Engine.Pawn` reserves 2–11. The exported `UnrealPawn`, `xPawn` and UTComp v1.8b scripts contain no animation calls targeting 12–19. Linux 3374 `Engine.so` checks the unsigned channel index against 256 in `USkeletalMeshInstance::ValidateAnimChannel` and rejects larger indices. The probe tests playback on the actual stages used by the driver. Live network play and a running UTComp match remain untested.

## Round 6 (2026-12-19)

`Holds` replaces `RifleRun` and `BiggunRun` in `U2AnimRules`. Each row names a weapon idle, a stance and the arm clip U2 plays there. The driver clears the hold for dodges, taunts, typing and native upper-body moves. Older generated rules classes no longer compile and need a re-port.

Linux 3374 UCC built the runtime, three rules classes and probe with zero errors and warnings. The probe passed on all three characters and now checks the hold layer after a burst ends. Walk films logged 260 lines per character with none flagged. MarineMedium and Aida kept both hands on the gun through runs, walks, strafes and turns.

A second review found four driver faults, now fixed:

- A repeated one-shot was lost once the weapon hold had resumed. A wrapped one-shot now counts as another shot; a wrapped loop is still the same burst.
- A held burst kept its old clip when the player crouched or stood up. It now swaps.
- A turn kept playing for the old stance. It now ends on a stance change.
- HeavyArmor received crouched hold rows its source agent doesn't use. The generator skips them.

The probe covers the first three, plus taunts on channel 0 or 1. Reverting each of the three fixes made it fail. The line-up films and the Aida and Skaarj walk films predate these fixes; the probe and a new MarineMedium walk film (260 lines, none flagged) ran on the final driver.
