// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! MCP tool schemas, dispatch, and content formatting across Unrealizer CLI capabilities.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use super::runner::{
    encode_png_content, next_seq, resolve_output_path, run_unrealizer, write_temp_json, RunOutput,
    UeGlobalOpts,
};
use super::viewer_tools::strict_opt_bool;
use super::McpConfig;

#[derive(Debug)]
pub enum ToolDispatchError {
    UnknownTool(String),
    InvalidParams(String),
}

pub(super) fn ro_annotations() -> Value {
    json!({
        "readOnlyHint": true,
        "destructiveHint": false,
        "idempotentHint": true,
        "openWorldHint": false
    })
}

pub(super) fn write_annotations(idempotent: bool) -> Value {
    json!({
        "readOnlyHint": false,
        "destructiveHint": false,
        "idempotentHint": idempotent,
        "openWorldHint": false
    })
}

fn ue_props() -> Value {
    json!({
        "ue": { "type": "string", "description": "UE4/UE5 engine version override for versionless cooked packages (e.g. 'ut4', '4.8', '4.27', '5.1')." },
        "game": { "type": "string", "description": "Path to UE4/UE5 Content/Paks folder, game install, or single .pak/.utoc." },
        "usmap": { "type": "string", "description": "Path to .usmap mappings file for unversioned UE4/UE5 packages." },
        "aes_key": { "type": "string", "description": "AES-256 hex or base64 key for encrypted .pak/.utoc archives." }
    })
}

fn merge_ue_props(mut obj: serde_json::Map<String, Value>) -> Value {
    if let Value::Object(ue) = ue_props() {
        for (k, v) in ue {
            obj.insert(k, v);
        }
    }
    Value::Object(obj)
}

pub(super) fn tool_def(
    name: &str,
    description: &str,
    properties: Value,
    required: &[&str],
    annotations: Value,
) -> Value {
    json!({
        "name": name,
        "description": description,
        "inputSchema": {
            "type": "object",
            "properties": properties,
            "required": required,
            "additionalProperties": false
        },
        "annotations": annotations
    })
}

