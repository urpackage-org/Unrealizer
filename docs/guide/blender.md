# Blender add-on

> **In testing.** This works on the files we've tried, but it hasn't been confirmed perfect. Check the results before you rely on them, and please [report problems](https://github.com/urpackage-org/Unrealizer/issues).

The add-on adds **File > Import > Unreal Package (Unrealizer)** to Blender. Pick a game file and it comes in with its skeleton, every animation as an action, and textures. Behind the scenes it runs the `unrealizer` command on the file and hands the result to Blender's own glTF importer.

It needs Blender 4.2 or newer and the `unrealizer` command from an [Unrealizer install](install.md).

## Install the add-on, step by step

1. Get the add-on folder. It isn't in the release downloads yet, so take it from the source: on the [repository page](https://github.com/urpackage-org/Unrealizer), click **Code > Download ZIP**, unzip it, and find the `blender/unrealizer_import` folder.
2. Zip that folder on its own, so the zip holds `unrealizer_import/` at the top. On Linux or macOS:

   ```sh
   cd blender && zip -r unrealizer_import.zip unrealizer_import
   ```

   On Windows, right-click the `unrealizer_import` folder and choose **Send to > Compressed (zipped) folder**.
3. In Blender: **Edit > Preferences > Get Extensions**, open the menu at the top right (˅), choose **Install from Disk…** and pick the zip.
4. Open the add-on's preferences (**Edit > Preferences > Add-ons > Unrealizer**). The top line says **Using: <path>** when it found the `unrealizer` command. If it shows an error, set **Unrealizer CLI** to the full path of `unrealizer` (Windows: `%LOCALAPPDATA%\Programs\Unrealizer\unrealizer.exe` for a default install; Linux: `~/.local/bin/unrealizer`).
5. Optional: fill **Game folders** with your game install folders, separated by `;`. Maps and meshes then find the texture packages they use.

## Import something

1. **File > Import > Unreal Package (Unrealizer)**.
2. Pick a package. The side panel fills in:
   - **Mesh**: which character or weapon in the package, the package default, or **All meshes** (one collection each).
   - **Skin packages**: for UT2004 characters, the texture package with their skins, such as `<UT2004>/Textures/PlayerSkins.utx`. Without it the mesh comes in untextured.
   - **Search folders**: extra folders for packages a map uses.
   - **Scale**: the converted files are already in metres, so keep 1.
   - **Bone Dir**: how Blender points the bones (passed to the glTF importer).
   - **Pack Images**: store the textures inside the `.blend`, so it doesn't depend on the temporary files.
3. Press **Import Unreal Package**.

Selecting several files imports each into its own collection.

| You pick | You get |
|---|---|
| UT2004 / Unreal II `.ukx`, UT3 `.upk` | A character or weapon with an armature and every animation |
| UT99 / Unreal `.u` | A vertex-animated mesh: shape keys driven by one action per animation |
| UT99 `_d.3d` + `_a.3d` | The same, from the raw mesh files |
| UT2004 `.usx` | A static mesh |
| UT99 `.unr`, UT2004 `.ut2` | The level's geometry and placed meshes |
| UE4/UE5 `.uasset`, `.umap` | Meshes, characters with animations, levels |

## UE4 and UE5 games

The preferences have a **UE4 / UE5 defaults** box, and the import panel has **UE4 / UE5 options** to override them per import:

- **UE4/5 Game (--game)**: the game's install, its `Content/Paks` folder, or one `.pak`/`.utoc`.
- **UE Version (--ue)**, for cooked files without a version: `4.18`, `4.27`, `5.1`, or `ut4`.
- **.usmap (--usmap)**: the game's mappings file.
- **AES Key**: for encrypted archives.
- **UE4/5 Animations**: `AnimSequence` packages (or `/Game/...` paths with a game set) to bake into a character, separated by `;`.

What these mean: [Games](games.md#ue4-and-ue5-games).

## Where the converted files go

The add-on writes each conversion to **Conversion folder** (default: your system's temp folder) and imports from there. Tick **Pack Images** if you want the `.blend` to keep working after the temp folder is cleaned.

## Without the add-on

Any `.gltf` Unrealizer writes opens with Blender's built-in **File > Import > glTF 2.0**. See [Your first 10 minutes](first-steps.md#6-save-it-for-blender).
