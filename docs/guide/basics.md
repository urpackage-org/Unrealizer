# Unreal files explained

Unreal games don't store each model or picture as its own file. Read this page once and the rest of the guide will make sense.

## Packages

A **package** is one file that holds many things at once: textures, models, sounds, animations, code. Think of it as a zip file the game reads directly. `HumanFemaleA.ukx` in UT2004 holds a dozen female characters and their animations. `Botpack.u` in UT99 holds most of the game's code plus the weapon models.

Each thing inside a package is an **object** (also called an asset or export). Every object has a name, like `MercFemaleA`, and a **class**, which says what kind of thing it is: `SkeletalMesh`, `Texture`, `Sound` and so on. Unreal writes the full name of an object as `Class'Package.Object'`, for example `SkeletalMesh'HumanFemaleA.MercFemaleA'`.

The file extension hints at what a package mostly holds, but every extension is the same kind of file inside:

| Extension | Games | Usually holds |
|---|---|---|
| `.u` | all classic games | Code (UnrealScript classes). In UT99, also the player and weapon models |
| `.utx` | UT99, UT2004 | Textures |
| `.ukx` | UT2004, Unreal II | Characters and weapons with skeletons and animations |
| `.usx` | UT2004 | Static meshes (props, walls, trees) |
| `.uax` | UT99, UT2004 | Sounds |
| `.umx` | UT99 | Music |
| `.unr` | Unreal, UT99 | A map |
| `.ut2` | UT2004 | A map |
| `.upk` | UT3 | Anything: characters start with `CH_`, weapons with `WP_` |
| `.ut3` | UT3 | A map |
| `.uasset` / `.umap` | UE4, UE5 | One asset / one map |
| `.pak`, `.utoc` + `.ucas` | UE4, UE5 | Archives holding thousands of `.uasset` files |
| `.umod`, `.ut4mod` | mods | A mod installer; unpack it first ([Command line](command-line.md#unpack)) |

[File types](../wiki/file-types.md) lists every extension.

## Words used in this guide

**Mesh.** A 3D model: a surface made of triangles. Unreal has several kinds:

- **Skeletal mesh**: a model with a skeleton inside, so it can bend. Characters and first-person weapons are skeletal meshes.
- **Static mesh**: a model that never bends. Crates, pillars, trees, statues.
- **Vertex mesh** (LodMesh in UT99): an older kind of animated model that stores every frame of every animation as a full copy of the shape. UT99 characters and weapons are vertex meshes.

**Skeleton and bones.** The invisible frame inside a skeletal mesh. Each bone moves a part of the surface: the forearm bone moves the forearm. Unrealizer can draw the bones on top of the model.

**Animation.** A recorded movement of the bones, such as `RunF` (run forward) or `Idle_Rest`. A character usually has dozens.

**Texture.** A flat picture wrapped around a mesh, like a sticker on a toy. Textures also exist for other jobs: a **normal map** fakes small bumps, a **glow map** (emissive) makes parts light up.

**Material.** The rule that says which textures a part of the mesh uses and how shiny it is. Each **material slot** on a mesh covers a group of triangles, for example slot 0 = body, slot 1 = face.

**Skin.** The textures a character wears. In UT2004, skins live in a separate package (`Textures/PlayerSkins.utx`), which is why a character can open without textures if that package can't be found. See [Missing packages](missing-packages.md).

**Map** (or level). A playable place. Classic Unreal maps are built from **BSP brushes**: boxes and shapes that are either carved out of solid space (the rooms) or added into it (pillars, stairs). Maps also hold **actors**, things placed in the world such as lights, player starts, pickups and static meshes. UT2004 and UT3 maps can also have **terrain**, a height-mapped landscape.

**Import.** A package often uses objects stored in other packages. A UT2004 map, for example, uses textures from `Textures/*.utx` and meshes from `StaticMeshes/*.usx`. Those are its imports. If Unrealizer can't find an imported package, the parts that depend on it come out grey or missing.

**UnrealScript.** The programming language of the classic games. Mods are written in it as `.uc` text files and compiled into a `.u` package by the game's own compiler, **ucc** (UT99, UT2004) or `UT3.com` (UT3).

**glTF.** The file format Unrealizer saves models in (`.gltf` plus a `.bin` and a `textures` folder). Blender, Unreal Engine 5, Godot, Unity (with a plugin) and most 3D tools open it. It keeps skeletons, animations and materials.

**Recipe.** A small `.recipe.json` file that describes a mixed character or weapon by listing which game files and parts it uses. It holds no game content, so you can share it. See [Recipes](recipes.md).

**Engine generations.** Epic made several versions of the Unreal Engine, and each one stores files differently:

| Engine | Games |
|---|---|
| UE1 | Unreal (1998), Unreal Gold, Unreal Tournament (UT99) |
| UE2 | UT2003, UT2004, Unreal II, Unreal Championship 1 and 2 |
| UE3 | Unreal Tournament 3 |
| UE4 | Unreal Tournament (2014 pre-alpha, called UT4 here) and many other games |
| UE5 | Unreal Engine 5 projects and games |

## Where the game files are

Steam installs games under `steamapps/common/<Game name>`:

- Windows: `C:\Program Files (x86)\Steam\steamapps\common\`
- Linux: `~/.local/share/Steam/steamapps/common/` (Flatpak Steam: `~/.var/app/com.valvesoftware.Steam/.local/share/Steam/steamapps/common/`)

Inside a game folder, the content sits in these subfolders:

| Game | Characters | Weapons | Maps | Textures | Sounds / music |
|---|---|---|---|---|---|
| UT99 | `System/*.u` | `System/Botpack.u` | `Maps/*.unr` | `Textures/*.utx` | `Sounds/*.uax`, `Music/*.umx` |
| UT2004 | `Animations/*.ukx` (skins in `Textures/PlayerSkins.utx`) | `Animations/Weapons.ukx` | `Maps/*.ut2` | `Textures/*.utx` | `Sounds/*.uax`, `Music/*.ogg` |
| UT3 | `UTGame/CookedPC/**/CH_*.upk` | `UTGame/CookedPC/**/WP_*.upk` | `UTGame/CookedPC/Maps/*.ut3` | inside `.upk` | inside `.upk` |
| UE4/UE5 games | inside `Content/Paks/*.pak` or `*.utoc` | | | | |
| UE5 project | `Content/**/*.uasset` | | `Content/**/*.umap` | | |

You don't have to remember this. The viewer lists your installs, and `unrealizer scan <any file or folder>` tells you which game a file came from and what's in it.

Next: [Your first 10 minutes](first-steps.md).
