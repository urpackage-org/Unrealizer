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
