# Test Package Sources

Where to obtain real game packages for testing, per engine generation.

## In this repo

| Engine | Path | Notes |
|---|---|---|
| UE1 | `test-assets/ue1/Male1Skins.utx`, `UPak.u`, … | P8 skins; PNG round-trip |
| UE2 | `test-assets/T_CharacterSkins.utx`, `Glands.utx` | Present; not the Stage 02 DXT5 audit |
| UE3 | `test-assets/CH_Krall_Cine.upk` | UT3 v512. Parses. No `Texture2D` exports (composites + imported textures). Need a UDK/UT3 texture `.upk` for the DXT5 audit. |
| UE4/5 | `test-assets/ue4/`, `ue5/` | Empty placeholders. Cooked writer round-trips through our reader. |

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
