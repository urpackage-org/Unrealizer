# Games and what works

`unrealizer support` prints this table for your version, and `unrealizer support <game id>` prints one game's notes. The full per-game page, with package versions and known quirks, is [docs/games.md](../games.md).

**yes** converts and was checked on real game files, **part** works in part (see the game's notes), **-** not yet.

| Game | id | Characters | Weapons | Maps | Static meshes | Textures | Sounds |
|---|---|---|---|---|---|---|---|
| Unreal (1998) / Unreal Gold | `unreal` | yes | yes | yes | - | yes | yes |
| Unreal Tournament (UT99 / GOTY) | `ut99` | yes | yes | yes | - | yes | yes |
| Unreal Tournament (Dreamcast) | `ut99dc` | yes | yes | part | - | part | yes |
| Unreal Tournament (PlayStation 2) | `ut99ps2` | part | part | yes | - | part | part |
| Unreal Tournament 2003 | `ut2003` | yes | yes | yes | yes | yes | yes |
| Unreal II: The Awakening | `unreal2` | yes | yes | yes | yes | yes | yes |
| Unreal Tournament 2004 | `ut2004` | yes | yes | yes | yes | yes | yes |
| Unreal Championship (Xbox) | `uc1` | yes | part | part | part | yes | - |
| Unreal Championship 2 (Xbox) | `uc2` | yes | part | part | part | yes | - |
| Unreal Tournament 3 | `ut3` | yes | yes | yes | yes | yes | yes |
| Unreal Tournament 3 (PS3) | `ut3-ps3` | yes | yes | yes | yes | yes | yes |
| Unreal Tournament 3 (Xbox 360) | `ut3-xbox360` | yes | yes | yes | yes | yes | yes |
| UDK | `udk` | part | part | - | - | part | - |
| Unreal Tournament (2014-2017 pre-alpha, UE4) | `ut4` | yes | yes | yes | yes | yes | yes |
| Unreal Engine 5 project | `ue5` | part | part | part | yes | yes | part |

UE1 has no static meshes; its decorations are vertex meshes and convert as characters do.

## What you can do per game

| | View, convert, render, print | Mix parts from it | Install a mix into it | Build maps for it | Write and compile mods |
|---|---|---|---|---|---|
| UT99 / Unreal | yes | weapons (characters are vertex-animated and can't be mixed) | - | yes | yes |
| UT2004 | yes | yes | yes | yes | yes |
| Unreal II, UC1, UC2 | yes | yes | - (UC1 and UC2 are Xbox only) | - | - |
| UT3 | yes | yes | - | - | yes |
| UT4, other UE4/UE5 games | yes | yes, as sources | UE5 projects get a glTF folder | - | - |

## Per-game tips

**UT99.** Player and weapon models live in code packages (`System/Botpack.u`, `UnrealShare.u`, `UnrealI.u`). The model carries no textures: the player class names its skin, and Unrealizer follows that to the `Textures` folder, so keep the install's folders intact. Bonus packs ship as `.umod`: `unrealizer unpack` them first.

**UT2004.** Characters are in `Animations/*.ukx`, their skins in `Textures/PlayerSkins.utx`. Pass `--skins` on the command line; the viewer finds it on its own. Mod downloads compressed for servers (`.uz2`) open directly.

**UT3.** Characters are `CH_*.upk` and weapons `WP_*.upk` under `UTGame/CookedPC`. Normal maps and glow are read. Textures whose biggest sizes are stored in shared `.tfc` files come out smaller or are reported. UT3's script source isn't shipped; use Epic's released source for the UnrealScript editor.

**Unreal Championship 2 and console versions.** Extract the files from your own disc first; Unrealizer reads the extracted packages (`.xxx` for UT3 and Gears of War Xbox 360, `.umd` for UT99 PS2). UC2 characters, gibs, effects, and small pickups pick up their default skins automatically when the game's texture folder is present.

**Prototypes and pre-release builds.** Unrealizer also opens early prototype packages, including Unreal 0.98, the Feb 1998 beta (`v35` to `v42`, `v55`), UTX build 763, Unreal II 2000 and E3A, UT2003 build 927, Unreal Warfare, and Gears of War 1, 2, 3, and Judgment Xbox 360 `.xxx` files.

## UE4 and UE5 games

Shipped UE4/UE5 games pack their content into archives: `.pak` files, or `.utoc` + `.ucas` pairs (called IoStore), in `<Game>/Content/Paks/`. Unrealizer reads them directly; you don't need to unpack anything.

### In the viewer

Expand the game's `Content/Paks` folder in the Content Browser, then expand an archive. It lists the `.uasset` and `.umap` entries inside. Click one to open it. Static meshes, skeletal meshes and `.umap` levels (including World Partition cells) open with materials and textures.

If the game needs extra settings, open the **UE4/5** menu:

- **Version**: **Auto** (default), or a preset (`ut4`, `4.18`, `4.22`, `4.27`, `5.1`, `5.4`), or type one in **Custom**.
- **AES key**: for encrypted archives.
- **.usmap**: path to the game's mappings file.

Press **Apply**.

### On the command line

Add `--game <Paks folder>`, then name assets by their path inside the game:

```
unrealizer scan "<Game>/Content/Paks"
unrealizer convert --game "<Game>/Content/Paks" /Game/Characters/SK_Hero -o out/Hero
unrealizer export-texture --game "<Game>/Content/Paks" /Game/Characters/T_Hero_D -o T_Hero_D.png
unrealizer batch "<Game>/Content/Paks" -o out/
unrealizer unpack "<Game>/Content/Paks" -o files/ --filter Characters
```

UT4 is detected automatically.

### The three settings, explained

**AES key.** Many games encrypt their archives. Without the key, Unrealizer can list nothing inside them. Each game has its own 64-character hex key (sometimes written in base64). Unrealizer never guesses or downloads keys; if you have one for a game you own, pass it with `--aes-key` or set `UNREALIZER_AES_KEY`.

**Engine version (`--ue`).** Some cooked files don't record which engine version wrote them. Unrealizer refuses to guess, because a wrong guess silently produces garbage. If `scan` says a file is unversioned, pass the version the game was built with, such as `--ue 4.27`. For UT4 use `ut4`.

**.usmap mappings.** UE5 (and late UE4) games often save object properties without their names or types, to save space. A `.usmap` file holds those names and types for one game build. Community tools such as UE4SS or Dumper-7 create it from the running game. Pass it with `--usmap`.

### What converts

Archives: `.pak` versions 1-11 (with AES, zlib, gzip, Oodle, zstd and LZ4), and IoStore `.utoc`/`.ucas`. Patch paks (`_P`) override the base archives. Then static meshes, skeletal meshes, animations (`--anim`, including ACL-compressed ones), materials and textures, sounds, and `.umap` levels with placed meshes, foliage, landscapes and lights.

Not yet: Nanite-only meshes without a fallback, AES-CTR encrypted IoStore, and some ACL animation layouts. Details: [UE4 and UE5 reference](../ue4-ue5.md).

### UE5 projects

A UE5 project folder (with a `.uproject`) holds editor-saved `.uasset` files, which always read without extra settings. The [Character Builder](character-builder.md) and [Weapon Builder](weapon-builder.md) can install mixes into a project's `Content/Unrealizer/` folder as glTF for the editor to import.