pub fn list_tools() -> Value {
    let mut tools = vec![
        tool_def(
            "unrealizer_games",
            "Detect Unreal Engine game installs and UE5 projects on this machine and report character install readiness.",
            json!({
                "paths": { "type": "array", "items": { "type": "string" }, "description": "Optional extra install or UE5 project folders to inspect." }
            }),
            &[],
            ro_annotations(),
        ),
        tool_def(
            "unrealizer_support",
            "List supported Unreal Engine games, asset classes, and per-game quirks.",
            json!({
                "game": { "type": "string", "description": "Optional game id (unreal, ut99, ut99ps2, ut2003, unreal2, ut2004, uc1, uc2, ut3, udk, ut4, ue5)." },
                "format": { "type": "string", "enum": ["json", "markdown"], "description": "Output format (default json)." }
            }),
            &[],
            ro_annotations(),
        ),
        tool_def(
            "unrealizer_scan",
            "Scan any Unreal package, archive (.pak/.utoc/.umod/.umd), .psk/.psa, .gem, .3d, or game folder to identify game, assets, and suggested commands.",
            merge_ue_props(serde_json::Map::from_iter([(
                "path".into(),
                json!({ "type": "string", "description": "Path to file, archive, or folder." }),
            )])),
            &["path"],
            ro_annotations(),
        ),
        tool_def(
            "unrealizer_info",
            "Inspect package header metadata (tag, engine generation, package/licensee versions, counts, compression).",
            merge_ue_props(serde_json::Map::from_iter([(
                "package".into(),
                json!({ "type": "string", "description": "Path to package file (or in-archive path with `game`)." }),
            )])),
            &["package"],
            ro_annotations(),
        ),
        tool_def(
            "unrealizer_list",
            "List every export index, class name, and object name inside a package.",
            merge_ue_props(serde_json::Map::from_iter([(
                "package".into(),
                json!({ "type": "string", "description": "Path to package file (or in-archive path with `game`)." }),
            )])),
            &["package"],
            ro_annotations(),
        ),
        tool_def(
            "unrealizer_browse",
            "Browse structured package metadata and optional per-export details (properties, materials, dimensions, bones).",
            merge_ue_props(serde_json::Map::from_iter([
                ("package".into(), json!({ "type": "string", "description": "Path to package file (or in-archive path with `game`)." })),
                ("object".into(), json!({ "type": "string", "description": "Optional export name or numeric index to inspect in detail." })),
            ])),
            &["package"],
            ro_annotations(),
        ),
        tool_def(
            "unrealizer_weapon_info",
            "Inspect how Unrealizer splits a weapon mesh/class into body/barrel/stock/scope/grip/magazine/hands parts and fire modes.",
            merge_ue_props(serde_json::Map::from_iter([
                ("package".into(), json!({ "type": "string", "description": "Path to package containing the weapon mesh or UnrealScript class." })),
                ("asset".into(), json!({ "type": "string", "description": "Optional weapon mesh export name." })),
                ("class".into(), json!({ "type": "string", "description": "Optional UE1/UE2 weapon script class name." })),
                ("view".into(), json!({ "type": "string", "enum": ["first-person", "third-person", "pickup"], "description": "Mesh view to inspect (default first-person)." })),
            ])),
            &["package"],
            ro_annotations(),
        ),
        tool_def(
            "unrealizer_unpack_list",
            "List internal files inside a .umod, .ut4mod, .umd, .pak, or .utoc/.ucas archive without extracting them.",
            merge_ue_props(serde_json::Map::from_iter([
                ("container".into(), json!({ "type": "string", "description": "Path to .umod/.umd/.pak/.utoc file or Paks directory." })),
                ("filter".into(), json!({ "type": "string", "description": "Optional substring filter for .pak/.utoc entries." })),
            ])),
            &["container"],
            ro_annotations(),
        ),
        tool_def(
            "unrealizer_script_outline",
            "List UnrealScript classes, parent classes, variables, functions, and states with line numbers from a .u package or .uc file.",
            json!({
                "path": { "type": "string", "description": "Path to a .u package or .uc source file." },
                "class": { "type": "string", "description": "Optional class name filter when reading a .u package." }
            }),
            &["path"],
            ro_annotations(),
        ),
        tool_def(
            "unrealizer_script_explain",
            "Translate an UnrealScript compiler (`ucc make`) error message into plain guidance.",
            json!({
                "message": { "type": "string", "description": "Raw UnrealScript / ucc make compiler error text." }
            }),
            &["message"],
            ro_annotations(),
        ),
        tool_def(
            "unrealizer_render",
            "Render a 3D showcase PNG of any package mesh, .3d pair, .gem, .psk, or converted .gltf and return it as an inline PNG image for visual inspection.",
            merge_ue_props(serde_json::Map::from_iter([
                ("input".into(), json!({ "type": "string", "description": "Path to package, .3d, .gem, .psk, or .gltf (or in-archive path with `game`)." })),
                ("output".into(), json!({ "type": "string", "description": "Optional PNG path (relative paths stay inside MCP `--output-dir`)." })),
                ("asset".into(), json!({ "type": "string", "description": "Optional mesh object name inside package." })),
                ("recipe_path".into(), json!({ "type": "string", "description": "Optional path to a viewer Photo Mode recipe JSON." })),
                ("recipe_json".into(), json!({ "type": "object", "description": "Optional inline viewer Photo Mode settings JSON." })),
                ("style".into(), json!({ "type": "string", "enum": ["showcase", "cinematic", "neon", "sunset", "noir", "comic", "vapor", "retro"] })),
                ("shot".into(), json!({ "type": "string", "enum": ["front", "three-quarter", "side", "back", "hero", "overhead", "portrait"] })),
                ("width".into(), json!({ "type": "integer", "minimum": 64, "maximum": 4096 })),
                ("height".into(), json!({ "type": "integer", "minimum": 64, "maximum": 4096 })),
                ("supersample".into(), json!({ "type": "integer", "minimum": 1, "maximum": 4 })),
                ("orbit".into(), json!({ "type": "number" })),
                ("focal".into(), json!({ "type": "number" })),
                ("fstop".into(), json!({ "type": "number", "minimum": 1.4, "maximum": 16.0 })),
                ("no_dof".into(), json!({ "type": "boolean" })),
                ("anim".into(), json!({ "type": "string" })),
                ("frame".into(), json!({ "type": "integer", "minimum": 0 })),
                ("time".into(), json!({ "type": "number", "minimum": 0 })),
                ("background".into(), json!({ "type": "string", "description": "Hex color `#rrggbb` or gradient `#top,#bottom`." })),
                ("light".into(), json!({ "type": "string", "enum": ["editor", "studio", "cinematic-studio", "dramatic", "sunset", "neon", "moonlight", "flat"] })),
                ("look".into(), json!({ "type": "string", "enum": ["none", "cinematic", "noir", "vintage", "synthwave", "toon", "retro"] })),
                ("tonemap".into(), json!({ "type": "string", "enum": ["agx", "agx-high", "aces"] })),
                ("bloom_threshold".into(), json!({ "type": "number", "minimum": 0.1, "maximum": 5.0 })),
                ("cinematic_materials".into(), json!({ "type": "boolean" })),
                ("transparent".into(), json!({ "type": "boolean" })),
                ("title".into(), json!({ "type": "string" })),
                ("subtitle".into(), json!({ "type": "string" })),
                ("include_image".into(), json!({ "type": "boolean", "description": "Return inline base64 PNG content block (default true)." })),
            ])),
            &["input"],
            write_annotations(false),
        ),
        tool_def(
            "unrealizer_movie_import_matinee",
            "List a UT2004/UC2/Unreal II map's Matinee cutscenes, or turn them into shot files (`.movie.json`) that `unrealizer_movie_render` can film. Omit `output` to only list the scenes.",
            json!({
                "map": { "type": "string", "description": "Map file (.ut2, .un2, ...)." },
                "output": { "type": "string", "description": "Folder or `.movie.json` path for the shot files. Omit to list scenes only." },
                "scene": { "type": "string", "description": "Scene tag or name (default: every scene that moves the camera)." },
                "orientation": { "type": "string", "enum": ["interpolate", "face-path", "none"], "description": "Camera aim for actions without an orientation sub action (default interpolate)." }
            }),
            &["map"],
            write_annotations(true),
        ),
        tool_def(
            "unrealizer_movie_frame",
            "Render one moment of a shot file (`.movie.json`) to a PNG and return it inline: the quick check before filming a whole video.",
            json!({
                "movie": { "type": "string", "description": "Path to a .movie.json shot file." },
                "movie_json": { "type": "object", "description": "Inline shot file (docs/movie.md). Use absolute asset paths." },
                "time": { "type": "number", "minimum": 0, "description": "Seconds into the movie (default 0)." },
                "width": { "type": "integer", "minimum": 64, "maximum": 4096 },
                "height": { "type": "integer", "minimum": 64, "maximum": 4096 },
                "output": { "type": "string", "description": "Optional PNG path (relative paths stay inside MCP `--output-dir`)." },
                "include_image": { "type": "boolean", "description": "Return inline base64 PNG content block (default true)." }
            }),
            &[],
            write_annotations(false),
        ),
        tool_def(
            "unrealizer_movie_render",
            "Film a shot file (`.movie.json`) to a video (.mp4 .mov .webm .gif) or a folder of PNG frames with Photo mode's renderer. Use `draft` for a fast preview; long movies may need a larger MCP `--timeout`.",
            json!({
                "movie": { "type": "string", "description": "Path to a .movie.json shot file." },
                "movie_json": { "type": "object", "description": "Inline shot file (docs/movie.md). Use absolute asset paths." },
                "output": { "type": "string", "description": "Video file or frame folder (relative paths stay inside MCP `--output-dir`). Default: an .mp4 there." },
                "draft": { "type": "boolean", "description": "Fast preview: 720p-friendly, no supersampling." },
                "width": { "type": "integer", "minimum": 64, "maximum": 7680 },
                "height": { "type": "integer", "minimum": 64, "maximum": 4320 },
                "fps": { "type": "number", "minimum": 1, "maximum": 240 },
                "supersample": { "type": "integer", "minimum": 1, "maximum": 4 },
                "start": { "type": "number", "minimum": 0, "description": "First second to film." },
                "end": { "type": "number", "minimum": 0, "description": "Last second to film." },
                "style": { "type": "string", "enum": ["showcase", "cinematic", "neon", "sunset", "noir", "comic", "vapor", "retro"] }
            }),
            &[],
            write_annotations(false),
        ),
        tool_def(
            "unrealizer_export_texture",
            "Export a texture (or all textures) from an Unreal package or .pvr to PNG/TGA/EXR inside `--output-dir`.",
            merge_ue_props(serde_json::Map::from_iter([
                ("package".into(), json!({ "type": "string", "description": "Path to package or .pvr file (or in-archive path with `game`)." })),
                ("object".into(), json!({ "type": "string", "description": "Optional texture export name (required on UE3 unless `all` is true)." })),
                ("output".into(), json!({ "type": "string", "description": "Output file path (single) or folder (when `all` is true)." })),
                ("all".into(), json!({ "type": "boolean", "description": "Export all textures into the output directory (default false)." })),
                ("mip".into(), json!({ "type": "integer", "minimum": 0, "description": "Mip level to export (default 0)." })),
                ("include_image".into(), json!({ "type": "boolean", "description": "Include inline PNG image for single-file PNG exports (default true)." })),
            ])),
            &["package"],
            write_annotations(false),
        ),
        tool_def(
            "unrealizer_export_mesh",
            "Export a UE2 static mesh or cooked UE4/UE5 mesh to glTF or FBX inside `--output-dir`.",
            merge_ue_props(serde_json::Map::from_iter([
                ("package".into(), json!({ "type": "string", "description": "Path to package (or in-archive path with `game`)." })),
                ("output".into(), json!({ "type": "string", "description": "Output file path. The extension selects .gltf or .fbx." })),
                ("asset".into(), json!({ "type": "string", "description": "Optional mesh export name (defaults to the first mesh)." })),
            ])),
            &["package", "output"],
            write_annotations(true),
        ),
        tool_def(
            "unrealizer_convert",
            "Convert a character, weapon, static mesh, ActorX .psk, Golem .gem, texture, or map to glTF, FBX, ue45, or ut2004.",
            merge_ue_props(serde_json::Map::from_iter([
                ("source".into(), json!({ "type": "string", "description": "Source package, .psk, .gem, or archive asset path." })),
                ("asset".into(), json!({ "type": "string", "description": "Optional object name inside package (required when converting to ut2004)." })),
                ("to".into(), json!({ "type": "string", "enum": ["gltf", "fbx", "ue45", "ut2004"], "description": "Target format (default gltf; ut2004 requires `asset`). Use `unrealizer_export_texture` for PNG or `unrealizer_export_mesh` for static mesh FBX." })),
                ("output".into(), json!({ "type": "string", "description": "Optional output path/folder inside `--output-dir`." })),
                ("skins".into(), json!({ "type": "array", "items": { "type": "string" }, "description": "Extra texture packages or .psa animation files." })),
                ("search".into(), json!({ "type": "array", "items": { "type": "string" }, "description": "Extra package search folders for maps." })),
                ("anim".into(), json!({ "type": "array", "items": { "type": "string" }, "description": "UE4/UE5 AnimSequence or ActorX .psa files." })),
                ("bake_skeletal".into(), json!({ "type": "string", "enum": ["game-ready", "high-fidelity", "lossless"], "description": "Optional preset to bake UE1 vertex animation (morph frames) into a skeletal rig + bone animations before glTF or FBX export." })),
                ("ref_rig".into(), json!({ "type": "string", "description": "Optional reference skeletal mesh (.psk, .ukx, .u, .upk) to guide `bake_skeletal`." })),
                ("max_bones".into(), json!({ "type": "integer", "minimum": 1, "maximum": 256, "description": "Optional bone count cap (1-256) for `bake_skeletal`." })),
            ])),
            &["source"],
            write_annotations(false),
        ),
        tool_def(
            "unrealizer_export_sound",
            "Export sound effects or music (WAV/OGG/BINKA/RADA/OPUS/ADPCM/tracker/ADX) from an Unreal package inside `--output-dir`.",
            merge_ue_props(serde_json::Map::from_iter([
                ("package".into(), json!({ "type": "string", "description": "Path to sound/music package or .adx file." })),
                ("object".into(), json!({ "type": "string", "description": "Optional sound object name." })),
                ("output".into(), json!({ "type": "string", "description": "Output file path (single) or folder (`all: true`)." })),
                ("all".into(), json!({ "type": "boolean", "description": "Export every sound/music track into output folder." })),
                ("wav".into(), json!({ "type": "boolean", "description": "Decode Ogg/Opus/Binka/ADPCM/tracker audio to WAV." })),
            ])),
            &["package"],
            write_annotations(false),
        ),
        tool_def(
            "unrealizer_mix",
            "Build a mixed character or weapon from parts across Unreal games (via recipe_path or inline recipe_json), optionally rendering an inline preview.",
            json!({
                "recipe_path": { "type": "string", "description": "Path to a *.recipe.json or bare mix JSON file." },
                "recipe_json": { "type": "object", "description": "Inline v1 or bare character/weapon recipe JSON object." },
                "output": { "type": "string", "description": "Optional output directory inside `--output-dir`." },
                "game_dirs": { "type": "array", "items": { "type": "string" }, "description": "Extra install folders for `<game>:` paths." },
                "render_preview": { "type": "boolean", "description": "Render an inline showcase PNG of the resulting .gltf (default false)." },
                "preview_shot": { "type": "string", "enum": ["front", "three-quarter", "side", "back", "hero", "overhead", "portrait"] },
                "preview_style": { "type": "string", "enum": ["showcase", "neon", "sunset", "noir", "comic", "vapor", "retro"] },
                "install": { "type": "string", "description": "Optional game/UE5 install dir (requires server `--allow-install`)." },
                "overwrite": { "type": "boolean", "description": "Overwrite existing installed files (requires `--allow-install`)." },
                "compile": { "type": "boolean", "description": "Run ucc make for UT2004 installs (requires `--allow-install`)." }
            }),
            &[],
            write_annotations(false),
        ),
        tool_def(
            "unrealizer_recipe_check",
            "Validate one or more shareable mixer recipes (`files` paths or inline `recipe_json`) and report sharing issues.",
            json!({
                "files": { "type": "array", "items": { "type": "string" }, "description": "Paths to *.recipe.json files." },
                "recipe_json": { "type": "object", "description": "Inline recipe JSON object to validate." }
            }),
            &[],
            ro_annotations(),
        ),
        tool_def(
            "unrealizer_build_map",
            "Build an UnrealEd .t3d (for ut99 or ut2004) plus a glTF scene from a starter arena, map project file, or inline `project_json`.",
            json!({
                "starter": { "type": "string", "description": "Starter map name (e.g. 'DM-Arena')." },
                "project_path": { "type": "string", "description": "Path to a .map.json file." },
                "project_json": { "type": "object", "description": "Inline map builder project JSON object." },
                "game": { "type": "string", "enum": ["ut99", "ut2004"], "description": "Target game (defaults to ut2004 for starters, or the project file's own game for project_path/project_json)." },
                "output": { "type": "string", "description": "Optional output directory inside `--output-dir`." }
            }),
            &[],
            write_annotations(false),
        ),
        tool_def(
            "unrealizer_print",
            "Prepare and export a watertight 3D-printable model (.3mf, .stl, .obj) from a package, .3d, .gltf, or mixer recipe.",
            merge_ue_props(serde_json::Map::from_iter([
                ("input".into(), json!({ "type": "string", "description": "Package, *_d.3d, .gltf/.glb, or .recipe.json path." })),
                ("recipe_json".into(), json!({ "type": "object", "description": "Inline mixer recipe JSON (alternative to `input`)." })),
                ("output".into(), json!({ "type": "string", "description": "Output .3mf/.stl/.obj path inside `--output-dir`." })),
                ("asset".into(), json!({ "type": "string" })),
                ("skins".into(), json!({ "type": "array", "items": { "type": "string" } })),
                ("search".into(), json!({ "type": "array", "items": { "type": "string" } })),
                ("anim".into(), json!({ "type": "string" })),
                ("frame".into(), json!({ "type": "integer", "minimum": 0 })),
                ("time".into(), json!({ "type": "number", "minimum": 0 })),
                ("list_anims".into(), json!({ "type": "boolean" })),
                ("height".into(), json!({ "type": "number" })),
                ("longest".into(), json!({ "type": "number" })),
                ("scale".into(), json!({ "type": "string" })),
                ("base".into(), json!({ "type": "string", "enum": ["round", "square", "none"] })),
                ("base_height".into(), json!({ "type": "number" })),
                ("base_size".into(), json!({ "type": "number" })),
                ("solid".into(), json!({ "type": "string", "enum": ["auto", "always", "never"] })),
                ("detail".into(), json!({ "type": "number" })),
                ("thicken".into(), json!({ "type": "number" })),
                ("min_wall".into(), json!({ "type": "number" })),
                ("split".into(), json!({ "type": "string", "enum": ["none", "pieces", "fit"] })),
                ("bed".into(), json!({ "type": "string" })),
                ("cut".into(), json!({ "type": "array", "items": { "type": "string" } })),
                ("color".into(), json!({ "type": "string" })),
            ])),
            &[],
            write_annotations(false),
        ),
        tool_def(
            "unrealizer_batch",
            "Batch check or convert every package under a game install, mod directory, or .pak/.utoc with batch-report.json.",
            merge_ue_props(serde_json::Map::from_iter([
                ("dir".into(), json!({ "type": "string", "description": "Game directory, mod folder, .pak/.utoc, or single package." })),
                ("output".into(), json!({ "type": "string", "description": "Optional output directory inside `--output-dir`." })),
                ("check".into(), json!({ "type": "boolean", "description": "Verify readability without exporting assets (writes batch-report.json only)." })),
                ("search".into(), json!({ "type": "array", "items": { "type": "string" } })),
                ("jobs".into(), json!({ "type": "integer", "minimum": 1 })),
                ("timeout".into(), json!({ "type": "integer", "minimum": 1 })),
            ])),
            &["dir"],
            write_annotations(false),
        ),
        tool_def(
            "unrealizer_script_extract",
            "Extract UnrealScript `.uc` source files from a `.u` package into `--output-dir`.",
            json!({
                "package": { "type": "string", "description": "Path to .u package." },
                "output": { "type": "string", "description": "Optional output folder inside `--output-dir`." }
            }),
            &["package"],
            write_annotations(false),
        ),
        tool_def(
            "unrealizer_unpack",
            "Unpack a .umod, .ut4mod, .umd, .pak, or .utoc/.ucas archive into `--output-dir`.",
            merge_ue_props(serde_json::Map::from_iter([
                ("container".into(), json!({ "type": "string", "description": "Path to archive or Paks folder." })),
                ("output".into(), json!({ "type": "string", "description": "Optional output folder inside `--output-dir`." })),
                ("filter".into(), json!({ "type": "string", "description": "Optional substring filter for .pak/.utoc entries." })),
            ])),
            &["container"],
            write_annotations(false),
        ),
        tool_def(
            "unrealizer_verify_ut2004",
            "Mathematically verify a built UT2004 character package (.ukx/.u) against stock UT2004 (height, floor grounding, weapon sockets, vehicle seating, animation continuity, FMeshMaterial slots, retail 3369 imports, and .upl roster).",
            json!({
                "package": { "type": "string", "description": "Path to built UT2004 character package (.ukx or .u)." },
                "mesh": { "type": "string", "description": "Optional SkeletalMesh name inside the package (default: first mesh)." },
                "anim": { "type": "string", "description": "Optional external animation set (Package.MeshAnimation)." },
                "ut2004": { "type": "string", "description": "Optional UT2004 install root (auto-detected if omitted)." },
                "search": { "type": "array", "items": { "type": "string" }, "description": "Optional extra search folders for sibling animation packages." },
                "upl": { "type": "string", "description": "Optional .upl roster file to audit." },
                "strict": { "type": "boolean", "description": "Fail the call if any check fails." }
            }),
            &["package"],
            ro_annotations(),
        ),
        tool_def(
            "unrealizer_port_ut2004",
            "Port a character from UT99/UE1, UC1, UC2, Unreal II (.gem), UT3 (.upk/.xxx), or UE4/UE5 (.uasset) mathematically into calibrated UT2004 build sources (.psk/.psa/.tga/.uc/.upl) with proof report. Still in testing and not perfect: tell the user to check the port in game.",
            merge_ue_props(serde_json::Map::from_iter([
                ("source".into(), json!({ "type": "string", "description": "Path to source character package (.u, .ukx, .gem, .upk, .xxx, .uasset) or UC1 XBoxGame.umd." })),
                ("from".into(), json!({ "type": "string", "enum": ["auto", "ut99", "ue1", "uc1", "uc2", "unreal2", "u2", "ut3", "ue4", "ue5"], "description": "Optional source game/engine adapter override (default auto; ue4/ue5 auto-enable precision mode)." })),
                ("package".into(), json!({ "type": "string", "description": "Internal package name when reading from a UMOD/UMD container." })),
                ("asset".into(), json!({ "type": "string", "description": "Optional body mesh name inside the source package." })),
                ("head".into(), json!({ "type": "string", "description": "Optional companion UC2/UT3 head mesh name." })),
                ("no_auto_head".into(), json!({ "type": "boolean", "description": "Disable UC2 *_Body/*_Head auto-pairing." })),
                ("name".into(), json!({ "type": "string", "description": "Optional target UT2004 character/package name." })),
                ("skins".into(), json!({ "type": "array", "items": { "type": "string" }, "description": "Optional extra skin texture packages." })),
                ("anim_pkgs".into(), json!({ "type": "array", "items": { "type": "string" }, "description": "Optional external animation packages (e.g. UT3 CH_AnimHuman.upk, Unreal II *Anims.gem)." })),
                ("ut2004".into(), json!({ "type": "string", "description": "Optional UT2004 install root for live stock calibration." })),
                ("output".into(), json!({ "type": "string", "description": "Optional output folder inside `--output-dir`." })),
                ("precision".into(), json!({ "type": "boolean", "description": "Use the unified UE1-UE5 mathematical precision solver (auto-enabled for ue4/ue5 or .uasset sources)." })),
                ("retarget_mode".into(), json!({ "type": "string", "enum": ["auto", "rebind", "b1", "rebind-to-target", "preserve", "b2", "preserve-source-rig"], "description": "Precision retargeting strategy: auto, rebind (B1), or preserve (B2) (implies precision)." })),
                ("export_glb".into(), json!({ "type": "string", "description": "Optional .glb visual proof export path inside `--output-dir` (implies precision)." })),
                ("compile".into(), json!({ "type": "boolean", "description": "Stage into UT2004 install, run ucc make, patch FMeshMaterial indices, and verify binary .u (requires `--allow-install`)." })),
                ("strict".into(), json!({ "type": "boolean", "description": "Fail the call if any mathematical check fails." })),
            ])),
            &["source"],
            write_annotations(false),
        ),
    ];
    tools.extend(super::viewer_tools::list_viewer_tools());
    Value::Array(tools)
}

