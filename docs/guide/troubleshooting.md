# Troubleshooting

When something goes wrong, check the **Output Log** at the bottom of the viewer first. It says what failed in plain words. For a bug report, run the failing command with `--json` before the command name (`unrealizer --json info <file>`) and keep the output.

## The viewer window won't open, or goes black

The viewer draws with your graphics card.

1. **Update your graphics driver.** Most start-up problems are old drivers.
2. **If the driver crashes**, the viewer restarts itself once on OpenGL and says so in the Output Log. That's automatic.
3. **Pick the backend yourself** by starting it with `WGPU_BACKEND` set:
   - Linux: `WGPU_BACKEND=gl unrealizer-viewer` (or `vulkan`)
   - Windows PowerShell: `$env:WGPU_BACKEND="dx12"; unrealizer-viewer` (or `gl`, `vulkan`)
4. **Virtual machines and remote desktops** often have no 3D driver. On Linux, Mesa's software renderer works: install `mesa-vulkan-drivers` (Debian/Ubuntu) or `vulkan-swrast` (Arch) and use `WGPU_BACKEND=vulkan`. It's slow but usable.

## Linux: Wayland

The viewer runs natively on Wayland. If the window doesn't appear, has no title bar, or looks blurry with display scaling, run it through XWayland instead:

```sh
env -u WAYLAND_DISPLAY unrealizer-viewer
```

If that fixes it, edit the menu entry (`~/.local/share/applications/unrealizer-viewer.desktop`) and change its `Exec=` line to `Exec=env -u WAYLAND_DISPLAY /home/<you>/.local/bin/unrealizer-viewer %F`.

## Sound doesn't play (Linux)

The viewer plays sounds through `pw-play` (PipeWire), `ffplay` or `paplay`. Install one of them, or use **💾 Save Audio** and play the file in any player.

## "This is not an Unreal package" or "failed to parse"

1. Run `unrealizer scan <file>`. It explains why a file can't be read: an empty or truncated download, a mod installer (`.umod`: run `unrealizer unpack` first), a ZIP or text file with a package extension, or a format from a different game on the same engine.
2. Compare the package version `info` prints with [docs/games.md](../games.md). A version outside the listed ranges usually means a game Unrealizer doesn't support yet.
3. If a mod package fails but stock packages of the same game open, please [report it](#reporting-a-bug).

## "Unversioned" (UE4 / UE5)

The file doesn't record which engine version wrote it. Pass it with `--ue 4.27` (or the game's version), or set it in the viewer's **UE4/5** menu. For UE5 games you may also need a `.usmap`. See [Games](games.md#the-three-settings-explained).

## An archive lists nothing, or says it's encrypted

The `.pak` or `.utoc` is encrypted. You need the game's AES key: `--aes-key <key>`, or the **UE4/5** menu's **AES key** field.

## A character has no textures, or the wrong ones

- **UT2004**: skins are in `Textures/PlayerSkins.utx`. On the command line, pass `--skins "<UT2004>/Textures/PlayerSkins.utx"`. The demo's `DemoPlayerSkins.utx` uses different names and won't match.
- **UT99**: the skin is named by the player class and loaded from `Textures`, so keep the install's folders intact.
- **Several characters in one package**: name the one you want with `--asset`. Without it you get the first, which is often not the one you expect (`HumanFemaleA.ukx` starts with `MercFemaleB`, not `MercFemaleA`).
- A mod's textures in another package: see [Missing packages](missing-packages.md).

## A map has grey surfaces or missing meshes

Add `--search <game folder>`. See [Missing packages](missing-packages.md). Fire, water and other procedural textures stay grey by design.

## The model looks wrong in Blender or UE5

- **Mirrored or inside out**: please report it with the file and asset name. A negative scale on some map meshes is on purpose (mappers mirror meshes that way).
- **Blender shows fewer vertices than Unrealizer's report**: Blender merges split vertices on import. Bones and animations are fine.
- **Joints twisted on a mix whose base is a UE5 skeleton**: a known limit. Use a UT99/UT2004/UT3 character as the base.
- **Too big or too small**: Unreal units are about 2 cm each in game scale. In the Blender add-on, set **Scale** to 0.02 for roughly metres.

## A recipe won't build

- "no ut2004 install was found": pass the game folder with `--game-dir`.
- "recipe format N is newer": update Unrealizer.
- Run `unrealizer recipe check <file>`. It lists every problem at once.

## Compiling fails

- **Linux**: the games' compilers are Windows programs. Install `wine` and make sure `wine` works in a terminal.
- **"Unrecognized type"** and similar: click the error in **Problems**; the Helper explains it. Or `unrealizer script explain "<message>"`.
- A package name that matches a stock package is refused. Pick another name.

## A command line path doesn't work

- Put paths with spaces in quotes.
- On Linux, file names are case-sensitive: `Animations`, not `animations`.
- UE4/UE5 asset paths go with `--game`: `/Game/Characters/SK_Hero`, not a file path.

## Reporting a bug

In the viewer: **Help > 🐞 Report a Problem…**. It gathers the app version, OS, graphics card and recent log lines, removes your user name and local paths, and opens a pre-filled [GitHub issue](https://github.com/urpackage-org/Unrealizer/issues/new). Add which game the file came from (stock, patch or mod) and what you expected. Don't attach game files.

Logs: **Help > 📂 Open Logs Folder** (`%LOCALAPPDATA%\unrealizer\logs` on Windows, `~/.local/state/unrealizer/logs` on Linux). `last-crash.txt` is written after a crash.
