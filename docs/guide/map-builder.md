# Map Builder

> **In testing.** This works on the files we've tried, but it hasn't been confirmed perfect. Check the results before you rely on them, and please [report problems](https://github.com/urpackage-org/Unrealizer/issues).

The Map Builder lays out a playable map for **UT99** or **UT2004** without learning UnrealEd first. You carve rooms, add pillars, ramps and stairs, drop in meshes or whole chunks of maps from any game Unrealizer reads, and place player starts, pickups and lights. It exports an UnrealEd `.t3d` file that the game's own editor imports and builds into a real map, plus a glTF scene for Blender or UE5.

![The starter map in the Map Builder](img/20-map-builder.png)

## Two ideas before you start

**Classic Unreal maps start solid.** Imagine the world as an endless block of rock. To make a room, you **carve** (subtract) a box out of it. Pillars, platforms and stairs are then **added** (solid) inside the carved space. Unreal calls these shapes **brushes** and the carving and adding **CSG**.

**Units.** Positions are in Unreal units. A player is about 80 units tall in UT99 and 88 in UT2004; a 256-unit-high room feels like a normal corridor, 512 like a hall.

## Build a map, step by step

### 1. Start

Open the **🗺 Map Builder** tab (or **Tools > 🗺 Map Builder**). It begins with a small **✨ Starter map**: a carved room with a platform, a ramp, player starts, lights and pickups. Press **🗋 Empty** to start from nothing instead.

### 2. Name it

Under **Map**:

- **Name** is the file name. Its prefix picks the game type: `DM-` deathmatch, `CTF-` capture the flag, `DOM-` domination and so on. Keep the prefix.
- **Title** and **Author** show in the game's map list.
- **Game** is UT99 or UT2004.

**📂 Open** and **💾 Save** read and write a `.map.json` project file, so you can come back to it later.

### 3. Add things

Under **Add**:

| Button | Adds |
|---|---|
| **➖ Carve room** | A box carved out of the world. Every playable space starts as one of these |
| **■ Block**, **Pillar**, **Ramp**, **Stairs** | Solid shapes inside a room |
| **🏃 Player start** | Where players spawn. A map needs at least one; deathmatch maps usually have 8 or more |
| **💡 Light** | A light. Without lights the map is pitch black |
| **➕ Pickup** | Pick the item in the drop-down next to it first: health vial, health pack, big keg, small or big armour, shield belt, damage amp, any stock weapon or its ammo |
| **➕ Add <asset> from <package>** | Whatever is selected in the Content Browser: a static mesh, character or decoration from UT99, UT2004, UC2 or UT3, or a whole map. The button shows its name |
| **👁 Show map in viewport** | Go back to the map after previewing another asset |

Right-clicking a mesh in the Content Browser and choosing **🗺 Use in Map Builder** adds it too.

To use a piece of another map: select the map in the Content Browser, press its **➕ Add** button, then **✂ Add a 2048-unit piece of this map**. It crops a 2048-unit box out of the map's centre; move the crop box under **Selected** (**Crop min** / **Crop max**) to take a different part.

![A UT2004 static mesh added and selected](img/21-map-builder-mesh.png)

### 4. Select and arrange

**Items** lists everything in the map.

- Click an item to select it. It turns orange in the viewport.
- Double-click it (or **🔍 Look at it**) to point the camera at it.
- **Duplicate** adds a copy next to it; **✖ Delete** or the Delete key removes it.
- Right-click any item to select, duplicate, move it up or down the list, or delete it.
- Esc deselects.

Under **Selected**, edit the chosen item:

- **Label**: its name in the Items list. **From** shows the package it came from.
- **Location** (X, Y, Z). **Snap to 16-unit grid** is on by default, which keeps brushes lined up so they build cleanly.
- **Rotation °** as Pitch, Yaw and Roll in degrees, and **Scale**.
- Its own settings: brush size and **CSG** (Carve (subtract) or Solid (add)), **Texture** name, player start **Team** (Any, Red, Blue), light **Brightness**, **Radius**, **Hue** and **Saturation**, or the pickup type.

The viewport shows carved rooms from outside, like a doll's house: walls facing away from the camera are hidden so you can see in. Carved brushes are tan, solid ones blue-grey, player starts green (red or blue for team starts), pickups coloured by type.

### 5. Export

Open **Build & export**. It lists anything that would make the map unplayable, such as no carved space, no player start or no lights. Fix those, pick the **Folder**, and press **🗺 Export UT2004 map (.t3d + glTF)** (or UT99). It writes `<Map>/<Map>.t3d`, `<Map>.map.json` and a `gltf/` folder.

![Build & export](img/22-map-builder-export.png)

### 6. Make it playable in the game

The `.t3d` is a list of brushes and actors. The game's own editor turns it into a real map:

1. Open the game's UnrealEd: `System\UnrealEd.exe` in the game folder. (On Linux, run it with Wine or Proton.)
2. **File > Import**, pick the `.t3d`, and choose **Import Everything**.
3. **Build > Build All**. This carves the rooms and lights them. It also builds bot paths from any `PathNode`s in the map (see [Good to know](#good-to-know)).
4. **File > Save As**, save as `<Map>.unr` (UT99) or `<Map>.ut2` (UT2004) in the game's `Maps` folder.
5. Start the game. The map is listed under its game type.

To keep building the map in UnrealEd (bots, zones, sky, doors and lifts), see [Moving to Unreal Editor](unreal-editor.md#taking-a-map-to-unrealed).

Both steps are proven: the starter map imports, builds and plays in UT2004, and imports, builds and loads on a UT99 server.

## Undo and redo

**⟲ Undo** and **⟳ Redo** at the top of the panel and in every right-click menu, or **Ctrl+Z** / **Ctrl+Shift+Z** / **Ctrl+Y**. 100 steps; a drag or a typed name counts as one. While a text box has focus, Ctrl+Z undoes typing in that box.

## How items are written

| Item | UT99 | UT2004 |
|---|---|---|
| Brush | CSG brush, as UnrealEd's own builders make | same |
| Static mesh from a UT2004 package | Semisolid brush (triangles) | `StaticMeshActor` pointing at the original mesh |
| Any other mesh (UT99, UC2, UT3...) | Semisolid brush | Semisolid brush |
| Map piece | A carved box around it plus a semisolid brush | same |
| Player start | `PlayerStart` | same |
| Light | `Light` | same |
| Pickup | `Botpack` class (`MedBox`, `ShockRifle`...) | `XPickups` class; weapons stand on an `xWeaponBase` |

## Good to know

- **Textures.** Brushes take a texture name (for example `Wal2` in UT99). Type it, or click a texture in the Content Browser and press **🖼 Use <name>** under the brush's **Texture**. It must exist in the game, and its package should be open in UnrealEd's Texture Browser before you import. If the game is installed, Unrealizer checks the name against its `Textures` folder and warns when it can't find it, with a **Use <name>** button for a close match. Empty means the editor's default texture. Pieces from the same game keep their textures; pieces from another game get the default texture, because their textures aren't in the target game.
- **No CSG in the preview.** Overlapping brushes show both surfaces until UnrealEd's **Build All** does the real carving.
- **Big pieces are slow.** A mesh or map piece becomes one brush; over about 4,000 triangles, Build All takes a long time. Crop pieces smaller.
- A map piece's carved box shows its walls where the original had sky or windows. Skies, zones and movers aren't copied.
- Bots need path nodes, which the builder doesn't place yet. Add `PathNode`s in UnrealEd before **Build All** if you want bots.
- UT3, UT4 and UE5 get the glTF scene only, not a ready map. UE4/UE5 maps can't be used as pieces yet.
- The Ripper has no UT2004 equivalent and is left out of UT2004 maps.

## From the command line

```
unrealizer build-map --starter DM-MyMap --game ut2004 -o out/   # the starter map
unrealizer build-map my.map.json -o out/                         # your saved project
```

The project file format is in the [Map Builder reference](../map-builder.md#project-file).