pub(super) fn req_str<'a>(args: &'a Value, key: &str) -> Result<&'a str, ToolDispatchError> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ToolDispatchError::InvalidParams(format!("missing required string `{key}`")))
}

pub(super) fn opt_str(args: &Value, key: &str) -> Option<String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn opt_json<'a>(args: &'a Value, key: &str) -> Option<&'a Value> {
    args.get(key).filter(|v| !v.is_null())
}

fn opt_bool(args: &Value, key: &str) -> Result<bool, ToolDispatchError> {
    Ok(strict_opt_bool(args, key)?.unwrap_or(false))
}

fn str_array(args: &Value, key: &str) -> Vec<String> {
    args.get(key)
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn push_flag_str(cmd: &mut Vec<String>, args: &Value, json_key: &str, cli_flag: &str) {
    if let Some(v) = opt_str(args, json_key) {
        cmd.push(format!("{cli_flag}={v}"));
    }
}

fn push_flag_num(cmd: &mut Vec<String>, args: &Value, json_key: &str, cli_flag: &str) {
    if let Some(v) = args.get(json_key) {
        if let Some(i) = v.as_i64() {
            cmd.push(format!("{cli_flag}={i}"));
        } else if let Some(u) = v.as_u64() {
            cmd.push(format!("{cli_flag}={u}"));
        } else if let Some(f) = v.as_f64() {
            cmd.push(format!("{cli_flag}={f}"));
        }
    }
}

fn validate_safe_map_name(name: &str) -> Result<(), String> {
    let trimmed = name.trim();
    if trimmed.is_empty()
        || trimmed == "."
        || trimmed == ".."
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains("..")
        || trimmed.contains('\0')
    {
        return Err(format!(
            "unsafe map name `{name}`: cannot be empty or contain path separators or `..`"
        ));
    }
    Ok(())
}

fn file_stem_or(path: &str, fallback: &str) -> String {
    Path::new(path)
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback)
        .to_string()
}

// An exporter can add an extension or write sidecars such as _face1.png.
pub(super) fn fresh_output(
    cfg: &McpConfig,
    requested: Option<&str>,
    first: u64,
    has_extension: bool,
    name: impl Fn(u64) -> String,
) -> anyhow::Result<PathBuf> {
    if requested.is_some() {
        return resolve_output_path(cfg, requested, "");
    }
    let first_name = name(first);
    let parent = Path::new(&first_name)
        .parent()
        .and_then(Path::to_str)
        .ok_or_else(|| anyhow::anyhow!("missing output folder"))?;
    let entries = match std::fs::read_dir(resolve_output_path(cfg, None, parent)?) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return resolve_output_path(cfg, None, &first_name)
        }
        Err(e) => return Err(e.into()),
    };
    let normalize = |s: &std::ffi::OsStr| {
        if cfg!(any(windows, target_os = "macos")) {
            s.to_string_lossy().to_lowercase()
        } else {
            s.to_string_lossy().into_owned()
        }
    };
    let mut used = std::collections::BTreeSet::new();
    for entry in entries {
        used.insert(normalize(&entry?.file_name()));
    }
    let mut n = first;
    loop {
        let candidate = name(n);
        let path = Path::new(&candidate);
        let stem = if has_extension {
            path.file_stem()
        } else {
            path.file_name()
        };
        let stem = normalize(stem.ok_or_else(|| anyhow::anyhow!("missing output name"))?);
        let has_prefix = |prefix: String| {
            used.range(prefix.clone()..)
                .next()
                .is_some_and(|s| s.starts_with(&prefix))
        };
        if !used.contains(&stem)
            && !has_prefix(format!("{stem}."))
            && !has_prefix(format!("{stem}_"))
        {
            return resolve_output_path(cfg, None, &candidate);
        }
        n += 1;
    }
}

fn fresh_folder(cfg: &McpConfig, requested: Option<&str>, base: &str) -> anyhow::Result<PathBuf> {
    fresh_dir(cfg, requested, 1, |n| {
        if n == 1 {
            base.to_owned()
        } else {
            format!("{base}-{n}")
        }
    })
}

