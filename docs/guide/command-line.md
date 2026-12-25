# Command line

> **In testing.** This works on the files we've tried, but it hasn't been confirmed perfect. Check the results before you rely on them, and please [report problems](https://github.com/urpackage-org/Unrealizer/issues).

`unrealizer` does every conversion from a terminal. Use it to convert a whole game in one go, to script jobs, or for the options the viewer doesn't show.

## Terminal basics for beginners

- **Windows**: open PowerShell (Start menu, type "PowerShell"). **Linux**: open any terminal.
- Paths with spaces need quotes: `"C:\Program Files (x86)\Steam\steamapps\common\Unreal Tournament 2004\Animations\HumanFemaleA.ukx"`.
- Drag a file from your file manager into the terminal window to paste its full path.
- `unrealizer --help` lists the commands; `unrealizer <command> --help` lists a command's options.
- In this page, `<UT2004>` stands for your UT2004 folder, `<UT99>` for UT99's and so on. `-o` (or `--output`) always names where the result goes.

## Start here

```
unrealizer scan <any game file or folder>
```

`scan` (alias `what`) says which game a file or folder comes from, what it holds, and prints the exact command to convert it. Run it whenever you're unsure.

## Commands at a glance

| Command | Does |
|---|---|
| [`scan`](#scan) | Which game, what's inside, how to convert it |
| [`games`](#games) | Lists your Unreal game installs |
| [`support`](#support) | What converts for each game, and per-game notes |
| [`info`](#info) | Package header details |
| [`list`](#list) | Every object in a package |
| [`browse`](#browse) | Summary of a package plus details of one object |
| [`convert`](#convert) | Character, weapon, static mesh or map to glTF; character to FBX; static mesh to UT2004 |
| [`export`](#export) | Character to glTF (older form of `convert`) |
| [`export-mesh`](#export-mesh) | Static mesh to glTF or FBX |
| [`export-mesh3d`](#export-mesh3d) | UE1 `_d.3d` + `_a.3d` vertex mesh to glTF |
| [`export-texture`](#export-texture) | Texture to PNG, TGA or EXR |
| [`export-sound`](#export-sound) | Sounds and music |
| [`pack-sound`](#pack-sound) | WAV/OGG files into a UT99 or UT2004 `.uax` |
| [`batch`](#batch) | Everything in an install or mod folder, with a report |
| [`unpack`](#unpack) | `.umod`, `.ut4mod`, `.umd`, `.pak`, `.utoc` to a folder |
| [`mix`](#mix) | Build a mixed character or weapon from a recipe |
| [`weapon-info`](#weapon-info) | How the Weapon Builder splits a weapon |
| [`recipe`](#recipe) | Check recipes, build a gallery page |
| [`render`](#render) | Showcase picture to PNG |
| [`print`](#print) | 3D-printable STL, 3MF or OBJ |
| [`build-map`](#build-map) | Map project to UnrealEd `.t3d` + glTF |
| [`script`](#script) | Extract UnrealScript source, outline a class, explain a compiler error |
| `movie` | Import Matinee cutscenes, build camera presets/duels, and render video ([guide](../movie.md)) |
| `port-ut2004` | Port UE1-UE5 characters into calibrated UT2004 build sources ([guide](../ut2004-porting.md)) |
| `verify-ut2004` | Audit a built UT2004 character `.ukx`/`.u` package ([guide](../ut2004-porting.md)) |
| `golem-agent` | Inspect Unreal II `.gem` Golem scripts and export GAL source |
| `ragdoll` | Fit a source UT2004 Karma `.ka` ragdoll to a character `.psk` |
| `transfer-weights` | Copy skin weights from one `.psk` onto another mesh ([guide](../weight-transfer.md)) |
| `mcp` | Start the 35-tool MCP server or write AI client config (`mcp setup`) ([guide](../mcp.md)) |

## Options every command accepts

These matter only for UE4 and UE5 games. See [Games](games.md#ue4-and-ue5-games).

| Option | Use |
|---|---|
| `--game <DIR\|PAK>` | Read assets from inside a game's archives: its `Content/Paks` folder, the install folder, or one `.pak`/`.utoc`. Package arguments then become paths inside it (`/Game/...`, `Content/...`, or a unique end of a path) |
| `--aes-key <KEY>` | Key for encrypted `.pak`/`.utoc` archives, hex or base64. Or set `UNREALIZER_AES_KEY` |
| `--ue <X.Y>` | Engine version for cooked files saved without one, such as `4.27` or `5.1`; `ut4` for UT4. Or set `UNREALIZER_UE_VERSION` |
| `--usmap <FILE>` | Property mappings for UE5 (and late UE4) games. Or set `UNREALIZER_USMAP` |
| `--json` | Print machine-readable JSON instead of text. Put it before the command: `unrealizer --json info file.u`. Attach this output to bug reports |
| `-h`, `--help` / `-V`, `--version` | Help / version |

## Looking at files

### scan

```
unrealizer scan <PATH>
```

`PATH` is any game file (`.u`, `.utx`, `.ukx`, `.upk`, `.umod`...) or folder; a whole install works. Prints the game, the contents and the convert commands. If a file can't be read, it says why in plain words (truncated download, a mod installer, a different game's format).

### games

```
unrealizer games [PATHS]...
```

Lists Unreal games found in your Steam libraries, plus any install or UE5 project folders you name, and whether characters and weapons can be installed into each.

### support

```
unrealizer support [GAME] [--markdown]
```

Without `GAME`: a table of every supported game and what converts. With a game id (`unreal`, `ut99`, `ut99ps2`, `ut2003`, `unreal2`, `ut2004`, `uc1`, `uc2`, `ut3`, `udk`, `ut4`, `ue5`): that game's notes and known quirks. `--markdown` prints the [games page](../games.md).

### info

```
unrealizer info <PACKAGE>
```

The package header: engine version, licensee version, compression, counts of names, imports and exports.

### list

```
unrealizer list <PACKAGE>
```

Every object in the package with its class. Use it to find the names other commands take with `--asset`.

### browse

```
unrealizer browse <PACKAGE> [--object <NAME|INDEX>]
```

A structured summary of a package. `--object` shows one export in detail (properties, size, class).

## Converting

### convert

```
unrealizer convert <SOURCE> [--asset <NAME>] [--to gltf|fbx|ut2004|ue45] [-o <OUTPUT>] [options]
```

The main conversion command. With no `--asset`, it picks the asset from the package.

| Option | Meaning |
|---|---|
| `--asset <NAME>` | Which object to convert. Packages often hold several characters; name the one you want |
| `--to gltf` | Default. Characters and weapons become one folder with the mesh, skeleton, animations and textures. Maps become a glTF scene plus `map.json` |
| `--to fbx` | A UE1–UE3 skinned character as binary FBX: mesh, skeleton, bind pose and every skin weight (glTF keeps only 4 per vertex), with its animations as takes. Each animation is also written alone to `<Name>_Anims/<Animation>.fbx`, which is what you import into Unreal Engine 5 (see [Unreal Editor](unreal-editor.md#keeping-every-skin-weight-fbx)) |
| `--to ut2004` | A static mesh (from UT3, for example) as UT2004 sources: ASE mesh, TGA textures and an `#exec` script for `ucc make`. `-o` is the UT2004 folder |
| `--to ue45` | Experimental UE4/UE5-style package. UE doesn't load it as editable source; import the glTF instead |
| `-o <OUTPUT>` | Output folder. Default: a folder named after the asset, in the current folder |
| `--skins <PKG>` | Extra texture packages to find skins in, such as UT2004's `Textures/PlayerSkins.utx`. glTF only |
| `--search <DIR>` | Folder to search for packages a map imports (`Textures/`, `StaticMeshes/`, `System/`...). Repeatable. A game's root folder finds its subfolders by itself |
| `--anim <PKG>` | UE4/UE5 `AnimSequence` package to bake into the character. Repeatable |
| `--report <FILE>` | Also write a JSON report of what was converted, approximated and skipped |

Examples:

```
# A UT2004 character with skins
unrealizer convert "<UT2004>/Animations/HumanFemaleA.ukx" --asset MercFemaleA --skins "<UT2004>/Textures/PlayerSkins.utx" -o out/MercFemaleA

# The same character as FBX for Unreal Engine 5, with every skin weight and its animations
unrealizer convert "<UT2004>/Animations/HumanFemaleA.ukx" --asset MercFemaleA --to fbx -o out/MercFemaleA-fbx

# A UT99 map with its textures and meshes
unrealizer convert "<UT99>/Maps/DM-Deck16][.unr" --search "<UT99>" -o out/Deck16

# A UT3 weapon
unrealizer convert "<UT3>/UTGame/CookedPC/Weapons/WP_LinkGun.upk" -o out/LinkGun

# A UT3 static mesh into UT2004
unrealizer convert SomeMeshes.upk --to ut2004 --asset SM_Crate -o "<UT2004>"

# A UT4 weapon with two animations, from the game's archives
unrealizer convert --game "<UT4>/UnrealTournament/Content/Paks" /Game/Weapons/BioRifle/Bio_Rifle_1p --anim /Game/Weapons/BioRifle/Animations/Idle_BIO -o out/BioRifle
```

### export

```
unrealizer export <PACKAGE> -o <OUTPUT>
```

Character (skeletal mesh, skeleton, animation) to glTF. `convert` does the same with more options.

### export-mesh

```
unrealizer export-mesh <PACKAGE> -o <OUTPUT.gltf|OUTPUT.fbx>
```

A static mesh (UE2 `.usx`, UE4/UE5) to glTF or FBX 7.4. The output's extension picks the format; with none, FBX.

### export-mesh3d

```
unrealizer export-mesh3d <NAME_d.3d> -o <OUTPUT.gltf>
```

A UE1 vertex mesh from its source files, as mod tools write them. The matching `_a.3d` (animation) file must sit beside the `_d.3d`.

### export-texture

```
unrealizer export-texture <PACKAGE> [OBJECT] -o <OUTPUT> [--all] [--mip N]
```

One texture to PNG, TGA or EXR (the output's extension picks it). Without `OBJECT`, the first texture. `--all` writes every texture into the `-o` folder. `--mip N` picks a smaller stored size (0 is full size).

### export-sound

```
unrealizer export-sound <PACKAGE> [OBJECT] -o <OUTPUT> [--all] [--wav]
```

Sounds and music from `.uax`, `.umx`, UT3 packages and UE4/UE5 SoundWaves. Without `OBJECT`, the first one. `--all` writes every sound and track into the `-o` folder. `--wav` decodes to WAV: Ogg with the built-in decoder, tracker music (UT99 `.umx`) with `openmpt123` or `ffmpeg` if installed.

### pack-sound

```
unrealizer pack-sound <FILES>... --to ut99|ut2004 -o <Package.uax> [--group <GROUP>]
```

Packs your own `.wav`/`.ogg` files into a sound package the game loads. Each sound is named after its file; the output's file name is the package name. `--group` puts them in a group (`Package.Group.Name`).

### batch

```
unrealizer batch <DIR> -o <OUTPUT> [--check] [--search <DIR>]... [-j N] [--timeout SECS]
```

Converts every package under a game install, mod folder or single file. The output mirrors the source layout, one folder per package, and `batch-report.json` lists what happened to each.

| Option | Meaning |
|---|---|
| `--check` | Read every file and report what it holds; convert nothing |
| `--search <DIR>` | Extra folders holding packages the converted ones need (repeatable). Point it at the game when converting a mod kept elsewhere |
| `-j, --jobs <N>` | Packages converted at once. Default: one per CPU core |
| `--timeout <SECS>` | Give up on one package after this long. Default 600 |

Each package gets a status: `converted`, `partial`, `failed`, `unreadable`, `nothing-to-convert`, or `readable` (with `--check`). The report also lists `missing_dependencies` and, for each, an Unreal Archive link under `find_online` (see [Missing packages](missing-packages.md)). More: [batch reference](../batch.md).

```
unrealizer batch "<UT2004>" -o ut2004-out
unrealizer batch MyMod/ -o mymod-out --search "<UT2004>"
```

### unpack

```
unrealizer unpack <CONTAINER> -o <OUTPUT> [--list] [--filter <TEXT>]
```

Unpacks a mod installer (`.umod`, `.ut4mod`), a UT99 PS2 `.umd`, or UE4/UE5 archives (one `.pak`/`.utoc`, or a whole `Paks` folder) into a folder. `--list` only lists the files. `--filter` keeps only archive paths containing the text.

## Mixing

### mix

```
unrealizer mix <RECIPE> -o <OUTPUT> [--install <DIR>] [--compile] [--overwrite] [--game-dir <DIR>]...
```

Builds a mixed character or weapon from a [recipe](recipes.md). Writes the glTF, textures and `mix-report.json` (what came from where, seams welded, anything approximated).

| Option | Meaning |
|---|---|
| `--install <DIR>` | Also install into this UT2004 folder or UE5 project |
| `--compile` | For UT2004: register the package and run `ucc make` (needs `wine` on Linux) |
| `--overwrite` | Replace files from an earlier install |
| `--game-dir <DIR>` | Where a game lives, for `ut2004:`-style paths, when it isn't a Steam install. Repeatable |

```
unrealizer mix docs/recipes/examples/night-merc.recipe.json -o out/NightMerc
unrealizer mix my.recipe.json -o out/ --install "<UT2004>" --compile
```

### weapon-info

```
unrealizer weapon-info <PACKAGE> [--asset <MESH> | --class <CLASS>] [--view first-person|third-person|pickup]
```

Shows how the Weapon Builder splits a weapon into parts, where its muzzle is, and its fire modes. `--class` reads a weapon script class (UE1/UE2) to find its mesh and fire modes; `--view` picks which of its meshes.

### recipe

```
unrealizer recipe check [FILES]...
unrealizer recipe gallery <DIR> -o <DIR>/index.html
```

`check` reports anything that would stop someone else from using a recipe. `gallery` writes a static HTML page for every `*.recipe.json` under a folder. See [Recipes](recipes.md).

## Pictures, prints and maps

### render

```
unrealizer render <INPUT> -o <OUTPUT.png> [options]
```

`INPUT` is a package, a `.3d` pair or a converted `.gltf`. Same engine as [Photo Mode](photo-mode.md).

| Option | Meaning |
|---|---|
| `--asset <NAME>` | Object inside the package (default: the first mesh) |
| `--recipe <FILE>` | Start from settings saved by Photo Mode; the options below override it |
| `--save-recipe <FILE>` | Write the final settings, to tweak and re-run |
| `--style <NAME>` | One-click look: `showcase`, `neon`, `sunset`, `noir`, `comic`, `vapor`, `retro` |
| `--width <PX>`, `--height <PX>` | Picture size |
| `--supersample <N>` | Render at N× (1-4) and shrink, for smooth edges |
| `--shot <NAME>` | `front`, `three-quarter`, `side`, `back`, `hero`, `overhead`, `portrait` |
| `--orbit <DEG>` | Extra turn around the subject |
| `--focal <MM>` | Lens: 24 wide, 50 natural, 85 portrait |
| `--anim <NAME>` | Animation to pose from (default: bind pose) |
| `--time <S>` or `--frame <N>` | Where in the animation |
| `--background <COLOUR>` | `"#rrggbb"`, or `"#top,#bottom"` for a gradient |
| `--bg-image <FILE>` | Background picture |
| `--hdri <FILE>` | 360° panorama (`.hdr`, `.exr`, `.png`, `.jpg`) that also lights the subject |
| `--transparent` | Transparent background |
| `--map <FILE>` | Stand the subject in a map at a player start |
| `--spawn <N>` | Which player start |
| `--light <PRESET>` | `editor`, `studio`, `dramatic`, `sunset`, `neon`, `moonlight`, `flat` |
| `--look <NAME>` | `none`, `cinematic`, `noir`, `vintage`, `synthwave`, `toon`, `retro` |
| `--bloom <AMOUNT>` | Glow around bright parts |
| `--outline <PX>`, `--outline-color <COLOUR>` | Silhouette outline (width at 1080p) |
| `--vignette <AMOUNT>` | Darker corners |
| `--no-shadows` | No shadows or ambient occlusion |
| `--title <TEXT>`, `--subtitle <TEXT>` | Text, bottom left |
| `--logo <PNG>` | Logo, top right |

```
unrealizer render HumanFemaleA.ukx --asset MercFemaleB --anim Idle_Rest --frame 10 --style neon --title "Mercenary" -o merc.png
```

### print

```
unrealizer print <INPUT> -o <OUTPUT.3mf|.stl|.obj> [options]
```

`INPUT` is a package, a UE1 `_d.3d`, a mixer recipe or a `.gltf`/`.glb`. Without `-o`, writes `<name>-print.3mf`. See [3D printing](3d-print.md).

| Option | Meaning |
|---|---|
| `--asset <NAME>` | Mesh inside the package |
| `--skins <PKG>...` | Skin packages (found next to the package when omitted) |
| `--search <DIR>` | Folders for a map's packages |
| `--list-anims` | List the poses you can print, then stop |
| `--anim <NAME\|N>` | Animation to pose from; rest pose when omitted |
| `--frame <N>` / `--time <S>` | Where in the animation |
| `--height <MM>` | Model height (default 100) |
| `--longest <MM>` | Longest side instead (weapons, maps) |
| `--scale <1:N\|FACTOR>` | Real-world scale: a 1.8 m character prints 18 cm tall at 1:10 |
| `--base round\|square\|none` | Display base |
| `--base-height <MM>` | Base thickness (default 3) |
| `--base-size <MM>` | Base diameter or side (fits the feet when omitted) |
| `--solid auto\|always\|never` | Rebuild as one watertight solid (default `auto`: only when needed) |
| `--detail <MM>` | Detail of that rebuild; smaller is finer and slower |
| `--thicken <MM>` | Grow every wall (forces a rebuild) |
| `--min-wall <MM>` | Thinnest wall your printer handles (default 0.8; resin about 0.4) |
| `--split none\|pieces\|fit` | Split into separate pieces, or cut to fit `--bed` |
| `--bed <XxYxZ>` | Build volume in mm (default `220x220x250`) |
| `--cut <AXIS=MM>` | Cut plane such as `z=60`. Repeatable |
| `--color texture\|palette\|palette:N\|none` | Full colour, N filament colours, or none |
| `--report <FILE>` | Also save the report as JSON |

### build-map

```
unrealizer build-map <PROJECT.map.json> -o <OUTPUT>
unrealizer build-map --starter <MAP-NAME> -o <OUTPUT> [--game ut99|ut2004]
```

Writes `<Map>.t3d` for UnrealEd, `<Map>.map.json` and a glTF scene from a [Map Builder](map-builder.md) project, or from the starter arena with `--starter DM-MyMap`. The target game comes from the project; `--game ut99` or `--game ut2004` overrides it (UT2004 for the starter). It then prints the steps to make the map playable in UnrealEd.

## UnrealScript

### script

```
unrealizer script extract <PACKAGE.u> -o <DIR>
unrealizer script outline <FILE.uc|PACKAGE.u> [--class <CLASS>]
unrealizer script explain "<compiler error message>"
```

`extract` writes every class's source to `<DIR>/<Package>/Classes/<Class>.uc`, like `ucc batchexport`. `outline` lists a class's variables, functions and states with line numbers. `explain` turns a compiler error into plain words with a fix. See [UnrealScript editor](unrealscript.md).

## Environment variables

| Variable | Effect |
|---|---|
| `UNREALIZER_AES_KEY`, `UNREALIZER_UE_VERSION`, `UNREALIZER_USMAP` | Same as `--aes-key`, `--ue`, `--usmap` |
| `UNREALIZER_NO_GAME_SEARCH=1` | Don't look in your installed games for packages a file imports |
| `WGPU_BACKEND` | Graphics backend for the viewer and `render`: `vulkan`, `gl`, `dx12` |
