# Character Builder

> **In testing.** This works on the files we've tried, but it hasn't been confirmed perfect. Check the results before you rely on them, and please [report problems](https://github.com/urpackage-org/Unrealizer/issues).

The Character Builder makes a new character out of parts of others: a head from one, arms from a second, legs from a third. Parts can come from different games, so a UT2004 mercenary can wear a UT3 robot head. The result animates with the base character's skeleton and animations, and you can save it as a glTF, as a shareable [recipe](recipes.md), or install it into UT2004 or a UE5 project.

## How mixing works, in one paragraph

You pick one **base** character. It supplies the skeleton, all the animations, and every body part you don't replace. Then, for each **body region** (Head, Torso, Hips, Left arm, Right arm, Left hand, Right hand, Left leg, Right leg, Left foot, Right foot), you can pick another **source** character to take that part from. Unrealizer finds the matching bones in each character, moves and stretches the borrowed part so it fits the base's body, and welds the seams where the parts meet.

## Quickest start: load a preset

1. Open the **🔨 Character Builder** tab on the right (or **Tools > 🔨 Character Builder**).
2. Open **Presets & Recipes**. Pick a preset, such as **Corrupt Merc** (UT2004 MercMaleA with a UT3 Welding Robot head and arms), and press **Load**. It loads the source characters from your game installs and builds the mix.

![Corrupt Merc preset built](img/14-builder-built.png)

The character presets are Night Merc (UT2004 only), Corrupt Merc, IronGuard Merc, IronGuard Valkyrie, Krall Juggernaut and Skaarj Corrupt Hybrid (each UT2004 + UT3). A preset only loads if you have the games it uses.

## Build your own, step by step

### 1. Add source characters

1. In the Content Browser, click a character, for example `MercMaleA` in UT2004's `Animations/HumanMaleA.ukx`.
2. In the Character Builder, under **Sources**, press **➕ Add MercMaleA** (the button shows the name of whatever you selected).
3. Repeat for each character you want parts from. You can also right-click a mesh in the Content Browser and choose **🔨 Use in Character Builder**, which adds it as a source in one step.

The radio button next to each source marks the **base**. The first one you add becomes the base. Double-click another source (or click its radio button) to make it the base instead. **✖** removes a source.

If a source is missing a core body part (for example the builder can't find its head bone), it shows a warning icon; hover it to see what's missing.

![Two sources added, with the Body parts choices](img/13-builder-sources.png)

### 2. Pick a source for each body part

Under **Body parts**, each region has a drop-down listing every source with how many triangles that part has (for example `NightFemaleA · 320 tris`). Leave it on the base, or pick another source. Picking a source for both arms and both hands, for example, gives the base character the other one's arms.

### 3. Build

Press **🔨 Build character**. The mix appears in the viewport, ready to animate: pick an animation from the transport bar to check that the parts move with the body.

Tick **Live preview** to rebuild automatically about 150 ms after you change a pick or a nudge. The camera stays where it is.

### 4. Nudge a part (optional)

If a borrowed part sits a little off, click the **⚙** next to its region to open the nudge controls: **Offset** (move), **Rotate** and **Scale**. **Reset** puts it back. Nudges are saved in the recipe.

### 5. Save or share it

**Name**, at the top of the panel, is the character's name. Letters and numbers work best, because games use it as a package name.

Under **Export**, **Folder** is where files go (default `Documents/Unrealizer/mixes`), and **💾 Export glTF** writes `<Name>.gltf`, its `.bin`, the textures, and `<Name>.recipe.json`.

Under **Presets & Recipes**:

- **💾 Save** writes a portable `.recipe.json`: it stores game files as `ut2004:Animations/HumanMaleA.ukx` instead of your own folder, so it works on anyone's PC.
- **📂 Load** reads a recipe file.
- **📋** copies the recipe to the clipboard, to paste into a forum post or Discord.

Recipes hold no game content, so you can share them freely. See [Recipes](recipes.md).

### 6. Install it into a game (optional)

Open **Install into game**. It lists the games Unrealizer found, one radio button each; add another game folder or a UE5 project folder by typing its path in **Game or UE5 project folder** and pressing **Add**.

![Install into game, showing the detected UT2004 install](img/15-builder-install.png)

Pick the target. The builder lists every file it would write, each with ✔ (ready) or ⛔ and the reason it can't be written yet, plus the next steps.

**UT2004.** Press **📥 Install**. It writes the model, the animations, a script that imports them, and a player record (`System/<Name>.upl`) so the character shows in the game's character list. Then press **🔨 Compile (ucc make)**. It adds your package to `UT2004.ini` (keeping a backup) and runs the game's own compiler in the background. The Output Log reports the result. On Linux, compiling needs `wine` on your PATH, because the game's compiler is a Windows program. Start UT2004 and pick your character under its name.

**UE5 project.** Press **📥 Install**. The glTF folder goes into `Content/Unrealizer/Characters/<Name>/`; UE5's editor imports it when you open the project.

**Overwrite existing** lets an install replace files from an earlier install of the same name.

UT99, UT3 and UT4 installs aren't possible yet: they need package writers Unrealizer doesn't have. The builder shows ⛔ with the reason.

## Undo and redo

Every change (adding a source, picking a part, a nudge drag) can be undone with **⟲ Undo** at the top of the panel or **Ctrl+Z**, and redone with **⟳ Redo**, **Ctrl+Shift+Z** or **Ctrl+Y**. The builder keeps 100 steps. A whole drag counts as one step.

## Good to know

- Only humanoid characters with skeletons mix well. UT99's vertex-animated characters can't be mixed. Unusual rigs (Krall, Skaarj tails) may need help; see `bone_overrides` in the [character mixer reference](../character-mixer.md).
- Each borrowed part keeps its own textures, so a mix has more material slots than its sources.
- Seams weld only where the source mesh was one connected piece. Some UT2004 characters are built from separate overlapping pieces; those overlap after mixing as they did before.
- A UT2004 install compiles without errors, but mixed characters haven't been tested in a full match yet.
- The command line does the same job with `unrealizer mix` ([Command line](command-line.md#mix)).

For the full recipe format and how the retargeting works, see the [character mixer reference](../character-mixer.md).