// Only the exact name counts for a folder: `Content_DLC` does not take `Content`.
// An empty folder, such as one a failed call left behind, is used again.
pub(super) fn fresh_dir(
    cfg: &McpConfig,
    requested: Option<&str>,
    first: u64,
    name: impl Fn(u64) -> String,
) -> anyhow::Result<PathBuf> {
    if requested.is_some() {
        return resolve_output_path(cfg, requested, "");
    }
    let mut n = first;
    loop {
        let candidate = name(n);
        let path = cfg.output_dir.join(&candidate);
        let taken = match std::fs::symlink_metadata(&path) {
            Ok(m) => !m.is_dir() || std::fs::read_dir(&path)?.next().is_some(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
            Err(e) => return Err(e.into()),
        };
        if !taken {
            return resolve_output_path(cfg, None, &candidate);
        }
        n += 1;
    }
}

pub(super) fn ok_text(text: impl Into<String>) -> Value {
    json!({
        "content": [{ "type": "text", "text": text.into() }],
        "isError": false
    })
}

pub(super) fn err_text(text: impl Into<String>) -> Value {
    json!({
        "content": [{ "type": "text", "text": text.into() }],
        "isError": true
    })
}

fn format_run(out: RunOutput) -> Value {
    if out.timed_out {
        return err_text(format!(
            "command timed out cleanly after limit.\n{}",
            out.stderr.trim()
        ));
    }
    let body = if !out.stdout.trim().is_empty() {
        out.stdout.trim().to_string()
    } else if !out.stderr.trim().is_empty() {
        out.stderr.trim().to_string()
    } else {
        format!("exit code {}", out.status_code)
    };
    if out.status_code == 0 {
        let mut content = vec![json!({"type":"text", "text":body})];
        if !out.stdout.trim().is_empty() {
            let warnings = out
                .stderr
                .lines()
                .map(str::trim)
                .filter(|line| line.starts_with("warning:"))
                .collect::<Vec<_>>()
                .join("\n");
            if !warnings.is_empty() {
                content.push(json!({"type": "text", "text": warnings}));
            }
        }
        json!({"content":content, "isError":false})
    } else if !out.stderr.trim().is_empty() && !out.stdout.trim().is_empty() {
        err_text(format!("{}\n{}", out.stdout.trim(), out.stderr.trim()))
    } else {
        err_text(body)
    }
}

pub fn call_tool(name: &str, args: Value, cfg: &McpConfig) -> Result<Value, ToolDispatchError> {
    let no_ue = UeGlobalOpts::default();
    let ue = cfg.ue.with_overrides(&args);

    match name {
        "unrealizer_games" => {
            let mut cmd = vec!["--json".into(), "games".into(), "--".into()];
            cmd.extend(str_array(&args, "paths"));
            run_and_format(&cmd, &no_ue, cfg)
        }
        "unrealizer_support" => {
            let markdown = opt_str(&args, "format").as_deref() == Some("markdown");
            let mut cmd = Vec::new();
            if !markdown {
                cmd.push("--json".into());
            }
            cmd.push("support".into());
            if markdown {
                cmd.push("--markdown".into());
            }
            if let Some(g) = opt_str(&args, "game") {
                cmd.push("--".into());
                cmd.push(g);
            }
            run_and_format(&cmd, &no_ue, cfg)
        }
        "unrealizer_scan" => {
            let path = req_str(&args, "path")?;
            run_and_format(
                &["--json".into(), "scan".into(), "--".into(), path.into()],
                &ue,
                cfg,
            )
        }
        "unrealizer_info" => {
            let pkg = req_str(&args, "package")?;
            run_and_format(
                &["--json".into(), "info".into(), "--".into(), pkg.into()],
                &ue,
                cfg,
            )
        }
        "unrealizer_list" => {
            let pkg = req_str(&args, "package")?;
            run_and_format(
                &["--json".into(), "list".into(), "--".into(), pkg.into()],
                &ue,
                cfg,
            )
        }
        "unrealizer_browse" => {
            let pkg = req_str(&args, "package")?;
            let mut cmd = vec!["--json".into(), "browse".into()];
            push_flag_str(&mut cmd, &args, "object", "--object");
            cmd.push("--".into());
            cmd.push(pkg.into());
            run_and_format(&cmd, &ue, cfg)
        }
        "unrealizer_weapon_info" => {
            let pkg = req_str(&args, "package")?;
            let mut cmd = vec!["--json".into(), "weapon-info".into()];
            push_flag_str(&mut cmd, &args, "asset", "--asset");
            push_flag_str(&mut cmd, &args, "class", "--class");
            push_flag_str(&mut cmd, &args, "view", "--view");
            cmd.push("--".into());
            cmd.push(pkg.into());
            run_and_format(&cmd, &ue, cfg)
        }
        "unrealizer_unpack_list" => {
            let c = req_str(&args, "container")?;
            let mut cmd = vec!["unpack".into(), "--list".into()];
            push_flag_str(&mut cmd, &args, "filter", "--filter");
            cmd.push("--".into());
            cmd.push(c.into());
            run_and_format(&cmd, &ue, cfg)
        }
        "unrealizer_script_outline" => {
            let p = req_str(&args, "path")?;
            let mut cmd = vec!["script".into(), "outline".into()];
            push_flag_str(&mut cmd, &args, "class", "--class");
            cmd.push("--".into());
            cmd.push(p.into());
            run_and_format(&cmd, &no_ue, cfg)
        }
        "unrealizer_script_explain" => {
            let msg = req_str(&args, "message")?;
            run_and_format(
                &["script".into(), "explain".into(), "--".into(), msg.into()],
                &no_ue,
                cfg,
            )
        }
        "unrealizer_render" => handle_render(&args, &ue, cfg),
        "unrealizer_movie_import_matinee" => handle_movie_import(&args, &no_ue, cfg),
        "unrealizer_movie_frame" => handle_movie_frame(&args, &no_ue, cfg),
        "unrealizer_movie_render" => handle_movie_render(&args, &no_ue, cfg),
        "unrealizer_export_texture" => handle_export_texture(&args, &ue, cfg),
        "unrealizer_export_mesh" => handle_export_mesh(&args, &ue, cfg),
        "unrealizer_convert" => handle_convert(&args, &ue, cfg),
        "unrealizer_export_sound" => handle_export_sound(&args, &ue, cfg),
        "unrealizer_mix" => handle_mix(&args, &no_ue, cfg),
        "unrealizer_recipe_check" => handle_recipe_check(&args, &no_ue, cfg),
        "unrealizer_build_map" => handle_build_map(&args, &no_ue, cfg),
        "unrealizer_print" => handle_print(&args, &ue, cfg),
        "unrealizer_batch" => handle_batch(&args, &ue, cfg),
        "unrealizer_script_extract" => {
            let pkg = req_str(&args, "package")?;
            let stem = file_stem_or(pkg, "scripts");
            let out_path = match fresh_folder(
                cfg,
                opt_str(&args, "output").as_deref(),
                &format!("scripts/{stem}"),
            ) {
                Ok(p) => p,
                Err(e) => return Ok(err_text(format!("{e:#}"))),
            };
            let cmd = vec![
                "script".into(),
                "extract".into(),
                format!("--output={}", out_path.display()),
                "--".into(),
                pkg.into(),
            ];
            run_and_format(&cmd, &no_ue, cfg)
        }
        "unrealizer_unpack" => {
            let container = req_str(&args, "container")?;
            let stem = file_stem_or(container, "unpacked");
            let out_path = match fresh_folder(
                cfg,
                opt_str(&args, "output").as_deref(),
                &format!("unpacked/{stem}"),
            ) {
                Ok(p) => p,
                Err(e) => return Ok(err_text(format!("{e:#}"))),
            };
            let mut cmd = vec!["unpack".into(), format!("--output={}", out_path.display())];
            push_flag_str(&mut cmd, &args, "filter", "--filter");
            cmd.push("--".into());
            cmd.push(container.into());
            run_and_format(&cmd, &ue, cfg)
        }
        "unrealizer_verify_ut2004" => {
            let pkg = req_str(&args, "package")?;
            let mut cmd = vec!["--json".into(), "verify-ut2004".into()];
            push_flag_str(&mut cmd, &args, "mesh", "--mesh");
            push_flag_str(&mut cmd, &args, "anim", "--anim");
            push_flag_str(&mut cmd, &args, "ut2004", "--ut2004");
            push_flag_str(&mut cmd, &args, "upl", "--upl");
            for s in str_array(&args, "search") {
                cmd.push(format!("--search={s}"));
            }
            if opt_bool(&args, "strict")? {
                cmd.push("--strict".into());
            }
            cmd.push("--".into());
            cmd.push(pkg.into());
            run_and_format(&cmd, &ue, cfg)
        }
        "unrealizer_port_ut2004" => {
            let source = req_str(&args, "source")?;
            let compile = opt_bool(&args, "compile")?;
            let strict = opt_bool(&args, "strict")?;
            let no_auto_head = opt_bool(&args, "no_auto_head")?;
            let precision = opt_bool(&args, "precision")?;
            if compile && !cfg.allow_install {
                return Ok(err_text(
                    "compiling into a UT2004 install is disabled by default; start `unrealizer mcp --allow-install` to permit it",
                ));
            }
            let stem = opt_str(&args, "name")
                .or_else(|| opt_str(&args, "asset"))
                .unwrap_or_else(|| file_stem_or(source, "port"));
            let out_path =
                match fresh_dir(cfg, opt_str(&args, "output").as_deref(), next_seq(), |n| {
                    format!("ut2004-ports/{stem}_{n}")
                }) {
                    Ok(p) => p,
                    Err(e) => return Ok(err_text(format!("{e:#}"))),
                };
            let mut cmd = vec![
                "--json".into(),
                "port-ut2004".into(),
                format!("--output={}", out_path.display()),
            ];
            push_flag_str(&mut cmd, &args, "from", "--from");
            push_flag_str(&mut cmd, &args, "package", "--package");
            push_flag_str(&mut cmd, &args, "asset", "--asset");
            push_flag_str(&mut cmd, &args, "head", "--head");
            if no_auto_head {
                cmd.push("--no-auto-head".into());
            }
            push_flag_str(&mut cmd, &args, "name", "--name");
            for s in str_array(&args, "skins") {
                cmd.push(format!("--skins={s}"));
            }
            for a in str_array(&args, "anim_pkgs") {
                cmd.push(format!("--anim-pkg={a}"));
            }
            push_flag_str(&mut cmd, &args, "ut2004", "--ut2004");
            if precision {
                cmd.push("--precision".into());
            }
            push_flag_str(&mut cmd, &args, "retarget_mode", "--retarget-mode");
            if let Some(glb) = opt_str(&args, "export_glb") {
                let glb_path = match resolve_output_path(
                    cfg,
                    Some(&glb),
                    &format!("ut2004-ports/{stem}_{}.glb", next_seq()),
                ) {
                    Ok(p) => p,
                    Err(e) => return Ok(err_text(format!("{e:#}"))),
                };
                cmd.push(format!("--export-glb={}", glb_path.display()));
            }
            if compile {
                cmd.push("--compile".into());
            }
            if strict {
                cmd.push("--strict".into());
            }
            cmd.push("--".into());
            cmd.push(source.into());
            run_and_format(&cmd, &ue, cfg)
        }
        other if other.starts_with("unrealizer_viewer_") => {
            super::viewer_tools::call_viewer_tool(other, args, cfg)
        }
        other => Err(ToolDispatchError::UnknownTool(other.to_string())),
    }
}

fn run_and_format(
    cmd: &[String],
    ue: &UeGlobalOpts,
    cfg: &McpConfig,
) -> Result<Value, ToolDispatchError> {
    match run_unrealizer(cmd, ue, cfg) {
        Ok(out) => Ok(format_run(out)),
        Err(e) => Ok(err_text(format!("{e:#}"))),
    }
}

fn handle_render(
    args: &Value,
    ue: &UeGlobalOpts,
    cfg: &McpConfig,
) -> Result<Value, ToolDispatchError> {
    let transparent = opt_bool(args, "transparent")?;
    let no_dof = opt_bool(args, "no_dof")?;
    let cinematic_materials = strict_opt_bool(args, "cinematic_materials")?;
    let input = req_str(args, "input")?;
    let include_image = strict_opt_bool(args, "include_image")?.unwrap_or(true);
    let stem = file_stem_or(input, "mesh");
    let out_path = match fresh_output(
        cfg,
        opt_str(args, "output").as_deref(),
        next_seq(),
        true,
        |n| format!("renders/render-{stem}-{n}.png"),
    ) {
        Ok(p) => p,
        Err(e) => return Ok(err_text(format!("{e:#}"))),
    };

    let mut cmd = vec!["render".into(), format!("--output={}", out_path.display())];
    push_flag_str(&mut cmd, args, "asset", "--asset");
    if let Some(recipe_val) = opt_json(args, "recipe_json") {
        match write_temp_json(cfg, "render-recipe", recipe_val) {
            Ok(p) => {
                cmd.push(format!("--recipe={}", p.display()));
            }
            Err(e) => return Ok(err_text(format!("{e:#}"))),
        }
    } else {
        push_flag_str(&mut cmd, args, "recipe_path", "--recipe");
    }
    push_flag_str(&mut cmd, args, "style", "--style");
    push_flag_str(&mut cmd, args, "shot", "--shot");
    push_flag_num(&mut cmd, args, "width", "--width");
    push_flag_num(&mut cmd, args, "height", "--height");
    push_flag_num(&mut cmd, args, "supersample", "--supersample");
    push_flag_num(&mut cmd, args, "orbit", "--orbit");
    push_flag_num(&mut cmd, args, "focal", "--focal");
    push_flag_num(&mut cmd, args, "fstop", "--fstop");
    if no_dof {
        cmd.push("--no-dof".into());
    }
    push_flag_str(&mut cmd, args, "anim", "--anim");
    push_flag_num(&mut cmd, args, "frame", "--frame");
    push_flag_num(&mut cmd, args, "time", "--time");
    push_flag_str(&mut cmd, args, "background", "--background");
    push_flag_str(&mut cmd, args, "light", "--light");
    push_flag_str(&mut cmd, args, "look", "--look");
    push_flag_str(&mut cmd, args, "tonemap", "--tonemap");
    push_flag_num(&mut cmd, args, "bloom_threshold", "--bloom-threshold");
    if let Some(enabled) = cinematic_materials {
        cmd.push(if enabled {
            "--cinematic-materials".into()
        } else {
            "--no-cinematic-materials".into()
        });
    }
    if transparent {
        cmd.push("--transparent".into());
    }
    push_flag_str(&mut cmd, args, "title", "--title");
    push_flag_str(&mut cmd, args, "subtitle", "--subtitle");
    cmd.push("--".into());
    cmd.push(input.into());

    let out = match run_unrealizer(&cmd, ue, cfg) {
        Ok(o) => o,
        Err(e) => return Ok(err_text(format!("{e:#}"))),
    };
    if out.timed_out || out.status_code != 0 {
        return Ok(format_run(out));
    }

    let kind = if is_png(&out_path) { "PNG" } else { "image" };
    Ok(render_reply(
        &out_path,
        include_image,
        format!(
            "Rendered {kind} to {}\n{}",
            out_path.display(),
            out.stderr.trim()
        ),
    ))
}

fn is_png(path: &Path) -> bool {
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("png"))
}

