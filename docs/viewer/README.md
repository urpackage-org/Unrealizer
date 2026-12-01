# Unrealizer viewer

`crates/unrealizer-viewer` is a 3D asset viewer with an Unreal Engine 5
editor look: Content Browser on the left, viewport in the middle, Details on
the right, Output Log at the bottom. It uses egui/eframe on wgpu (Vulkan,
Metal, DX12 or GL).

```
cargo run --release -p unrealizer-viewer                       # browse ./test-assets
cargo run --release -p unrealizer-viewer -- <folder>           # browse a game folder
cargo run --release -p unrealizer-viewer -- <package|.gltf>    # open a file
```

![UT2004 character with skeleton](character-skeleton.png)

## What it opens

| Input | Path through the code | Notes |
|---|---|---|
| UE1 package (`.u`, `.unr`) | `ue1::read_character` | Skeletal / LOD meshes |
| UE1 vertex mesh (`*_d.3d`) | `ue1::read_vertex_mesh` | Needs the `*_a.3d` sibling |
| UE2 / UC2 character (`.ukx`) | `load_ue2_closure` | Pick any SkeletalMesh export by name; skins resolve from the package and from imported `.utx` files in the same folder or `../Textures` |
| UE2 static mesh (`.usx`) | `ue2::read_static_mesh` | First StaticMesh in the package |
| UE3 package (`.upk`) | `ue3::read_character` | Skeletal meshes |
| Converted glTF (`.gltf`/`.glb`) | `gltf` crate | Textured; mapped back to Unreal space |

## Content Browser tree

The left panel is a collapsible tree, like the sources panel of the UE5
Content Browser: folders → packages → the meshes inside each package.

![Content Browser tree](content-tree.png)

- The top root is the folder from the path bar (⬆ goes up a level).
- **Game installs** lists Unreal games found in the usual Steam libraries
  (Linux, Flatpak, macOS, Windows) and retail folders such as `C:\UT2004`.
- Folders and packages are read the first time you expand them, so a full
  install stays fast. Clicking a package opens its first mesh. Expanding it
  (▶) lists its SkeletalMesh / StaticMesh / LodMesh exports by name.
- Right-click a folder or install for **Browse from here**. The search box
  filters file names in expanded folders.
- Drop a file or folder on the window to open it.

Not yet: UE4/UE5 meshes and maps (the core has no reader for them yet), BSP
map geometry, animation playback. A package that the core cannot read shows
the reader's error in the Output Log.

## Viewport

LMB orbit, RMB/MMB pan, wheel zoom, F or double-click to frame. View modes:
Lit, Unlit, Wireframe, Lit Wireframe, World Normals. Toggles: grid (Unreal
axis colours, fades with distance), skeleton overlay.

The scene is Unreal space (Z-up, cm, left-handed). The camera mirrors Y so
assets look the way they do in UnrealEd.

![Textured glTF](textured-gltf.png) ![Weapon in Lit Wireframe](weapon-wireframe.png)

## Embedding (character mixer and other tools)

The crate is a library first. The pieces work on their own:

- `scene::{Scene, ViewMesh}`: plain mesh data in Unreal space. `Scene::add`
  takes a mesh plus a transform, so a tool can place several parts.
- `viewport::Viewport`: the 3D widget. Call `toolbar(ui, &scene)` and
  `ui(ui, frame, &scene)` from any eframe app. Set `keep_camera = true` when
  the tool moves parts and should not re-frame on every edit.
- `loaders::load(path, object)`: file → `ViewMesh` through the core readers.
- `browser::ContentTree`: the folder/package tree on its own.
- `theme::apply(ctx)`: the editor theme, plus `panel_header` and `badge`.

```rust
let mut scene = unrealizer_viewer::Scene::default();
let head = unrealizer_viewer::loaders::load(head_pkg, Some(&head_entry))?;
scene.add(head, glam::Mat4::IDENTITY);
viewport.ui(ui, frame, &scene);
```

## UnrealScript workspace

**📜 UnrealScript** in the menu bar switches to the script editor and helper:
class browser, highlighting, go-to-definition, mod templates and compiling with
the game's `ucc`. See [../unrealscript.md](../unrealscript.md).

## Tests

`cargo test -p unrealizer-viewer` covers scene bounds and normals, legacy
bind poses, camera framing and handedness, grid spacing, mip chains, and
real-sample loads (UE1 vertex mesh, UE2 static mesh, glTF round trip),
and the tree's folder filtering, reveal and game-install detection.
