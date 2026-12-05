# Your first 10 minutes

This walkthrough opens a UT2004 character, looks around it, plays an animation and saves it as a glTF you can open in Blender. If you have UT99 or UT3 instead, follow along with the notes for your game; the steps are the same.

## 1. Start the viewer

Start **Unrealizer Viewer** from the Start menu (Windows) or your app menu (Linux). The window has four areas:

![The viewer just after it starts](img/01-first-launch.png)

| Area | Where | What it's for |
|---|---|---|
| Content Browser | left | Your games, folders and the packages inside them |
| Viewport | middle | The 3D view of whatever you open |
| Details and tools | right | Information about the open asset, plus tabs for the builders and Photo Mode |
| Output Log | bottom | Messages: what loaded, what was saved, what went wrong |

Until you open something, the viewport says **Double-click a character, weapon or map in the Content Browser, or drop a game file / .gltf here**. Under **GAME INSTALLS**, the Content Browser lists every Unreal game it found in your Steam libraries and the usual retail folders (such as `C:\UT2004`). If your game isn't there, drag its folder onto the window, or type its path in the path bar at the top of the Content Browser and press Enter. If no game was found at all, the Content Browser says so under **GAME INSTALLS**. The Content Browser starts in your home folder the first time, and in the folder you used last after that.

## 2. Find a character

1. Click the ▶ arrow next to **Unreal Tournament 2004** to expand it.
2. Expand **Animations**. The `.ukx` files in it each hold several characters.
3. Expand **HumanFemaleA.ukx**. It lists the characters inside: `MercFemaleA`, `MercFemaleB`, `NightFemaleA` and others.

![UT2004's HumanFemaleA.ukx expanded in the Content Browser](img/02-browse-install.png)

Hover over any row and a hint tells you what it is and what double-clicking does.

For UT99, the player models are inside the code package `System/Botpack.u`: expand it and look for `Soldier`, `Commando`, `FCommando`, `SGirl` and `Boss` (it holds weapons and pickups too). For UT3, expand `UTGame/CookedPC` and look for packages starting with `CH_`.

## 3. Open it

Double-click **MercFemaleA**. After a moment the character stands in the viewport, and the **☰ Details** tab on the right fills in: the mesh's triangle and bone counts, its materials with their textures, and its animations. The Output Log says `Loaded ...`.

![MercFemaleA open with the Details panel](img/03-character-open.png)

## 4. Look around

| To | Do this |
|---|---|
| Orbit around the model | Hold the left mouse button and drag |
| Pan (slide the view) | Hold the right or middle mouse button and drag |
| Zoom | Scroll the mouse wheel |
| Fit the model in view | Press **F**, or double-click in the viewport |
| Fly like in UnrealEd | Hold the right mouse button and press W A S D (Q and E go down and up) |

The toolbar above the viewport changes how the model is drawn. Click **Shading** and pick **Lit Wireframe** to see its triangles, and click **💀 Skeleton** to show the bones:

![Lit Wireframe with the skeleton overlay](img/05-wireframe-skeleton.png)

Switch back to **Lit** when you're done.

## 5. Play an animation

In Details, open the **Animations** list and click a name such as `RunF`. The character plays it, and a transport bar appears under the viewport with play/pause, stop, loop, speed and a slider to scrub through the frames.

![RunF paused with the transport bar visible](img/07-animation.png)

## 6. Save it for Blender

The viewer shows and mixes models. To save one character as a glTF file, use the command line tool, which was installed alongside the viewer.

1. Right-click **MercFemaleA** in the Content Browser and choose **📋 Copy name**. Right-click **HumanFemaleA.ukx** and choose **📋 Copy path** to get the package's full path.

   ![Right-click menu on a character](img/04-row-menu.png)

2. Open a terminal (Windows: PowerShell; Linux: any terminal) and type, replacing `<UT2004>` with your game folder:

   ```
   unrealizer convert "<UT2004>/Animations/HumanFemaleA.ukx" --asset MercFemaleA --skins "<UT2004>/Textures/PlayerSkins.utx" -o MercFemaleA
   ```

   On a Steam install on Windows, `<UT2004>` is `C:\Program Files (x86)\Steam\steamapps\common\Unreal Tournament 2004`.

3. When it finishes it prints where it wrote the files: a `MercFemaleA` folder holding `MercFemaleA.gltf`, a `.bin` file and a `textures` folder.

`--skins` matters for UT2004: the character's textures live in `PlayerSkins.utx`, a different package. Without it the model comes out untextured.

## 7. Open it in Blender

In Blender: **File > Import > glTF 2.0 (.glb/.gltf)**, pick `MercFemaleA.gltf`. The character comes in with its skeleton, every animation as an action, and textures. Play an action from the Action Editor or the Nonlinear Animation editor.

If you'd rather skip the terminal, the [Blender add-on](blender.md) imports packages straight from Blender's menu.

## What next

- Mix this character with another one: [Character Builder](character-builder.md).
- Take a showcase picture of it: [Photo Mode](photo-mode.md).
- Print it as a figure: [3D printing](3d-print.md).
- Learn every part of the window: [The viewer](viewer.md).
- Ready for the real editor? [Moving to Unreal Editor](unreal-editor.md).