fn render_reply(path: &Path, include_image: bool, text: String) -> Value {
    if !include_image {
        return ok_text(text);
    }
    if !is_png(path) {
        return ok_text(format!(
            "{text}\nInline image omitted because the output is not a PNG."
        ));
    }
    match encode_png_content(path) {
        Ok(img) => json!({"content": [img, {"type":"text", "text":text}], "isError":false}),
        Err(e) => err_text(format!("render succeeded but PNG encode failed: {e:#}")),
    }
}

/// The shot file a movie tool works on: a path, or inline JSON written to a
/// temp file.
fn movie_input(args: &Value, cfg: &McpConfig) -> Result<String, String> {
    if let Some(v) = opt_json(args, "movie_json") {
        return write_temp_json(cfg, "movie", v)
            .map(|p| p.display().to_string())
            .map_err(|e| format!("{e:#}"));
    }
    opt_str(args, "movie").ok_or_else(|| "give `movie` (a path) or `movie_json`".to_string())
}

fn handle_movie_import(
    args: &Value,
    ue: &UeGlobalOpts,
    cfg: &McpConfig,
) -> Result<Value, ToolDispatchError> {
    let map = req_str(args, "map")?;
    let Some(output) = opt_str(args, "output") else {
        let cmd = vec!["movie".into(), "matinee".into(), "--".into(), map.into()];
        return run_and_format(&cmd, ue, cfg);
    };
    let out_path = match resolve_output_path(cfg, Some(&output), "movies") {
        Ok(p) => p,
        Err(e) => return Ok(err_text(format!("{e:#}"))),
    };
    let mut cmd = vec![
        "movie".into(),
        "import".into(),
        format!("--output={}", out_path.display()),
    ];
    push_flag_str(&mut cmd, args, "scene", "--scene");
    push_flag_str(&mut cmd, args, "orientation", "--orientation");
    cmd.push("--".into());
    cmd.push(map.into());
    run_and_format(&cmd, ue, cfg)
}

fn handle_movie_frame(
    args: &Value,
    ue: &UeGlobalOpts,
    cfg: &McpConfig,
) -> Result<Value, ToolDispatchError> {
    let include_image = strict_opt_bool(args, "include_image")?.unwrap_or(true);
    let movie = match movie_input(args, cfg) {
        Ok(m) => m,
        Err(e) => return Ok(err_text(e)),
    };
    let stem = file_stem_or(&movie, "movie");
    let out_path = match fresh_output(
        cfg,
        opt_str(args, "output").as_deref(),
        next_seq(),
        true,
        |n| format!("movies/frame-{stem}-{n}.png"),
    ) {
        Ok(p) => p,
        Err(e) => return Ok(err_text(format!("{e:#}"))),
    };
    let mut cmd = vec![
        "movie".into(),
        "frame".into(),
        format!("--output={}", out_path.display()),
    ];
    push_flag_num(&mut cmd, args, "time", "--time");
    push_flag_num(&mut cmd, args, "width", "--width");
    push_flag_num(&mut cmd, args, "height", "--height");
    cmd.push("--".into());
    cmd.push(movie);
    let out = match run_unrealizer(&cmd, ue, cfg) {
        Ok(o) => o,
        Err(e) => return Ok(err_text(format!("{e:#}"))),
    };
    if out.timed_out || out.status_code != 0 {
        return Ok(format_run(out));
    }
    Ok(render_reply(
        &out_path,
        include_image,
        format!(
            "Rendered frame to {}\n{}\n{}",
            out_path.display(),
            out.stdout.trim(),
            out.stderr.trim()
        ),
    ))
}

fn handle_movie_render(
    args: &Value,
    ue: &UeGlobalOpts,
    cfg: &McpConfig,
) -> Result<Value, ToolDispatchError> {
    let draft = opt_bool(args, "draft")?;
    let movie = match movie_input(args, cfg) {
        Ok(m) => m,
        Err(e) => return Ok(err_text(e)),
    };
    let stem = file_stem_or(&movie, "movie");
    let out_path = match fresh_output(
        cfg,
        opt_str(args, "output").as_deref(),
        next_seq(),
        true,
        |n| format!("movies/{stem}-{n}.mp4"),
    ) {
        Ok(p) => p,
        Err(e) => return Ok(err_text(format!("{e:#}"))),
    };
    let mut cmd = vec![
        "movie".into(),
        "render".into(),
        format!("--output={}", out_path.display()),
    ];
    if draft {
        cmd.push("--draft".into());
    }
    push_flag_num(&mut cmd, args, "width", "--width");
    push_flag_num(&mut cmd, args, "height", "--height");
    push_flag_num(&mut cmd, args, "fps", "--fps");
    push_flag_num(&mut cmd, args, "supersample", "--supersample");
    push_flag_num(&mut cmd, args, "start", "--start");
    push_flag_num(&mut cmd, args, "end", "--end");
    push_flag_str(&mut cmd, args, "style", "--style");
    cmd.push("--".into());
    cmd.push(movie);
    run_and_format(&cmd, ue, cfg)
}

fn texture_output(
    cfg: &McpConfig,
    requested: Option<&str>,
    pkg: &str,
    all: bool,
) -> anyhow::Result<PathBuf> {
    let stem = file_stem_or(pkg, "texture");
    let path = if all {
        fresh_folder(cfg, requested, &format!("textures/{stem}"))?
    } else {
        fresh_output(cfg, requested, next_seq(), true, |n| {
            format!("textures/{stem}-{n}.png")
        })?
    };
    create_output_parent(path)
}

fn create_output_parent(path: PathBuf) -> anyhow::Result<PathBuf> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    Ok(path)
}

fn handle_export_texture(
    args: &Value,
    ue: &UeGlobalOpts,
    cfg: &McpConfig,
) -> Result<Value, ToolDispatchError> {
    let pkg = req_str(args, "package")?;
    let all = opt_bool(args, "all")?;
    let include_image = strict_opt_bool(args, "include_image")?.unwrap_or(true);
    let out_path = match texture_output(cfg, opt_str(args, "output").as_deref(), pkg, all) {
        Ok(p) => p,
        Err(e) => return Ok(err_text(format!("{e:#}"))),
    };
    let mut cmd = vec![
        "export-texture".into(),
        format!("--output={}", out_path.display()),
    ];
    if all {
        cmd.push("--all".into());
    }
    push_flag_num(&mut cmd, args, "mip", "--mip");
    cmd.push("--".into());
    cmd.push(pkg.into());
    if let Some(obj) = opt_str(args, "object") {
        cmd.push(obj);
    }

    let out = match run_unrealizer(&cmd, ue, cfg) {
        Ok(o) => o,
        Err(e) => return Ok(err_text(format!("{e:#}"))),
    };
    if out.timed_out || out.status_code != 0 {
        return Ok(format_run(out));
    }
    Ok(texture_reply(
        &out_path,
        !all && include_image,
        out.stdout.trim(),
    ))
}

fn texture_reply(path: &Path, include_image: bool, report: &str) -> Value {
    let mut content = Vec::new();
    let mut text = format!("Exported texture output to {}\n{report}", path.display());
    if include_image && is_png(path) {
        match encode_png_content(path) {
            Ok(img) => content.push(img),
            Err(e) => text.push_str(&format!("\nInline image omitted: {e:#}")),
        }
    }
    content.push(json!({"type":"text", "text":text}));
    json!({ "content": content, "isError": false })
}

fn handle_export_mesh(
    args: &Value,
    ue: &UeGlobalOpts,
    cfg: &McpConfig,
) -> Result<Value, ToolDispatchError> {
    let package = req_str(args, "package")?;
    let output = req_str(args, "output")?;
    let out_path = match resolve_output_path(cfg, Some(output), "") {
        Ok(p) => p,
        Err(e) => return Ok(err_text(format!("{e:#}"))),
    };
    if let Err(e) = prepare_mesh_output(cfg, &out_path) {
        return Ok(err_text(format!("{e:#}")));
    }
    let mut cmd = vec![
        "export-mesh".into(),
        format!("--output={}", out_path.display()),
    ];
    push_flag_str(&mut cmd, args, "asset", "--asset");
    cmd.push("--".into());
    cmd.push(package.into());
    run_and_format(&cmd, ue, cfg)
}

