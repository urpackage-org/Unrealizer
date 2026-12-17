# 3D printing

> **In testing.** This works on the files we've tried, but it hasn't been confirmed perfect. Check the results before you rely on them, and please [report problems](https://github.com/urpackage-org/Unrealizer/issues).

Unrealizer turns a character, weapon, static mesh, map or mixed character into a file your slicer (Bambu Studio, PrusaSlicer, Cura, Chitubox and others) can print. It poses the model, scales it to millimetres, repairs holes, adds a base if you want one, checks that walls aren't too thin for your printer, and can split the model so each part fits your build plate.

Formats:

- **3MF** (recommended): colour, all parts in one file.
- **STL**: shape only, works with every slicer. Several parts give one file each.
- **OBJ**: with an `.mtl` and PNG textures. Use it for multi-colour (AMS/MMU) printing in Bambu Studio.

## Print a character, step by step

1. Open the character in the viewer.
2. Press **Ctrl+P**, or choose **File > ⬇ 3D Print…**, or right-click the mesh in the Content Browser and choose **⬇ 3D Print…**. The **3D Print** window opens.

![The 3D Print window](img/19-3d-print.png)

3. **Pose.** Choose **Rest pose**, or pick an animation and drag the frame slider to the pose you want. A character in a running or aiming pose usually looks better on a shelf than the stiff rest pose.
4. **Size.** Pick a preset: **Tabletop miniature · 32 mm**, **Action figure · 100 mm**, **Display statue · 200 mm**, or **Custom**, and fine-tune the height with the slider (**mm tall**). Then set **Printer:** to **Filament (FDM)** or **Resin**. That sets the thinnest wall the check accepts: 0.8 mm for filament, 0.4 mm for resin.
5. **Make it printable.** **Base:** None, Round or Square. A base helps a figure stand and gives it a solid footprint. The drop-down below picks the repair: **Repair automatically (recommended)** fixes holes and merges overlapping pieces only when needed, **Always rebuild as one solid** forces it, and **Keep original surface** skips it. **Advanced** has the detail of the rebuild and an option to thicken every wall.
6. **Split into parts.** **One piece**; **Separate pieces** (one part per separate piece of the model); **Fit my printer** (then pick your printer: Bambu Lab / Prusa MK4, Ender 3 class, Resin (Saturn class) or Custom, and it cuts the model so each part fits); or **Cut at height** (a cut at a set number of mm from the bottom). Cut faces are closed, so each part is solid. Glue them after printing.
7. **Colour and file.** **Full colour** (from the game textures), **Filament colours** (pick how many AMS / MMU slots, and it reduces the textures to that many colours), or **None**. Then pick the format, such as **3MF (colour, all parts in one file)**, STL or OBJ, and where to save (default `Documents/Unrealizer/prints`).
8. Press **👁 Preview** to see the printable model in the viewport. Walls too thin for your printer are painted **red**. The window says **✔ Watertight and manifold** when the model is a clean, closed solid.
9. Press **💾 Export** to write the file. **↩ Back to asset** returns the viewport to the original model.

## What the repair does

Game models are built to look right on screen, not to be printed. They have open holes (the inside of a sleeve), overlapping pieces (armour plates over a body), and parts thinner than a printer can make. Unrealizer:

1. poses the model at the frame you chose,
2. scales it to millimetres and stands it on the build plate,
3. welds seams, removes broken and doubled faces, turns every face outward and closes every hole,
4. adds the base, sinking the model 0.6 mm into it so they fuse,
5. when needed, rebuilds the whole model as one watertight solid (this merges overlapping pieces and can grow it by up to 0.25 mm), then recolours it from the textures,
6. measures every wall and reports anything thinner than your minimum,
7. splits it into parts if you asked.

## From the command line

```
unrealizer print <package> --asset <Mesh> --height 120 --base round -o figure.3mf
```

Examples:

```
# A 120 mm MercFemaleB in an aiming pose on a round base
unrealizer print HumanFemaleA.ukx --asset MercFemaleB --skins PlayerSkins.utx --anim Rifle_Aimed --frame 0 --height 120 --base round -o merc.3mf

# A 32 mm resin miniature for a 4-colour AMS
unrealizer print HumanFemaleA.ukx --height 32 --min-wall 0.4 --base round --color palette:4 -o mini.3mf

# A weapon 200 mm long, cut to fit an Ender 3, one STL per part
unrealizer print WP_LinkGun.upk --longest 200 --split fit --bed 220x220x250 -o link.stl

# A mixed character straight from its recipe
unrealizer print my-character.recipe.json --base square -o mixed.3mf
```

`--list-anims` lists the poses you can print. Every option is in [Command line](command-line.md#print).

## Good to know

- A map prints as its world surface, not as a hollow diorama with walls and the roof taken off.
- Cut parts have no alignment pegs.
- FDM slicers differ in which 3MF colour data they read. For an AMS or MMU, try OBJ with `--color palette:N` if 3MF colours don't come through.

More detail: [3D printing reference](../3d-printing.md).
