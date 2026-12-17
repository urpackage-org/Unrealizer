# Keyboard shortcuts and action search

## Action search (Ctrl+K)

Press **Ctrl+K** anywhere in the viewer (or **Help > Search actions…**). A search box lists every menu command with its shortcut.

![Action search with "wire" typed](img/08-action-search.png)

1. Type part of a name: "wire" finds Lit Wireframe and Wireframe, "map" finds the Map Builder, "undo" finds Undo.
2. Move with **Up** and **Down**.
3. Press **Enter** to run it, or click it.

Commands you've used recently come first. A command that can't run right now (Undo with nothing to undo, 3D Print with nothing open) is greyed out, and hovering it says why. Esc closes the search.

## Shortcuts

### Anywhere

| Keys | Does |
|---|---|
| Ctrl+K | Action search |
| Ctrl+1 | 👁 Viewer workspace |
| Ctrl+2 | 📜 UnrealScript workspace |
| Ctrl+F | Jump to the Content Browser search box |
| Ctrl+P | ⬇ 3D Print the open asset |
| Ctrl+= / Ctrl+- | Make the interface larger / smaller ([UI Scale](viewer.md#ui-scale)) |
| Ctrl+0 | UI Scale back to 100% |
| Ctrl+Q | Quit |
| Esc | Step back one level (close a dialog, leave the texture view, leave Photo Mode, clear a selection or search) |

### Viewport

| Keys / mouse | Does |
|---|---|
| Left drag | Orbit |
| Right or middle drag | Pan |
| Wheel | Zoom |
| F, or double-click | Frame the asset |
| Hold right mouse + W A S D | Fly forward, left, back, right |
| Hold right mouse + Q / E | Fly down / up |

### Character, Weapon and Map Builders

| Keys | Does |
|---|---|
| Ctrl+Z | Undo (100 steps per builder) |
| Ctrl+Shift+Z or Ctrl+Y | Redo |
| Delete | Delete the selected Map Builder item |
| Esc | Deselect the Map Builder item |

While a text box has focus, Ctrl+Z undoes typing in that box instead of the builder change.

### UnrealScript editor

| Keys | Does |
|---|---|
| Ctrl+S | Save the open file |
| F12, or Ctrl+click | Go to the definition of the name under the cursor |
| Middle-click a tab | Close it |
| Esc | Clear the class search |

### Text view

| Keys | Does |
|---|---|
| Ctrl+S | Save |

## Mouse conventions

The whole viewer follows three rules, the same as Unreal Editor:

- **Hover** any row or button to see what it is and what double-clicking it does.
- **Double-click** a row to do its main action: open an asset, play a sound, open a material's texture, focus a Map Builder item, make a builder source the base.
- **Right-click** a row to list every action it has.
