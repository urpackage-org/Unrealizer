# Test Package Sources

The full local library is `~/Projects/Unreal` (Unreal Gold, UT99, Unreal II,
UT2004, UT3, plus `extracted/`). `test-assets/` is a **small curated subset**
refreshed by `scripts/sync-test-assets.sh`. Do not copy whole game trees here.

## Asset-type coverage

| Type | Full library (`~/Projects/Unreal`) | In `test-assets/` | Reader status |
|---|---|---|---|
| UE1 texture `.utx` | UT99/Gold `Textures/` | `ue1/Male1Skins.utx`, `AlfaFX.utx` | PNG export works |
| UE1 map/sound/music | `Maps/`, `Sounds/`, `Music/` | `Chizra.unr`, `AmbOutside.uax`, `Chizra1.umx` | parse |
| UE1 code/LodMesh `.u` | UT99 `System/` | `ue1/UPak.u` | LodMesh, not `USkeletalMesh` |
| UE1 vertex `.3d` | — | `Marine_*.3d`, `Naliskel_*.3d` | glTF morphs |
| UE2 texture `.utx` | UT2004 `Textures/` (379) | `ue2/ServerIcons.utx`, `T_CharacterSkins.utx` | PNG export works |
| UE2 static mesh `.usx` | UT2004 `StaticMeshes/` (194) | `ue2/EffectMeshes.usx`, `GeneralStatic.usx` (v126) | glTF/FBX export works |
| UE2 skeletal `.ukx` | UT2004 `Animations/` (47) | `HumanFemaleA.ukx`, `ue2/Cannons.ukx` | Named `MercFemaleA` closure: 39 bones; first export `MercFemaleB` is 31 |
| UE2 player skins `.utx` | UT2004 `Textures/PlayerSkins.utx` (105 MB) | not copied | MercFemaleA slots `MercFemaleABodyA` / `MercFemaleAHeadA`. Demo package uses different names. |
| UE2 sound `.uax` / karma `.ka` | `Sounds/`, `KarmaData/` | `ue2/PlayerFootSteps.uax`, `Human.ka` | all sounds → WAV |
| Ogg Vorbis | — | `audio/sine440.ogg` (generated 0.5 s sine) | decodes to WAV |
| UE3 Texture2D `.upk` | UT3 `CookedPC/Textures/` | `ue3/EnvyEditorResources.upk` (5× Texture2D) | tables parse; payload decode still fails |
| UE3 StaticMesh `.upk` | UT3 `CookedPC/Environments/` | `ue3/UN_SimpleMeshes.upk` | tables parse; mesh reader not started |
| UE3 skeletal/anim `.upk` | UT3 `CookedPC/Characters/` | `CH_Krall_Cine.upk`, `ue3/CH_AnimHuman_Hero.upk` | Krall skeletal seeks past export |
| UE4/5 `.uasset` | `test-assets/ue5/cooked/Clay` (UE5.1 + `.usmap`), `test-assets/ue4/cooked/CodeVein` (4.18 skeletal), `test-assets/ue4/cooked/Bloodstained` (4.22 map), `test-assets/ue4/pak` (repak v1-v11 paks), all from UAssetAPI/repak MIT test sets | real cooked samples | static/skeletal mesh, texture, map placement and pak tests |

Refresh copies: `scripts/sync-test-assets.sh` (override root with `UNREAL_LIBRARY`).

## UE1

- UT99 bonus packs: freely distributed by Epic, available from community mirrors
- Unreal demo: original game demo packages
- Community map/texture packs from unrealtournament.org archives

## UE2

- UT2004 demo: freely distributed, includes sample packages
- UT2004 community bonus packs
- Community content from beyondunreal.com archives

## UE3

- UDK (Unreal Development Kit): freely distributed by Epic, includes sample packages
- UDK Starter Kit content
- UDK marketplace free samples

## UE4

- Starter Content (ships with every UE4 project)
- Lyra Starter Game (free on Epic launcher)
- Free Marketplace assets (monthly giveaways archived by community)
- ContentExamples project

## UE5

- Lyra Starter Game
- City Sample (subset for manageable test size)
- Free Marketplace assets
- Stack-O-Bot sample
- Valley of the Ancient demo (subset)

> **Canon review note (2026-11-29):** ~/Projects/Unreal was removed 2026-10-14; skins come from the live UT2004 install. UE4/5 row is stale: test-assets/ue5/ has two real UE 5.7 editor saves (female_common_Skeleton.uasset, female_common.uasset), and the UE3 Texture2D row is stale: BlueDefense in EnvyEditorResources.upk now decodes (32x32 DXT5, 6 mips).
