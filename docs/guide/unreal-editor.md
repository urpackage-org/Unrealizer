# Moving to Unreal Editor

> **In testing.** This works on the files we've tried, but it hasn't been confirmed perfect. Check the results before you rely on them, and please [report problems](https://github.com/urpackage-org/Unrealizer/issues).

Unrealizer is a first step. Once you've looked at a game's files, mixed a character or laid out a map, the next step is the editor the game itself was built with: UnrealEd for UT99, UT2004 and UT3, and the Unreal Editor for UE5. This page shows how to take your work there and which Unrealizer tool matches which editor feature.

## Which editor for which game

| Game | Editor | Where it is |
|---|---|---|
| UT99 / Unreal | UnrealEd 2 | `System\UnrealEd.exe` in the game folder |
| UT2004 | UnrealEd 3 | `System\UnrealEd.exe` in the game folder |
| UT3 | UnrealEd (UE3) | Start the game's exe with `editor`, for example `UT3.exe editor` |
| Your own game | Unreal Editor 5 | The Epic Games Launcher |

UnrealEd is a Windows program. On Linux, run it with Wine or Proton, the same way Unrealizer runs the game's compiler.

## Unrealizer tools and their editor counterparts

| In Unrealizer | In the editor | What changes |
|---|---|---|
| Content Browser | Content Browser (UE5), or the Texture, Mesh, Sound and Actor Class browsers (UnrealEd 2/3) | UnrealEd splits browsing by type, and you open each package in its browser before you use it |
| Viewport (orbit, right mouse + W A S D to fly) | The editor's viewports | The fly controls are the same |
| Details panel | Properties window (F4 in UnrealEd), Details panel (UE5) | In the editor you can change every property, not just look at it |
| Character Builder | Importing a skeletal mesh (ActorX `.psk`/`.psa` in UnrealEd 3, `.gltf` or `.fbx` in UE5) | You set up materials, sockets and the animation set by hand |
| Map Builder | BSP brushes, Add/Subtract, Build All | The editor carves, lights and paths the level; you add movers, zones, sky and bot paths |
| UnrealScript editor | UnrealEd's script editor, or any text editor plus `ucc make` | Same language and compiler; Unrealizer adds templates and plain-language errors |
| Photo Mode | High-resolution screenshots in game, or Movie Render Queue (UE5) | The editor renders the whole level, not one model |

## Taking a model to Unreal Engine 5

1. Save the model as glTF: **💾 Export glTF** in the Character Builder or **💾 Export weapon** in the Weapon Builder, or `unrealizer convert` from the [command line](command-line.md#convert).
2. In Unreal Editor 5, drag the `.gltf` file into the Content Browser, or press **Import** and pick it. UE5's glTF importer brings in the mesh, its skeleton, its animations and its textures. Epic's page [Importing glTF files](https://dev.epicgames.com/documentation/en-us/unreal-engine/importing-gltf-files-into-unreal-engine) covers the import options.
3. Check the size. Unrealizer writes 1 Unreal unit as 1 cm, so a UT2004 player (about 88 units) comes in about 88 cm tall in UE5, where a person is usually about 180 cm. Scale it up in the import options or on the actor if you want real-world size.
4. Check the materials. Unreal's old games used simple materials, so the import gives you basic materials with the textures plugged in. Edit them in UE5's Material Editor for anything fancier.

If you made a mix in the Character Builder, **Install into game** with a UE5 project folder does steps 1 and 2 for you: it puts the glTF in `Content/Unrealizer/Characters/<Name>/`, and the editor imports it when you open the project.

### Keeping every skin weight (FBX)

glTF stores at most 4 bone weights per vertex, so a few vertices on detailed characters lose a little of their skinning. FBX keeps them all.

1. Convert the character to FBX: `unrealizer convert <package> --asset <Name> --to fbx -o <folder>` (see the [command line](command-line.md#convert)). You get `<Name>.fbx` and a `<Name>_Anims` folder with one FBX per animation.
2. Import `<Name>.fbx` into UE5. Turn off **Import Animations** for this file; it holds every animation as a take, and UE5 imports all takes in a file at one frame rate.
3. Import the files in `<Name>_Anims` with **Import Only Animations** on, and pick the character's Skeleton.
4. If `<Name>_Anims` has an `unreal_import_rates.json`, the animations it lists run at an unusual frame rate (35, 45 or 51 fps). Import each with **Custom Bone Animation Sample Rate** set to the number listed, or UE5 plays it at the wrong speed.

## Taking a map to UnrealEd

The [Map Builder](map-builder.md#6-make-it-playable-in-the-game) writes a `.t3d` file, UnrealEd's own text format for brushes and actors.

1. Open UnrealEd for the map's game.
2. Open the texture packages your brushes use in the Texture Browser.
3. **File > Import**, pick the `.t3d`, choose **Import Everything**.
4. **Build > Build All**, then **File > Save As** into the game's `Maps` folder.

From there you're working in the real editor. Things to learn next, all covered on the [Unreal Wiki](https://wiki.beyondunreal.com/): adding **PathNodes** so bots can move around, **zones** and the **sky box**, **movers** (doors and lifts), and **lighting** with ambient light and light radius.

## Taking a character or weapon to UT2004

Press **📥 Install** and then **🔨 Compile (ucc make)** in the Character or Weapon Builder: Unrealizer writes the files and runs the game's compiler for you, so you don't need UnrealEd for this. See [Character Builder](character-builder.md#6-install-it-into-a-game-optional).

For a static mesh from another game (UT3, for example), `unrealizer convert <package> --to ut2004 --asset <name> -o "<UT2004>"` writes the mesh as an ASE file, its textures as TGA, and a script that `ucc make` compiles into a package. Open that package in UnrealEd 3's Static Mesh Browser and place the mesh in a map.

## Taking a mod further

Mods you start in the [UnrealScript editor](unrealscript.md) are plain `.uc` files in the game's folder, in the same layout UnrealEd and `ucc make` use. You can keep editing them in Unrealizer, in UnrealEd, or in any text editor, and compile them with `ucc make` from a terminal.

## Good to know

- The Map Builder can't turn a map saved in UnrealEd back into a Map Builder project. Once the map is in UnrealEd, keep working on it there.
- What you share still follows the [one rule](README.md#one-rule-before-you-start): share your own work and recipes, not the games' content.
