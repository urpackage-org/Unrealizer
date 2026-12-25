# MCP server for AI assistants (`unrealizer mcp`)

> **In testing.** This works on the files we've tried, but it hasn't been confirmed perfect. Check the results before you rely on them, and please [report problems](https://github.com/urpackage-org/Unrealizer/issues).

Unrealizer ships a built-in Model Context Protocol (**MCP**) server over stdio so Claude Desktop, Claude Code, Cursor, VS Code, Gemini CLI, opencode, Qoder, Jan and other MCP clients can inspect Unreal packages, convert assets, mix characters and weapons, build `.t3d` + glTF maps, prepare 3D prints, and view rendered PNG previews directly.

No extra Python or Node runtime is needed — the server runs inside the single `unrealizer` executable.

---

## A note on AI

AI was used to help build Unrealizer and write the code. I designed what the program does, and I plan to keep maintaining it.

Starting in v0.3.13, you can plug Unrealizer into an AI assistant if you want, or ignore AI completely and just run the 3D viewer and commands yourself. Everything runs locally either way, and you can turn off the live viewer bridge with `--no-bridge`.

---

## Quick start

Test it from any terminal:

```sh
unrealizer mcp --output-dir ./mcp-out
```

Logs go strictly to `stderr` so `stdout` stays clean JSON-RPC 2.0 (`2025-03-26` and `2024-11-05`).

### Client setup

Let Unrealizer generate or safely install your client config (creates a `.bak` backup before editing an existing file):

```sh
unrealizer mcp setup                             # print ready-to-paste configs for all assistants
unrealizer mcp setup --client cursor --write     # or claude-desktop, antigravity, vscode, opencode, jan
```

Or open `Help › AI Assistant Setup…` in `unrealizer-viewer` to copy the config block with one click.

To add it manually in **Claude Desktop** (`claude_desktop_config.json`), **Cursor** (`.cursor/mcp.json`), or **Gemini CLI / Antigravity** (`mcp_config.json`):

```json
{
  "mcpServers": {
    "unrealizer": {
      "command": "unrealizer",
      "args": ["mcp", "--output-dir", "/path/to/unrealizer-mcp-output"]
    }
  }
}
```

**VS Code** (`.vscode/mcp.json`) uses different keys:

```json
{
  "servers": {
    "unrealizer": {
      "type": "stdio",
      "command": "unrealizer",
      "args": ["mcp", "--output-dir", "/path/to/unrealizer-mcp-output"]
    }
  }
}
```

Or register directly in **Claude Code**:

```sh
claude mcp add unrealizer -- unrealizer mcp --output-dir ~/unrealizer-mcp-output
```

### opencode

`unrealizer mcp setup --client opencode --write` adds Unrealizer to `~/.config/opencode/opencode.json`. To do it by hand, add this to that file or to `opencode.json` in your project:

```json
{
  "$schema": "https://opencode.ai/config.json",
  "mcp": {
    "unrealizer": {
      "type": "local",
      "command": ["unrealizer", "mcp", "--output-dir", "/path/to/unrealizer-mcp-output"],
      "enabled": true
    }
  }
}
```

Run `opencode mcp list` to check it shows **connected**.

### Qoder

Qoder keeps its servers in its own settings, so there is no file to write. Open **Settings › MCP › My Servers › + Add**, paste the block below, and click **Save**. A link icon next to Unrealizer means it connected.

```json
{
  "mcpServers": {
    "unrealizer": {
      "command": "unrealizer",
      "args": ["mcp", "--output-dir", "/path/to/unrealizer-mcp-output"]
    }
  }
}
```

`unrealizer mcp setup --client qoder` prints this block with your paths filled in. For Qoder CLI, run `qodercli mcp add -s user unrealizer -- unrealizer mcp --output-dir ~/unrealizer-mcp-output`.

### Jan

Open **Settings › MCP Servers**, click **+**, then the **</>** button (Add server by JSON), and paste:

```json
{
  "unrealizer": {
    "command": "unrealizer",
    "args": ["mcp", "--output-dir", "/path/to/unrealizer-mcp-output"],
    "env": {}
  }
}
```

Then switch Unrealizer on in the list. Or close Jan and run `unrealizer mcp setup --client jan --write`, which adds it, switched on, to `mcp_config.json` in Jan's data folder. If you moved that folder, add `--config <folder>/mcp_config.json`.

Pick a model that can call tools. For a local model, turn on tool calling in its settings. Unrealizer has 35 tools, so small local models may struggle to choose; a larger model does better.

On Windows, if a client can't find `unrealizer`, use the full path to `unrealizer.exe`. `unrealizer mcp setup` fills it in for you.

---

## Safety options

By default, the MCP server is sandboxed against accidental writes into your game installs:

| Flag / env | Default | Effect |
|---|---|---|
| `--output-dir <DIR>` / `UNREALIZER_MCP_OUTPUT_DIR` | `<temp_dir>/unrealizer-mcp` | Directory where renders, exports, mixes, maps, and batch reports are written. Relative `output` paths resolve here. |
| `--allow-write-anywhere` | `false` | Permits passing absolute `output` paths outside `--output-dir`. Without this flag, `..` traversal or external output paths are rejected. |
| `--allow-install` | `false` | Allows `unrealizer_mix` and `unrealizer_port_ut2004` to write or run `ucc make` inside detected game / UE5 project folders (`install`, `overwrite`, `compile`). |
| `--timeout <SECS>` | `120` | Kills any single tool subprocess that runs past this limit. |

When a tool call has no `output`, the server picks a name that is not in use, and the reply shows where the files went.

`--game`, `--ue`, `--usmap` and `--aes-key` given when starting the server are the defaults for tools that take `ue`, `game`, `usmap` and `aes_key`; values in a tool call win.

---

## Tools (35)

### Inspection & Discovery (read-only)

| Tool | Purpose |
|---|---|
| `unrealizer_games` | Detect Steam and local Unreal installs and UE5 projects |
| `unrealizer_support` | List supported games, asset classes, and known quirks |
| `unrealizer_scan` | Identify any package, archive, `.psk`/`.psa`, `.gem`, `.3d`, or folder |
| `unrealizer_info` | Package header metadata (version, licensee, flags, counts) |
| `unrealizer_list` | List all export indices, classes, and names in a package |
| `unrealizer_browse` | Structured package metadata + single-export detail |
| `unrealizer_weapon_info` | Inspect weapon part splits and UnrealScript fire modes |
| `unrealizer_unpack_list` | List files inside `.umod`, `.umd`, `.pak`, or `.utoc/.ucas` |
| `unrealizer_script_outline` | List UnrealScript classes, variables, functions, and states |
| `unrealizer_script_explain` | Translate `ucc make` compiler errors into plain guidance |
| `unrealizer_recipe_check` | Validate shareable `.recipe.json` files or inline `recipe_json` |
| `unrealizer_verify_ut2004` | Mathematically verify a built UT2004 character `.ukx`/`.u` against stock UT2004 |

### Rendering, Conversion, Mixing, Mapping & 3D Printing

| Tool | Purpose |
|---|---|
| `unrealizer_render` | Render a showcase PNG and return an inline `image/png` block for vision models |
| `unrealizer_convert` | Convert assets or maps to `gltf`, `fbx`, `ue45`, or `ut2004` |
| `unrealizer_export_mesh` | Export a UE2 static mesh or cooked UE4/UE5 mesh to glTF or FBX. Pass `package` and `output`, with optional `asset`, `ue`, `game`, `usmap`, and `aes_key`. |
| `unrealizer_port_ut2004` | Port UT99, UC1, UC2, Unreal II, UT3, UE4, or UE5 characters mathematically into UT2004 (`compile` gated by `--allow-install`) |
| `unrealizer_export_texture` | Export texture(s) to PNG/TGA/EXR (returns inline PNG for single exports) |
| `unrealizer_export_sound` | Export audio/music to WAV/OGG/tracker formats |
| `unrealizer_mix` | Build character or weapon mixes (`recipe_path` or inline `recipe_json`, optional `render_preview`) |
| `unrealizer_build_map` | Build UT99/UT2004 `.t3d` + glTF arenas from `starter`, `project_path`, or inline `project_json` |
| `unrealizer_print` | Prepare watertight `.3mf`, `.stl`, or `.obj` 3D prints |
| `unrealizer_batch` | Check or batch-convert an entire game/mod/pak with `batch-report.json` |
| `unrealizer_script_extract` | Extract `.uc` source classes from a `.u` package |
| `unrealizer_unpack` | Extract `.umod`, `.umd`, `.pak`, or `.utoc/.ucas` archives |

### Movies

| Tool | Purpose |
|---|---|
| `unrealizer_movie_import_matinee` | List a map's Matinee cutscenes, or turn them into `.movie.json` shot files |
| `unrealizer_movie_frame` | Render one moment of a shot file and return an inline PNG |
| `unrealizer_movie_render` | Film a shot file to `.mp4`/`.mov`/`.webm`/`.gif` or PNG frames (see [movie.md](movie.md)) |

### Live 3D Viewer Bridge

Control a running `unrealizer-viewer` window interactively (or auto-launch one on first `unrealizer_viewer_open`):

| Tool | Purpose |
|---|---|
| `unrealizer_viewer_status` | Read loaded model, material slots, animation list, camera, render look, and recent logs |
| `unrealizer_viewer_open` | Open a package, export, `.pak`/`.utoc` entry, `.recipe.json` mix, `.gltf`, texture, sound, or script in the live viewer. Accepts per-open `ue`, `usmap`, and `aes_key` overrides. |
| `unrealizer_viewer_camera` | Frame, reset, apply presets (`front`, `back`, `left`, `right`, `top`, `three_quarter`), or set yaw/pitch/distance/FOV |
| `unrealizer_viewer_view` | Change shading (`lit`, `clay`, `unlit`, `wireframe`, `lit_wireframe`, `normals`), backdrop, lighting, exposure, grid, bones, tool tab, or clear |
| `unrealizer_viewer_set_material` | Swap any slot's texture/shader/material from a package, archive, or image file, tune PBR/blend properties, or reset |
| `unrealizer_viewer_animation` | Play, pause, stop, scrub (`time` / `frame`), or adjust speed/looping on skeletal animations |
| `unrealizer_viewer_screenshot` | Capture the live 3D viewport as an inline `image/png` (optionally save inside `--output-dir` with `.png` / `overwrite`) |
| `unrealizer_viewer_export` | Export the active 3D scene from the live viewer to glTF 2.0 (preserving material/texture edits and pose) |

**Bridge security:** `unrealizer-viewer` binds only to `127.0.0.1` on an ephemeral port and writes a per-session 256-bit random token into `<config_dir>/unrealizer/viewer-bridge.json` (`0600` on Unix). Pass `--no-bridge` (or set `UNREALIZER_VIEWER_NO_BRIDGE=1`) when launching `unrealizer-viewer` to disable the bridge, or `--bridge-file <PATH>` / `UNREALIZER_VIEWER_BRIDGE_FILE` to isolate sessions.

---

## Resources & Prompts

**Resources (`resources/read`):**
- `unrealizer://games` — detected installs and character install status (`application/json`)
- `unrealizer://support` — structured game support catalog (`application/json`)
- `unrealizer://recipes/schema` — character & weapon mixer recipe field guide (`text/markdown`)
- `unrealizer://map-builder/schema` — `.map.json` brush/actor/pickup reference (`text/markdown`)
- `unrealizer://viewer/state` — live 3D viewer state snapshot (`application/json`)

**Prompts (`prompts/get`):**
- `kitbash-character`
- `kitbash-weapon`
- `inspect-and-convert`
- `build-arena-map`
- `live-viewer-lookdev`
