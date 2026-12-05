# Missing packages

Packages borrow from each other. A UT2004 character's textures live in `PlayerSkins.utx`; a map uses textures from `Textures/*.utx`, meshes from `StaticMeshes/*.usx` and classes from `System/*.u`. Those borrowed packages are the file's **imports**. When Unrealizer can't find one, the parts that come from it show up grey, untextured or missing.

## Where Unrealizer looks

For every import, in this order:

1. folders you pass with `--search` (command line) or the Blender add-on's search folders,
2. the file's own folder and the game folders next to it (`Textures`, `StaticMeshes`, `System`, `Maps`...),
3. the matching game install on your PC: UT99 for UE1 files, UT2004 for UE2, UT3 for UE3, wherever `unrealizer games` finds them.

So a mod you downloaded to `Downloads/` still finds the stock textures, as long as the game is installed. Set `UNREALIZER_NO_GAME_SEARCH=1` to turn step 3 off.

## Fixing it in the viewer

When a model opens with untextured slots, **Details > Materials** says how many slots have no skin and lists the packages the textures probably live in, each linked to its page on [Unreal Archive](https://unrealarchive.org):

1. Click the package name. Unreal Archive's page lists the maps, mods and skin packs that ship it.
2. Download one of them and take the package out of it (unzip it, or `unrealizer unpack` a `.umod`).
3. Put the package in the game's `Textures` folder, or next to the file you opened.
4. Open the file again.

## Fixing it on the command line

For a map, add the game folder:

```
unrealizer convert "<UT99>/Maps/DM-Deck16][.unr" --search "<UT99>" -o out/Deck16
```

`--search` is repeatable, and a game's root folder finds its subfolders by itself. If textures are still missing, `convert` prints up to five Unreal Archive links for the packages they come from, and writes every link to `map.json`:

```
  Not on this machine? Look on Unreal Archive:
    T_NK_Tech: https://unrealarchive.org/unreal-tournament-2004/packages/t_nk_tech/index.html
```

For a whole mod folder, `batch` writes the same thing to `batch-report.json`: `missing_dependencies` lists packages it couldn't find, and `find_online` gives a link for each.

```
unrealizer batch MyMod/ -o out/ --search "<UT2004>"
```

For UT99, UT2004 and UT3, the link goes to the archive's page for that package name; for other games it's a site search.

## Grey surfaces that aren't missing

Some textures are made by the game while it runs: fire, water, waves and other procedural textures. There is no picture to export, so those surfaces stay grey. `map.json` lists them as unresolved.

Stock `Core` and `Engine` packages showing as missing in a batch of a lone mod folder is normal; they hold code, not textures.
