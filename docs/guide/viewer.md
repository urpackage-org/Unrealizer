# The viewer

> **In testing.** This works on the files we've tried, but it hasn't been confirmed perfect. Check the results before you rely on them, and please [report problems](https://github.com/urpackage-org/Unrealizer/issues).

`unrealizer-viewer` is the main window. Its layout follows the Unreal Engine 5 editor, so if you've used UE5 it will feel familiar.

![The viewer with a character open](img/03-character-open.png)

## Opening things

There are four ways to open a file or folder:

- Find it in the **Content Browser** and double-click it.
- Drag a file or folder from your file manager onto the window.
- Type or paste a path into the Content Browser's path bar and press Enter.
- Start the viewer with it: `unrealizer-viewer <file or folder>`.

The viewer opens:

| You open | You get |
|---|---|
| A character or weapon package (`.ukx`, `.u`, `.upk`) | The first mesh inside; expand the package to pick another |
| A static mesh package (`.usx`) | The first static mesh |
| A map (`.unr`, `.ut2`, `.un2`, `.ut3`) | The whole level: geometry, terrain, movers, lights and placed meshes |
| A UE4/UE5 archive (`.pak`, `.utoc`) | A browsable list of the `.uasset` and `.umap` files inside |
| A loose `.uasset` or `.umap` | The mesh or level, with materials and textures |
| A converted `.gltf` or `.glb` | The model, textured |
| A UE1 `_d.3d` vertex mesh | The mesh (it needs the matching `_a.3d` beside it) |
| A texture | The texture view |
| A sound | The sound player |
| A `.uc` script or a folder with `Classes/` | The [UnrealScript editor](unrealscript.md) |
| `.int`, `.ini`, `.upl`, `.t3d`, `.json` | A text view you can edit and save |

## Content Browser

The left panel is a tree: folders, then packages, then the objects inside each package.

![Browsing a UT2004 install](img/02-browse-install.png)

- **Path bar** at the top: the folder the tree starts from. **⬆** goes up one folder.
- **Game installs** lists the Unreal games found in your Steam libraries (including extra libraries and Flatpak Steam) and in retail folders such as `C:\UT2004`.
- Click ▶ to expand a folder or package. Folders and packages are only read when you expand them, so even a full install stays quick.
- Packages from a known game carry a badge such as **UT2004**. Expanded, a package first says its engine and how many of its objects the viewer can show (for example `UE2 · 8 of 33 objects can be opened`).
- Clicking a package opens its first mesh. Expanding it lists its meshes, textures, sounds and classes by name, each with an icon for its type.
- The **search box** filters file names in the folders you've expanded. **Ctrl+F** jumps to it, Esc clears it.

Every row works the same way: hover to see what it is and what a double-click does, double-click to open it, right-click for every action.

![Right-click menu on a mesh](img/04-row-menu.png)

| Right-click on | Actions |
|---|---|
| A mesh inside a package | **Open**, **📷 Open in Photo Mode**, **⬇ 3D Print…**, **🔨 Use in Character Builder**, **🔫 Use in Weapon Builder**, **🗺 Use in Map Builder**, **📋 Copy name**, **📋 Copy full name** (as `Class'Package.Object'`), **📂 Open containing folder** |
| A sound inside a package | **🔊 Open and play**, copy name, copy full name, open folder |
| A script class inside a package | **📜 Open in UnrealScript editor**, copy name, copy full name, open folder |
| A file | **Open**, **📂 Open containing folder**, **📋 Copy path**; `.u` and `.uc` files add **📜 Open in UnrealScript editor** |
| A folder or game install | Expand it, **Browse from here** (make it the top of the tree), **🔄 Refresh**, **📂 Open in file manager**, **📋 Copy path** |

## Viewport

The middle of the window shows the open asset in 3D.

| To | Do this |
|---|---|
| Orbit | Left mouse drag |
| Pan | Right or middle mouse drag |
| Zoom | Mouse wheel |
| Frame the asset | **F**, double-click, or **⛶ Frame** |
| Fly | Hold right mouse and use W A S D, Q (down), E (up) |
| Put the camera back | **⟲ Reset** |

The scene uses Unreal's own space: Z is up and one unit is one Unreal unit (about 2 cm in game scale). The grid uses Unreal's axis colours.

The toolbar above the viewport:

| Control | What it does |
|---|---|
| **Shading** | **Lit** (normal), **Clay (No Texture)** (plain grey, good for judging shape), **Unlit** (textures without lighting), **Wireframe**, **Lit Wireframe**, **World Normals** (surface directions as colours, for spotting flipped faces) |
| **Backdrop** | The background colour: Studio Grey, Light Studio, Warm Neutral, Slate Blue, Dark Charcoal, Unreal Black, or Custom Color |
| **☀ 115%** | How bright the model is lit (drag the number) |
| **⊞ Grid** | Show or hide the floor grid |
| **💀 Skeleton** | Show or hide a character's bones |
| **⛶ Frame** | Fit the asset in view (also **F**) |
| **⟲ Reset** | Return the camera to where it started |
| **⬇ 3D Print** | Open the [3D Print](3d-print.md) window for this asset |

The model lighting preset (Studio Bright, Soft Inspection, Dramatic Rim, Classic UE) is in the **View** menu under **Model Lighting**. The bottom-right corner of the viewport repeats the mouse controls, and the status bar at the very bottom shows how many assets are in the scene and the Unrealizer version.

![Lit Wireframe and the skeleton overlay](img/05-wireframe-skeleton.png)

### Maps

Opening a map loads the whole level. Fly through it with right mouse + W A S D. Textures, meshes and classes that the map imports from other packages are looked up beside the map and in the game's usual folders. If some can't be found, those surfaces come out grey; see [Missing packages](missing-packages.md).

![UT99 DM-Deck16 in the viewport](img/11-map.png)

### Static meshes

![A UT2004 static mesh](img/10-static-mesh.png)

## Details panel

The **☰ Details** tab on the right says what the open asset holds: its source file, mesh type, triangle, vertex and bone counts, materials, skeleton and animations.

Rows in Details work like the Content Browser's: hover says what a row does, double-click runs it, right-click lists every action.

- **Source**: double-click shows the file in the Content Browser. Right-click for **🔍 Show in Content Browser**, **📂 Open containing folder** or **📋 Copy**.
- **Materials**: double-click a slot to open its texture in the texture view. Right-click to open its normal, roughness/metal or glow map too, save the texture as PNG, or copy its name. If a slot has no texture, Details says which package it probably lives in and links to it on Unreal Archive (see [Missing packages](missing-packages.md)).
- **Skeleton (N)**: the bone tree. Right-click a bone to copy its name.
- **Animations**: click a name to play it.
- **Sounds**: double-click a name to play or stop it.
- Any value: right-click to copy it.

### Texture view

![The texture view](img/06-texture-view.png)

Opened from a material, or by double-clicking a texture in the Content Browser. The toolbar above it has:

- **← <model name>** (or Esc): back to the model. Details also has a **Back to** button.
- **Fit**, **100%**, **–** and **+**: zoom.
- **RGBA**, **RGB**, **R**, **G**, **B**, **A**: which colour channels to show. **A** alone shows the transparency mask.
- **Checker**: show a checkerboard behind transparent parts.
- **Mip**: pick a smaller copy of the texture (games store several sizes, called mipmaps). Shown when the texture has more than one.
- **💾 Save PNG**: save the shown size to `Documents/Unrealizer/exports`.

Details lists the texture's size, format and number of mip levels.

![A texture package open in the viewer](img/12-texture-package.png)

### Sound player

Double-click a sound to hear it. **▶ Play** plays it, **💾 Save Audio** writes it to the exports folder. On Linux, playback uses `pw-play` (PipeWire), `ffplay` or `paplay`, whichever is installed.

### Text view

`.int`, `.ini`, `.upl`, `.t3d` and other text files open in a text view. Edit and press **💾 Save (Ctrl+S)**. If you open another file with unsaved edits, the viewer asks whether to **Save & Open**, **Discard & Open** or **Cancel**.

## Animation

Characters with animations get a transport bar under the viewport: an animation picker, play/pause, stop, loop, speed and a frame slider. Click an animation name in Details to play it. The skeleton overlay follows the pose.

![An animation paused mid-way](img/07-animation.png)

## Tabs on the right

| Tab | Page |
|---|---|
| **☰ Details** | This page |
| **🔨 Character Builder** | [Character Builder](character-builder.md) |
| **🔫 Weapon Builder** | [Weapon Builder](weapon-builder.md) |
| **🗺 Map Builder** | [Map Builder](map-builder.md) |
| **📷 Photo** | [Photo Mode](photo-mode.md) |
| **🎬 Movie** | [Movie Mode](../movie.md) |
| **⚙ Port** | [Port to UT2004](../ut2004-porting.md) |

The **Tools** menu opens the same tabs.

## Menu bar

| Menu | Entries |
|---|---|
| **👁 Viewer** / **📜 UnrealScript** | Switch between the asset viewer (Ctrl+1) and the [UnrealScript editor](unrealscript.md) (Ctrl+2) |
| **File** | **⬇ 3D Print…** (Ctrl+P, see [3D printing](3d-print.md)), **Clear viewport** (close the open asset), **Quit** (Ctrl+Q) |
| **Edit** | **🔍 Search assets** (Ctrl+F), **⟲ Undo** and **⟳ Redo** for the builders |
| **Tools** | **☰ Details**, **🔨 Character Builder**, **🔫 Weapon Builder**, **🗺 Map Builder**, **📷 Photo Mode**, **🎬 Movie Mode**, **⚙ Port to UT2004** |
| **View** | **⛶ Frame asset**, **⟲ Reset camera**, every **Shading** mode, every **Backdrop**, model lighting and brightness, **UI Scale**, **Grid**, **Skeleton** |
| **Theme** | Interface colours: Studio Slate (default), Studio Light, Warm Paper, High Contrast, Unreal Dark |
| **UE4/5** | Settings for UE4/UE5 games: engine **Version**, **AES key**, **.usmap** file. See [Games](games.md#ue4-and-ue5-games) |
| **Help** | **Search actions…** (Ctrl+K), **📖 User guide**, **🐞 Report a Problem…**, **📂 Open Logs Folder**, **🔄 Check for Updates**, **Check for updates on startup** |

![The View menu](img/09-view-menu.png)

Can't find a command? Press **Ctrl+K** and type part of its name. See [Shortcuts and action search](shortcuts.md).

## Output Log

The strip at the bottom lists what the viewer did: files loaded, saved and exported, and errors in plain words. When something doesn't work, look here first.

When you save or export something, its line says what to do with the file next, for example how to open a glTF in Blender or how to play an exported map. Double-click the line to open the folder, or right-click it to copy the path.

## Where the viewer saves files

By default into `Documents/Unrealizer/` (on Linux, your XDG documents folder):

| Folder | What goes there |
|---|---|
| `renders` | Photo Mode pictures |
| `mixes` | Character and Weapon Builder exports |
| `maps` | Map Builder exports |
| `prints` | 3D print files |
| `exports` | Textures and sounds you save |

Each save shows the path first, so you can change it.

## UI Scale

**View > UI Scale** makes the whole interface bigger or smaller: text, buttons, panels and dialogs. The 3D view still renders at your screen's full resolution.

- **Auto** (the default) follows your screen. If your system already scales apps, Unrealizer keeps that. If it doesn't (common on Linux, or a 4K monitor left at 100%), Auto picks 125% on a 1440p monitor and 200% on 4K.
- Pick a size from 75% to 300%, or press **Ctrl+=** and **Ctrl+-** to step it. **Ctrl+0** goes back to 100%.
- If the interface is too small or too big to use, start the viewer with a size: `unrealizer-viewer --ui-scale 150` (or `--ui-scale auto`).

## Settings

Theme, backdrop, lighting, brightness, UI Scale and the update check are remembered between runs. **Reset look** in the View menu puts the look back to the defaults.

## Esc

Esc always steps back one level: it closes the 3D Print, Report a Problem and New mod windows, takes the texture view back to its model, leaves Photo Mode for Details, clears the Map Builder selection, and clears a search box. It never closes the program.

## Report a problem

**Help > 🐞 Report a Problem…** (or **Report** at the top right of the Output Log) collects what a bug report needs: the app version, your OS and graphics card, the recent log lines and, if you tick it, a snapshot of the open package's header (no game content). Your user name and local paths are replaced automatically, and nothing is sent until you choose to. Fill in **Game & platform** and **What happened**, read the **Report preview**, then press **Open GitHub Issue** or **Copy for ModDB / Discord**.

![Report a Problem](img/25-report-problem.png)

**Help > 📂 Open Logs Folder** shows the log files: the last 5 sessions are kept, plus `last-crash.txt` after a crash. They live in `%LOCALAPPDATA%\unrealizer\logs` on Windows and `~/.local/state/unrealizer/logs` on Linux.