fn prepare_mesh_output(cfg: &McpConfig, output: &Path) -> anyhow::Result<()> {
    let output = std::path::absolute(output)?;
    let parent = output
        .parent()
        .ok_or_else(|| anyhow::anyhow!("mesh output must name a file"))?;
    if !cfg.allow_write_anywhere
        && output
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("gltf"))
    {
        let check = |path: &Path| -> anyhow::Result<()> {
            let path = path
                .to_str()
                .ok_or_else(|| anyhow::anyhow!("invalid output path"))?;
            resolve_output_path(cfg, Some(path), "")?;
            Ok(())
        };
        check(&output.with_extension("bin"))?;
        let textures = parent.join("textures");
        check(&textures)?;
        match std::fs::read_dir(textures) {
            Ok(entries) => {
                for entry in entries {
                    let path = entry?.path();
                    if path
                        .extension()
                        .is_some_and(|e| e.eq_ignore_ascii_case("png"))
                    {
                        check(&path)?;
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    std::fs::create_dir_all(parent)?;
    Ok(())
}

fn convert_output(
    cfg: &McpConfig,
    requested: Option<&str>,
    stem: &str,
    to: &str,
) -> anyhow::Result<PathBuf> {
    let path = fresh_dir(cfg, requested, next_seq(), |n| {
        format!("converted/{stem}_{to}_{n}")
    })?;
    create_output_parent(path)
}

fn handle_convert(
    args: &Value,
    ue: &UeGlobalOpts,
    cfg: &McpConfig,
) -> Result<Value, ToolDispatchError> {
    let source = req_str(args, "source")?;
    let to = opt_str(args, "to").unwrap_or_else(|| "gltf".into());
    if !matches!(to.as_str(), "gltf" | "fbx" | "ue45" | "ut2004") {
        return Err(ToolDispatchError::InvalidParams(format!(
            "invalid `to` target `{to}`: expected `gltf`, `fbx`, `ue45`, or `ut2004`"
        )));
    }
    let stem = file_stem_or(source, "asset");
    let out_path = match convert_output(cfg, opt_str(args, "output").as_deref(), &stem, &to) {
        Ok(p) => p,
        Err(e) => return Ok(err_text(format!("{e:#}"))),
    };
    let mut cmd = vec![
        "--json".into(),
        "convert".into(),
        format!("--to={to}"),
        format!("--output={}", out_path.display()),
    ];
    push_flag_str(&mut cmd, args, "asset", "--asset");
    for s in str_array(args, "skins") {
        cmd.push(format!("--skins={s}"));
    }
    for s in str_array(args, "search") {
        cmd.push(format!("--search={s}"));
    }
    for a in str_array(args, "anim") {
        cmd.push(format!("--anim={a}"));
    }
    if let Some(preset) = opt_str(args, "bake_skeletal") {
        if !matches!(preset.as_str(), "game-ready" | "high-fidelity" | "lossless") {
            return Err(ToolDispatchError::InvalidParams(format!(
                "invalid `bake_skeletal` preset `{preset}`: expected `game-ready`, `high-fidelity`, or `lossless`"
            )));
        }
        cmd.push(format!("--bake-skeletal={preset}"));
    }
    push_flag_str(&mut cmd, args, "ref_rig", "--ref-rig");
    if let Some(v) = args.get("max_bones").filter(|v| !v.is_null()) {
        if let Some(n) = v.as_u64().filter(|&n| (1..=256).contains(&n)) {
            cmd.push(format!("--max-bones={n}"));
        } else {
            return Err(ToolDispatchError::InvalidParams(
                "`max_bones` must be an integer between 1 and 256".into(),
            ));
        }
    }
    cmd.push("--".into());
    cmd.push(source.into());
    run_and_format(&cmd, ue, cfg)
}

fn default_sound_output_name(pkg: &str, all: bool, wav: bool, seq: u64) -> String {
    let stem =
        unrealizer_core::export::gltf::sanitize_file_stem(&file_stem_or(pkg, "sound"), "sound")
            .replace('.', "_");
    if all {
        format!("sounds/{stem}_{seq}")
    } else if wav {
        format!("sounds/{stem}_{seq}.wav")
    } else {
        // Omit extension so `export-sound` appends `.{s.format.extension()}`
        // (e.g. `.binka`, `.rada`, `.opus`, `.adpcm`, `.wav`, `.ogg`).
        format!("sounds/{stem}_{seq}")
    }
}

fn handle_export_sound(
    args: &Value,
    ue: &UeGlobalOpts,
    cfg: &McpConfig,
) -> Result<Value, ToolDispatchError> {
    let pkg = req_str(args, "package")?;
    let all = opt_bool(args, "all")?;
    let wav = opt_bool(args, "wav")?;
    let requested = opt_str(args, "output");
    let name = |n| default_sound_output_name(pkg, all, wav, n);
    // `all` writes a folder; one sound is a file, with or without its extension.
    let out_path = match if all {
        fresh_dir(cfg, requested.as_deref(), next_seq(), name)
    } else {
        fresh_output(cfg, requested.as_deref(), next_seq(), wav, name)
    } {
        Ok(p) => p,
        Err(e) => return Ok(err_text(format!("{e:#}"))),
    };
    let mut cmd = vec![
        "export-sound".into(),
        format!("--output={}", out_path.display()),
    ];
    if all {
        cmd.push("--all".into());
    }
    if wav {
        cmd.push("--wav".into());
    }
    cmd.push("--".into());
    cmd.push(pkg.into());
    if let Some(obj) = opt_str(args, "object") {
        cmd.push(obj);
    }
    run_and_format(&cmd, ue, cfg)
}

enum NumberedOutput {
    Mix,
    Print,
}

// Claim defaults atomically, even when multiple servers share an output directory.
fn numbered_output(
    cfg: &McpConfig,
    requested: Option<&str>,
    kind: NumberedOutput,
) -> anyhow::Result<PathBuf> {
    if requested.is_some() {
        return resolve_output_path(cfg, requested, "");
    }
    let folder = match kind {
        NumberedOutput::Mix => "mixes",
        NumberedOutput::Print => "print",
    };
    let dir = resolve_output_path(cfg, None, folder)?;
    std::fs::create_dir_all(&dir)?;
    let mut n = 1u64;
    loop {
        let path = dir.join(match kind {
            NumberedOutput::Mix => format!("mix-{n}"),
            NumberedOutput::Print => format!("model-{n}.3mf"),
        });
        let result = match kind {
            NumberedOutput::Mix => std::fs::create_dir(&path),
            NumberedOutput::Print => std::fs::File::create_new(&path).map(drop),
        };
        match result {
            Ok(()) => return Ok(path),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => n += 1,
            Err(e) => return Err(e.into()),
        }
    }
}

fn handle_mix(
    args: &Value,
    ue: &UeGlobalOpts,
    cfg: &McpConfig,
) -> Result<Value, ToolDispatchError> {
    let render_preview = opt_bool(args, "render_preview")?;
    let install = opt_str(args, "install");
    let overwrite = opt_bool(args, "overwrite")?;
    let compile = opt_bool(args, "compile")?;
    if (install.is_some() || overwrite || compile) && !cfg.allow_install {
        return Ok(err_text(
            "installing or compiling mixes into game/UE5 folders is disabled by default; start `unrealizer mcp --allow-install` to permit it",
        ));
    }

    let recipe_path: PathBuf = match (opt_json(args, "recipe_json"), opt_str(args, "recipe_path")) {
        (Some(val), _) => match write_temp_json(cfg, "mix-recipe", val) {
            Ok(p) => p,
            Err(e) => return Ok(err_text(format!("{e:#}"))),
        },
        (None, Some(p)) => PathBuf::from(p),
        (None, None) => {
            return Err(ToolDispatchError::InvalidParams(
                "provide either `recipe_json` or `recipe_path`".into(),
            ));
        }
    };

    let out_path =
        match numbered_output(cfg, opt_str(args, "output").as_deref(), NumberedOutput::Mix) {
            Ok(p) => p,
            Err(e) => return Ok(err_text(format!("{e:#}"))),
        };

    let mut cmd = vec![
        "--json".into(),
        "mix".into(),
        format!("--output={}", out_path.display()),
    ];
    for g in str_array(args, "game_dirs") {
        cmd.push(format!("--game-dir={g}"));
    }
    if let Some(inst) = &install {
        cmd.push(format!("--install={inst}"));
    }
    if overwrite {
        cmd.push("--overwrite".into());
    }
    if compile {
        cmd.push("--compile".into());
    }
    cmd.push("--".into());
    cmd.push(recipe_path.display().to_string());

    let out = run_unrealizer(&cmd, ue, cfg);
    let failed = out
        .as_ref()
        .map_or(true, |o| o.timed_out || o.status_code != 0);
    // `remove_dir` only removes a reserved folder that nothing was written to.
    if failed && opt_str(args, "output").is_none() {
        let _ = std::fs::remove_dir(&out_path);
    }
    let out = match out {
        Ok(o) if failed => return Ok(format_run(o)),
        Ok(o) => o,
        Err(e) => return Ok(err_text(format!("{e:#}"))),
    };

    let preview = render_preview.then(|| {
        let gltf = newest_gltf(&out_path).ok_or_else(|| anyhow::anyhow!("no glTF file found"))?;
        let preview_png = out_path.join("preview.png");
        let mut rcmd = vec![
            "render".into(),
            format!("--output={}", preview_png.display()),
        ];
        push_flag_str(&mut rcmd, args, "preview_shot", "--shot");
        push_flag_str(&mut rcmd, args, "preview_style", "--style");
        rcmd.push("--".into());
        rcmd.push(gltf.display().to_string());
        preview_image(run_unrealizer(&rcmd, ue, cfg)?, &preview_png)
    });
    Ok(mix_reply(out.stdout.trim(), preview))
}

fn preview_image(out: RunOutput, path: &Path) -> anyhow::Result<Value> {
    if out.timed_out {
        anyhow::bail!("render timed out");
    }
    if out.status_code != 0 {
        anyhow::bail!(
            "render exited with code {}: {} {}",
            out.status_code,
            out.stderr.trim(),
            out.stdout.trim()
        );
    }
    encode_png_content(path)
}

fn mix_reply(report: &str, preview: Option<anyhow::Result<Value>>) -> Value {
    let mut content = vec![json!({"type":"text", "text":report})];
    match preview {
        Some(Ok(image)) => content.insert(0, image),
        Some(Err(e)) => {
            content.push(json!({"type":"text", "text":format!("Mix preview failed: {e:#}")}))
        }
        None => {}
    }
    json!({ "content": content, "isError": false })
}

fn newest_gltf(dir: &Path) -> Option<PathBuf> {
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("gltf"))
                && p.is_file()
        })
        .max_by_key(|p| p.metadata().and_then(|m| m.modified()).ok())
}

fn handle_recipe_check(
    args: &Value,
    ue: &UeGlobalOpts,
    cfg: &McpConfig,
) -> Result<Value, ToolDispatchError> {
    let mut files = str_array(args, "files");
    if let Some(val) = opt_json(args, "recipe_json") {
        match write_temp_json(cfg, "check-recipe", val) {
            Ok(p) => files.push(p.display().to_string()),
            Err(e) => return Ok(err_text(format!("{e:#}"))),
        }
    }
    if files.is_empty() {
        return Err(ToolDispatchError::InvalidParams(
            "provide `files` or `recipe_json`".into(),
        ));
    }
    let mut cmd = vec![
        "--json".into(),
        "recipe".into(),
        "check".into(),
        "--".into(),
    ];
    cmd.extend(files);
    run_and_format(&cmd, ue, cfg)
}

fn handle_build_map(
    args: &Value,
    ue: &UeGlobalOpts,
    cfg: &McpConfig,
) -> Result<Value, ToolDispatchError> {
    let starter = opt_str(args, "starter");
    let project_json = opt_json(args, "project_json");
    let project_path = opt_str(args, "project_path");
    let sources = [
        starter.is_some(),
        project_json.is_some(),
        project_path.is_some(),
    ];
    if sources.into_iter().filter(|&set| set).count() != 1 {
        return Err(ToolDispatchError::InvalidParams(
            "provide exactly one of `starter`, `project_path`, or `project_json`".into(),
        ));
    }
    if let Some(s) = &starter {
        if let Err(msg) = validate_safe_map_name(s) {
            return Ok(err_text(msg));
        }
    }
    let mut validated_name: Option<String> = starter.clone();
    let project_path: Option<PathBuf> = match (project_json, project_path) {
        (Some(val), _) => {
            if let Some(name) = val.get("name").and_then(Value::as_str) {
                if let Err(msg) = validate_safe_map_name(name) {
                    return Ok(err_text(msg));
                }
                validated_name.get_or_insert_with(|| name.trim().to_string());
            }
            match write_temp_json(cfg, "map-project", val) {
                Ok(p) => Some(p),
                Err(e) => return Ok(err_text(format!("{e:#}"))),
            }
        }
        (None, Some(p)) => {
            if let Ok(text) = std::fs::read_to_string(&p) {
                if let Ok(val) = serde_json::from_str::<Value>(&text) {
                    if let Some(name) = val.get("name").and_then(Value::as_str) {
                        if let Err(msg) = validate_safe_map_name(name) {
                            return Ok(err_text(msg));
                        }
                        validated_name.get_or_insert_with(|| name.trim().to_string());
                    }
                }
            }
            Some(PathBuf::from(p))
        }
        (None, None) => None,
    };

    let default_stem = validated_name.as_deref().unwrap_or("map");
    let out_path = match fresh_dir(cfg, opt_str(args, "output").as_deref(), next_seq(), |n| {
        format!("maps/{default_stem}-{n}")
    }) {
        Ok(p) => p,
        Err(e) => return Ok(err_text(format!("{e:#}"))),
    };

    let mut cmd = vec![
        "--json".into(),
        "build-map".into(),
        format!("--output={}", out_path.display()),
    ];
    if let Some(s) = &starter {
        cmd.push(format!("--starter={s}"));
    } else if let Some(p) = &project_path {
        cmd.push("--".into());
        cmd.push(p.display().to_string());
    }

    // `build-map` reads `--game ut99|ut2004` via global `cli.game`.
    let mut map_ue = ue.clone();
    if let Some(g) = opt_str(args, "game") {
        map_ue.game = Some(g);
    }
    run_and_format(&cmd, &map_ue, cfg)
}

fn handle_print(
    args: &Value,
    ue: &UeGlobalOpts,
    cfg: &McpConfig,
) -> Result<Value, ToolDispatchError> {
    let list_anims = opt_bool(args, "list_anims")?;
    let input: PathBuf = match (opt_json(args, "recipe_json"), opt_str(args, "input")) {
        (Some(val), _) => match write_temp_json(cfg, "print-recipe", val) {
            Ok(p) => p,
            Err(e) => return Ok(err_text(format!("{e:#}"))),
        },
        (None, Some(p)) => PathBuf::from(p),
        (None, None) => {
            return Err(ToolDispatchError::InvalidParams(
                "provide `input` or `recipe_json`".into(),
            ));
        }
    };

    let mut cmd = vec!["--json".into(), "print".into()];
    push_flag_str(&mut cmd, args, "asset", "--asset");
    for skin in str_array(args, "skins") {
        if skin.starts_with('-') {
            return Ok(err_text(format!(
                "invalid skin `{skin}`: paths in `skins` cannot start with `-`"
            )));
        }
        cmd.push(format!("--skins={skin}"));
    }
    for s in str_array(args, "search") {
        cmd.push(format!("--search={s}"));
    }
    push_flag_str(&mut cmd, args, "anim", "--anim");
    push_flag_num(&mut cmd, args, "frame", "--frame");
    push_flag_num(&mut cmd, args, "time", "--time");
    push_flag_num(&mut cmd, args, "height", "--height");
    push_flag_num(&mut cmd, args, "longest", "--longest");
    push_flag_str(&mut cmd, args, "scale", "--scale");
    push_flag_str(&mut cmd, args, "base", "--base");
    push_flag_num(&mut cmd, args, "base_height", "--base-height");
    push_flag_num(&mut cmd, args, "base_size", "--base-size");
    push_flag_str(&mut cmd, args, "solid", "--solid");
    push_flag_num(&mut cmd, args, "detail", "--detail");
    push_flag_num(&mut cmd, args, "thicken", "--thicken");
    push_flag_num(&mut cmd, args, "min_wall", "--min-wall");
    push_flag_str(&mut cmd, args, "split", "--split");
    push_flag_str(&mut cmd, args, "bed", "--bed");
    for c in str_array(args, "cut") {
        cmd.push(format!("--cut={c}"));
    }
    push_flag_str(&mut cmd, args, "color", "--color");
    let mut reserved = None;
    if list_anims {
        cmd.push("--list-anims".into());
    } else {
        let requested = opt_str(args, "output");
        let path = match numbered_output(cfg, requested.as_deref(), NumberedOutput::Print) {
            Ok(p) => p,
            Err(e) => return Ok(err_text(format!("{e:#}"))),
        };
        cmd.push(format!("--output={}", path.display()));
        if requested.is_none() {
            reserved = Some(path);
        }
    }
    cmd.push("--".into());
    cmd.push(input.display().to_string());

    let reply = run_and_format(&cmd, ue, cfg);
    // A failed print can leave the empty reservation behind.
    if let Some(path) = reserved.filter(|p| p.metadata().is_ok_and(|m| m.len() == 0)) {
        let _ = std::fs::remove_file(path);
    }
    reply
}

fn handle_batch(
    args: &Value,
    ue: &UeGlobalOpts,
    cfg: &McpConfig,
) -> Result<Value, ToolDispatchError> {
    let check = opt_bool(args, "check")?;
    let dir = req_str(args, "dir")?;
    let stem = file_stem_or(dir, "batch");
    let out_path = match fresh_dir(cfg, opt_str(args, "output").as_deref(), next_seq(), |n| {
        format!("batch/{stem}-{n}")
    }) {
        Ok(p) => p,
        Err(e) => return Ok(err_text(format!("{e:#}"))),
    };
    let mut cmd = vec![
        "--json".into(),
        "batch".into(),
        format!("--output={}", out_path.display()),
    ];
    if check {
        cmd.push("--check".into());
    }
    for s in str_array(args, "search") {
        cmd.push(format!("--search={s}"));
    }
    push_flag_num(&mut cmd, args, "jobs", "--jobs");
    push_flag_num(&mut cmd, args, "timeout", "--timeout");
    cmd.push("--".into());
    cmd.push(dir.into());
    run_and_format(&cmd, ue, cfg)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn output_config(label: &str) -> McpConfig {
        let output_dir =
            std::env::temp_dir().join(format!("unrealizer-mcp-{label}-{}", std::process::id()));
        std::fs::create_dir(&output_dir).unwrap();
        McpConfig {
            ue: Default::default(),
            output_dir,
            allow_write_anywhere: false,
            allow_install: false,
            timeout: std::time::Duration::from_secs(5),
        }
    }

    #[test]
    fn texture_folders_keep_same_stem_exports_separate() {
        let cfg = output_config("texture-all");
        let first = texture_output(&cfg, None, "A/Shared.utx", true).unwrap();
        assert_eq!(first, cfg.output_dir.join("textures/Shared"));
        std::fs::create_dir(&first).unwrap();
        std::fs::write(first.join("Logo.png"), b"first").unwrap();
        let second = texture_output(&cfg, None, "B/Shared.utx", true).unwrap();
        assert_eq!(second, cfg.output_dir.join("textures/Shared-2"));
        assert_eq!(std::fs::read(first.join("Logo.png")).unwrap(), b"first");
        std::fs::remove_dir_all(cfg.output_dir).unwrap();
    }

    #[test]
    fn texture_defaults_skip_orphaned_faces_and_layers() {
        let cfg = output_config("faces");
        let dir = cfg.output_dir.join("textures");
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("Sky-1_face1.png"), b"face").unwrap();
        std::fs::write(dir.join("Sky-2_layer1.png"), b"layer").unwrap();
        let path = fresh_output(&cfg, None, 1, true, |n| format!("textures/Sky-{n}.png")).unwrap();
        assert_eq!(path, dir.join("Sky-3.png"));
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(dir.join("missing"), &path).unwrap();
            let next =
                fresh_output(&cfg, None, 3, true, |n| format!("textures/Sky-{n}.png")).unwrap();
            assert_eq!(next, dir.join("Sky-4.png"));
        }
        std::fs::remove_dir_all(cfg.output_dir).unwrap();
    }

    #[test]
    fn mix_preview_uses_newest_gltf() {
        let cfg = output_config("preview");
        let dir = &cfg.output_dir;
        for name in ["First.gltf", "Second.gltf"] {
            std::fs::write(dir.join(name), b"mesh").unwrap();
        }
        let mut files = std::fs::read_dir(dir).unwrap();
        let old = files.next().unwrap().unwrap().path();
        let new = files.next().unwrap().unwrap().path();
        std::fs::File::options()
            .write(true)
            .open(old)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000))
            .unwrap();
        assert_eq!(newest_gltf(dir), Some(new));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn render_movie_and_sound_defaults_skip_old_files() {
        let cfg = output_config("media");
        for (base, ext, saved) in [
            ("renders/render-Hero-", ".png", ".png"),
            ("movies/frame-Test.movie-", ".png", ".png"),
            ("movies/Test.movie-", ".mp4", ".mp4"),
            ("sounds/Track_", ".wav", ".wav"),
            ("sounds/Raw_", "", ".opus"),
        ] {
            let old = cfg.output_dir.join(format!("{base}1{saved}"));
            std::fs::create_dir_all(old.parent().unwrap()).unwrap();
            std::fs::write(&old, b"keep").unwrap();
            let path = fresh_output(&cfg, None, 1, !ext.is_empty(), |n| {
                format!("{base}{n}{ext}")
            })
            .unwrap();
            assert_eq!(path, cfg.output_dir.join(format!("{base}2{ext}")));
            assert_eq!(std::fs::read(old).unwrap(), b"keep");
        }
        std::fs::remove_dir_all(cfg.output_dir).unwrap();
    }

    #[test]
    fn default_folders_keep_the_plain_name_until_it_is_used() {
        let cfg = output_config("plain-folder");
        let base = "unpacked/Content";
        let plain = cfg.output_dir.join(base);
        for other in ["Content_DLC", "Content.v2", "Content-old"] {
            std::fs::create_dir_all(cfg.output_dir.join("unpacked").join(other)).unwrap();
        }
        assert_eq!(fresh_folder(&cfg, None, base).unwrap(), plain);
        // A failed call can leave an empty folder; it must not use up the name.
        std::fs::create_dir(&plain).unwrap();
        assert_eq!(fresh_folder(&cfg, None, base).unwrap(), plain);
        std::fs::remove_dir_all(cfg.output_dir).unwrap();
    }

    #[test]
    fn default_build_folders_skip_previous_sessions() {
        let cfg = output_config("builds");
        for base in [
            "maps/DM-Arena-",
            "converted/A_gltf_",
            "ut2004-ports/A_",
            "viewer-export-",
        ] {
            let old = cfg.output_dir.join(format!("{base}1"));
            std::fs::create_dir_all(&old).unwrap();
            std::fs::write(old.join("old.txt"), b"old").unwrap();
            let path = fresh_dir(&cfg, None, 1, |n| format!("{base}{n}")).unwrap();
            assert_eq!(path, cfg.output_dir.join(format!("{base}2")));
        }
        std::fs::remove_dir_all(cfg.output_dir).unwrap();
    }

    #[test]
    fn script_defaults_keep_existing_classes() {
        let cfg = output_config("scripts");
        let old = cfg.output_dir.join("scripts/Engine/Engine/Classes");
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("Actor.uc"), b"original").unwrap();
        let path = fresh_folder(&cfg, None, "scripts/Engine").unwrap();
        assert_eq!(path, cfg.output_dir.join("scripts/Engine-2"));
        std::fs::remove_dir_all(cfg.output_dir).unwrap();
    }

    #[test]
    fn batch_defaults_exclude_stale_outputs() {
        let cfg = output_config("batch-exports");
        let old = cfg.output_dir.join("batch/Game-1");
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("removed.png"), b"old").unwrap();
        let path = fresh_dir(&cfg, None, 1, |n| format!("batch/Game-{n}")).unwrap();
        assert_eq!(path, cfg.output_dir.join("batch/Game-2"));
        assert!(!path.join("removed.png").exists());
        std::fs::remove_dir_all(cfg.output_dir).unwrap();
    }

    #[test]
    fn unpack_defaults_skip_existing_folders_but_allow_explicit_reuse() {
        let cfg = output_config("unpack");
        let base = "unpacked/Content";
        let old = cfg.output_dir.join(base);
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("Logo.uasset"), b"old").unwrap();
        assert_eq!(
            fresh_folder(&cfg, None, base).unwrap(),
            cfg.output_dir.join("unpacked/Content-2")
        );
        assert_eq!(fresh_folder(&cfg, Some(base), base).unwrap(), old);
        std::fs::remove_dir_all(cfg.output_dir).unwrap();
    }

    #[test]
    fn ue45_conversion_creates_output_parent() {
        let cfg = output_config("ue45");
        let mut pkg = unrealizer_core::convert::write::ConvertedPackage::new("ue45", "A.utx");
        pkg.body_bytes = b"test".to_vec();
        for output in [None, Some("nested/A.uasset")] {
            let path = convert_output(&cfg, output, "A", "ue45").unwrap();
            pkg.write_to(&path).unwrap();
            assert_eq!(std::fs::read(path).unwrap(), b"test");
        }
        std::fs::remove_dir_all(cfg.output_dir).unwrap();
    }

    #[test]
    fn default_texture_output_creates_parent_on_first_use() {
        let cfg = output_config("texture");
        let path = texture_output(&cfg, None, "Glands.utx", false).unwrap();
        assert_eq!(path.parent().unwrap(), cfg.output_dir.join("textures"));
        std::fs::write(path, b"png").unwrap();
        std::fs::remove_dir_all(cfg.output_dir).unwrap();
    }

    #[test]
    fn default_outputs_skip_previous_session_files() {
        let cfg = output_config("restart");
        let old_mix = cfg.output_dir.join("mixes/mix-1");
        std::fs::create_dir_all(&old_mix).unwrap();
        std::fs::write(old_mix.join("old.gltf"), b"old").unwrap();
        std::fs::create_dir(cfg.output_dir.join("print")).unwrap();
        let old_print = cfg.output_dir.join("print/model-1.3mf");
        std::fs::write(&old_print, b"old").unwrap();

        let mix = numbered_output(&cfg, None, NumberedOutput::Mix).unwrap();
        assert_eq!(mix, cfg.output_dir.join("mixes/mix-2"));
        assert!(newest_gltf(&mix).is_none());
        let model = numbered_output(&cfg, None, NumberedOutput::Print).unwrap();
        assert_eq!(model, cfg.output_dir.join("print/model-2.3mf"));
        assert_eq!(std::fs::read(old_print).unwrap(), b"old");
        std::fs::remove_dir_all(cfg.output_dir).unwrap();
    }

    #[test]
    fn render_tools_advertise_writes() {
        // Each writes a new file or folder per call when `output` is omitted.
        let tools = list_tools();
        for name in [
            "render",
            "movie_frame",
            "movie_render",
            "export_texture",
            "convert",
            "export_sound",
            "mix",
            "build_map",
            "print",
            "batch",
            "script_extract",
            "unpack",
            "port_ut2004",
        ] {
            let tool = tools
                .as_array()
                .unwrap()
                .iter()
                .find(|t| t["name"] == format!("unrealizer_{name}"))
                .unwrap();
            assert_eq!(tool["annotations"]["readOnlyHint"], false, "{name}");
            assert_eq!(tool["annotations"]["idempotentHint"], false, "{name}");
        }
    }

    #[test]
    fn invalid_flags_are_rejected_before_writing() {
        let cfg = output_config("bad-bool");
        for bad in [json!("true"), json!(1), json!([])] {
            for (name, args) in [
                ("unrealizer_batch", json!({"dir":"Game","check":bad})),
                (
                    "unrealizer_verify_ut2004",
                    json!({"package":"A.u","strict":bad}),
                ),
                (
                    "unrealizer_print",
                    json!({"recipe_json":{},"list_anims":bad}),
                ),
            ] {
                assert!(matches!(
                    call_tool(name, args, &cfg),
                    Err(ToolDispatchError::InvalidParams(_))
                ));
            }
        }
        assert!(opt_bool(&json!({"check":true}), "check").unwrap());
        assert!(!opt_bool(&json!({}), "check").unwrap());
        assert!(!opt_bool(&json!({"check":null}), "check").unwrap());
        assert!(cfg.output_dir.read_dir().unwrap().next().is_none());
        std::fs::remove_dir_all(cfg.output_dir).unwrap();
    }

    #[test]
    fn conflicting_map_inputs_are_rejected_before_staging() {
        let cfg = output_config("conflicts");
        for args in [
            json!({"starter":"A", "project_path":"B.json"}),
            json!({"starter":"A", "project_json":{}}),
            json!({"project_path":"B.json", "project_json":{}}),
            json!({"starter":"A", "project_path":"B.json", "project_json":{}}),
        ] {
            assert!(matches!(
                call_tool("unrealizer_build_map", args, &cfg),
                Err(ToolDispatchError::InvalidParams(_))
            ));
        }
        assert!(cfg.output_dir.read_dir().unwrap().next().is_none());
        std::fs::remove_dir_all(cfg.output_dir).unwrap();
    }

    #[test]
    fn successful_json_keeps_warnings_separate() {
        let reply = format_run(RunOutput {
            status_code: 0,
            timed_out: false,
            stdout: r#"{"ok":true}"#.into(),
            stderr: "progress\nwarning: --anim ignored\n".into(),
        });
        assert_eq!(reply["isError"], false);
        assert_eq!(reply["content"][0]["text"], r#"{"ok":true}"#);
        assert_eq!(reply["content"][1]["text"], "warning: --anim ignored");
    }

    #[test]
    fn preview_failures_keep_mix_report_and_reason() {
        let cfg = output_config("failed-preview");
        let render = |status_code, timed_out| {
            preview_image(
                RunOutput {
                    status_code,
                    timed_out,
                    stdout: String::new(),
                    stderr: "bad destination".into(),
                },
                &cfg.output_dir.join("missing.png"),
            )
        };
        for (result, reason) in [
            (Err(anyhow::anyhow!("spawn failed")), "spawn failed"),
            (render(1, false), "bad destination"),
            (render(-1, true), "timed out"),
            (render(0, false), "missing.png"),
        ] {
            let reply = mix_reply("report", Some(result));
            assert_eq!(reply["isError"], false);
            assert_eq!(reply["content"][0]["text"], "report");
            let note = reply["content"][1]["text"].as_str().unwrap();
            assert!(note.contains("preview failed") && note.contains(reason));
        }
        std::fs::remove_dir_all(cfg.output_dir).unwrap();
    }

    #[test]
    fn oversized_texture_reports_saved_path_and_cap() {
        let cfg = output_config("large-png");
        let path = cfg.output_dir.join("large.png");
        std::fs::File::create_new(&path)
            .unwrap()
            .set_len(16 * 1024 * 1024 + 1)
            .unwrap();
        let reply = texture_reply(&path, true, "saved");
        assert_eq!(reply["isError"], false);
        let text = reply["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("large.png") && text.contains("byte cap"));
        std::fs::remove_dir_all(cfg.output_dir).unwrap();
    }

    #[test]
    fn non_png_render_omits_inline_image() {
        let cfg = output_config("tga");
        let path = cfg.output_dir.join("shot.tga");
        std::fs::write(&path, [0u8; 18]).unwrap();
        let reply = render_reply(&path, true, "saved".into());
        assert_eq!(reply["isError"], false);
        assert_eq!(reply["content"].as_array().unwrap().len(), 1);
        assert_eq!(reply["content"][0]["type"], "text");
        assert!(reply["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("omitted"));
        assert_eq!(std::fs::read(path).unwrap(), [0; 18]);
        std::fs::remove_dir_all(cfg.output_dir).unwrap();
    }

    #[test]
    fn opt_json_treats_explicit_null_as_absent_so_path_fallbacks_work() {
        let args = json!({
            "recipe_json": null,
            "project_json": null,
            "recipe_path": "hero.recipe.json"
        });
        assert!(opt_json(&args, "recipe_json").is_none());
        assert!(opt_json(&args, "project_json").is_none());
        assert_eq!(
            opt_str(&args, "recipe_path").as_deref(),
            Some("hero.recipe.json")
        );
        let obj = json!({ "recipe_json": { "name": "Ok" } });
        assert!(opt_json(&obj, "recipe_json").is_some());
    }

    #[test]
    fn default_sound_output_name_omits_ogg_for_single_non_wav_exports() {
        let raw_single = default_sound_output_name("SW_Jam.VO.uasset", false, false, 7);
        assert_eq!(raw_single, "sounds/SW_Jam_VO_7");
        assert!(Path::new(&raw_single).extension().is_none());

        let wav_single = default_sound_output_name("SW_Jam.VO.uasset", false, true, 8);
        assert_eq!(wav_single, "sounds/SW_Jam_VO_8.wav");

        let all_dir = default_sound_output_name("SW_Jam.VO.uasset", true, false, 9);
        assert_eq!(all_dir, "sounds/SW_Jam_VO_9");
    }

    #[test]
    fn convert_tool_schema_and_validation_cover_bake_skeletal_options() {
        let tools = list_tools();
        let convert = tools
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == "unrealizer_convert")
            .expect("unrealizer_convert tool missing");
        let props = convert["inputSchema"]["properties"].as_object().unwrap();
        assert!(props.contains_key("bake_skeletal"));
        assert!(props.contains_key("ref_rig"));
        assert!(props.contains_key("max_bones"));

        let cfg = McpConfig {
            ue: Default::default(),
            output_dir: std::env::temp_dir().join("unrealizer-mcp-convert-test"),
            allow_write_anywhere: false,
            allow_install: false,
            timeout: std::time::Duration::from_secs(5),
        };

        let bad_preset = call_tool(
            "unrealizer_convert",
            json!({
                "source": "Botpack.u",
                "bake_skeletal": "ultra"
            }),
            &cfg,
        );
        assert!(matches!(
            bad_preset,
            Err(ToolDispatchError::InvalidParams(_))
        ));

        let bad_max_bones = call_tool(
            "unrealizer_convert",
            json!({
                "source": "Botpack.u",
                "bake_skeletal": "high-fidelity",
                "max_bones": 0
            }),
            &cfg,
        );
        assert!(matches!(
            bad_max_bones,
            Err(ToolDispatchError::InvalidParams(_))
        ));

        let bad_max_bones_high = call_tool(
            "unrealizer_convert",
            json!({
                "source": "Botpack.u",
                "bake_skeletal": "high-fidelity",
                "max_bones": 257
            }),
            &cfg,
        );
        assert!(matches!(
            bad_max_bones_high,
            Err(ToolDispatchError::InvalidParams(_))
        ));
    }
}
