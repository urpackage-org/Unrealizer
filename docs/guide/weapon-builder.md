# Weapon Builder

> **In testing.** This works on the files we've tried, but it hasn't been confirmed perfect. Check the results before you rely on them, and please [report problems](https://github.com/urpackage-org/Unrealizer/issues).

The Weapon Builder combines parts of different weapons (the body of one, the barrel of another, a third one's stock) and lets each fire mode shoot any projectile, with its own speed and damage. Weapons can come from UT99, UT2004, UT3, UT4 and UE5 games. You can save the result as a glTF, share it as a [recipe](recipes.md), or install it into UT2004 or a UE5 project.

## The parts of a weapon

Unrealizer splits every weapon into up to seven parts: **body**, **barrel**, **stock**, **scope**, **grip**, **magazine** and **hands** (first-person meshes often include the player's hands). It finds them from bone names when the weapon has bones named that way, and otherwise by position: the back quarter is the stock, the front 30% the barrel, the low parts the grip and magazine.

The **base** weapon supplies the body, the animations (firing, reloading), the fire-mode defaults and every part you don't replace.

A weapon can be added two ways:

- **As a mesh**: just the 3D model.
- **As a class**: the weapon's UnrealScript class, such as `RocketLauncher`. Unrealizer reads the class's settings to find its mesh, its projectiles and its fire rates. Use this when you want the real fire modes.

## Quickest start: load a preset

1. Open the **🔫 Weapon Builder** tab (or **Tools > 🔫 Weapon Builder**).
2. Open **Presets & Recipes**, pick a preset such as **Eightball Minigun** (UT3 rocket launcher body, UT2004 minigun barrel, UT99 Eightball stock) and press **Load**.

![Eightball Minigun preset built](img/16-weapon-builder.png)

The weapon presets are Eightball Minigun, Flak Leviathan, Plasma Link Hybrid, Stinger Assault Cannon, Tri-Era Shock Hybrid (each UT99 + UT2004 + UT3) and Rocket CAR (UT99 with Unreal Gold's `UPak.u` copied into UT99's `System` folder).

## Build your own, step by step

### 1. Add weapons

Under **Weapons**:

- Click a weapon model in the Content Browser and press **➕ Add model <name>**. If you selected a class, the button reads **➕ Add class <name>**.
- Or select the script package (`.u`) that holds the weapon, type its class (for example `RocketLauncher`) in the **Weapon class, e.g. RocketLauncher** box and press **Add class**.

You can also right-click a mesh in the Content Browser and choose **🔫 Use in Weapon Builder**.

The drop-down next to the add button picks which model of the weapon to use: **1st person** (what you hold), **3rd person** (what other players see you hold) or **Pickup** (lying on the floor).

The radio button marks the base. Double-click a source to make it the base.

### 2. Pick parts

Under **Parts**, choose a source for each part, or **(none)** to drop it (a rifle without a scope, for example).

### 3. Add projectiles and set fire modes

Under **Projectiles**, press **➕ Add model <name> as projectile** for a model selected in the Content Browser, or type a projectile class such as `UPakRocket` and press **Add class**. Each projectile row shows its speed and damage.

![Projectiles and fire modes](img/17-weapon-projectiles.png)

Under **Fire modes**, each fire mode (**primary**, **alt**) has a drop-down: **weapon's own** projectile, or any you added. Tick a setting to override it:

| Setting | Meaning |
|---|---|
| Speed | How fast the projectile flies (Unreal units per second) |
| Damage | Damage per hit |
| Damage radius | Splash radius |
| Lifespan | Seconds before the projectile disappears |
| Fire interval | Seconds between shots |

Weapons that hit instantly (sniper rifles, shock beams) show **instant hit**.

### 4. Build

Press **🔨 Build weapon**. The mix appears with the primary projectile at the muzzle. **Live preview** rebuilds as you change things. Click **⚙** next to a part to nudge it (offset, rotation, scale), the same as in the [Character Builder](character-builder.md#4-nudge-a-part-optional).

### 5. Export

Set **Name** at the top of the panel. Under **Export**, pick the **Folder** and press **💾 Export weapon**. **Result**, above it, shows the final fire modes and notes on anything approximated. It writes:

- `<Name>.gltf` with its `.bin` and textures,
- `projectiles/<id>/` with each projectile's glTF,
- `weapon.json`: which source each part came from, the attachment points (the muzzle and one mount per part, also in the glTF as named nodes) and the fire modes with their final numbers,
- `<Name>.recipe.json` to rebuild or share the mix.

**💾 Save**, **📂 Load** and **📋** under **Presets & Recipes** work as in the Character Builder.

### 6. Install it into a game (optional)

**Install into game** works as in the [Character Builder](character-builder.md#6-install-it-into-a-game-optional).

- **UT2004**: **📥 Install** writes the weapon, fire, alt-fire and pickup classes, the mesh and its animations. **🔨 Compile (ucc make)** builds the package. Give it a name that isn't a stock package. In game, the weapon uses stock projectile and ammo classes with your numbers.
- **UE5 project**: the glTF folder and `weapon.json` go into `Content/Unrealizer/Weapons/<Name>/`.
- UT99, UT3 and UT4 installs aren't possible yet.

## Undo and redo

Same as the Character Builder: **⟲ Undo** / **⟳ Redo** at the top of the panel, **Ctrl+Z**, **Ctrl+Shift+Z** or **Ctrl+Y**, 100 steps.

## Good to know

- A swapped part moves rigidly with the part it replaced. A barrel that spins in the original game won't spin in the mix.
- Seams between parts aren't blended.
- Projectile effects (sounds, trails, explosions) are listed in `weapon.json` by name but not converted.
- `unrealizer weapon-info <package> --class <Class>` shows how a weapon splits into parts before you mix it ([Command line](command-line.md#weapon-info)).

Recipe format and the full rules: [weapon mixer reference](../weapon-mixer.md).
