// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Reusable MCP prompts guiding AI workflows across character/weapon mixing, asset conversion, and map building.

use serde_json::{json, Value};

pub fn list_prompts() -> Value {
    json!([
        {
            "name": "kitbash-character",
            "description": "Design, build, validate, and visually inspect a cross-game mixed character using Unrealizer.",
            "arguments": [
                {
                    "name": "concept",
                    "description": "Character idea (e.g. 'UT2004 Merc torso with UT3 Krall head')",
                    "required": true
                }
            ]
        },
        {
            "name": "kitbash-weapon",
            "description": "Inspect donor weapons, assemble a mixed weapon + projectile recipe, and render a preview.",
            "arguments": [
                {
                    "name": "concept",
                    "description": "Weapon concept (e.g. 'Eightball barrel on Shock Rifle body')",
                    "required": true
                }
            ]
        },
        {
            "name": "inspect-and-convert",
            "description": "Inspect an Unreal package, folder, or archive and convert an asset cleanly.",
            "arguments": [
                {
                    "name": "path",
                    "description": "Path to package, directory, .pak, .utoc, .umod, or .psk",
                    "required": true
                }
            ]
        },
        {
            "name": "build-arena-map",
            "description": "Design a playable UT99 or UT2004 arena (.t3d + glTF) and preview it.",
            "arguments": [
                {
                    "name": "concept",
                    "description": "Arena description and game target (ut99 or ut2004)",
                    "required": true
                }
            ]
        },
        {
            "name": "live-viewer-lookdev",
            "description": "Open an asset in the live 3D viewer, test material/skin swaps or animation poses interactively, and inspect viewport screenshots.",
            "arguments": [
                {
                    "name": "path",
                    "description": "Path to package, archive, .gltf/.glb, or .3d mesh",
                    "required": true
                }
            ]
        }
    ])
}

pub fn get_prompt(name: &str, args: &Value) -> Result<Value, String> {
    let arg_str = |key: &str, fallback: &str| -> String {
        args.get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(fallback)
            .to_string()
    };

    match name {
        "kitbash-character" => {
            let concept = arg_str("concept", "a cross-engine Unreal character mix");
            Ok(json!({
                "description": "Guided cross-engine character kitbash workflow",
                "messages": [{
                    "role": "user",
                    "content": {
                        "type": "text",
                        "text": format!(
                            "Build this character using Unrealizer MCP: {concept}.\n\
                            1. Call `unrealizer_games` to see installed games on this computer.\n\
                            2. Read resource `unrealizer://recipes/schema` to check the exact character recipe fields.\n\
                            3. Use `unrealizer_scan` and `unrealizer_browse` on character/skin packages to verify exact mesh and skin export names.\n\
                            4. Validate with `unrealizer_recipe_check` (inline `recipe_json`), then run `unrealizer_mix` with `render_preview: true`.\n\
                            5. Inspect the returned PNG preview image and adjust regions or skin packages if anything looks wrong."
                        )
                    }
                }]
            }))
        }
        "kitbash-weapon" => {
            let concept = arg_str("concept", "a mixed Unreal weapon with custom fire modes");
            Ok(json!({
                "description": "Guided weapon part mixer workflow",
                "messages": [{
                    "role": "user",
                    "content": {
                        "type": "text",
                        "text": format!(
                            "Build this weapon using Unrealizer MCP: {concept}.\n\
                            1. Call `unrealizer_games` and read `unrealizer://recipes/schema`.\n\
                            2. Inspect candidate weapon packages with `unrealizer_scan` and `unrealizer_weapon_info` to see how parts split.\n\
                            3. Validate the weapon `recipe_json` via `unrealizer_recipe_check`.\n\
                            4. Run `unrealizer_mix` with `render_preview: true` and verify the output glTF + PNG preview."
                        )
                    }
                }]
            }))
        }
        "inspect-and-convert" => {
            let path = arg_str("path", "<path>");
            Ok(json!({
                "description": "Scan and convert an Unreal package or archive",
                "messages": [{
                    "role": "user",
                    "content": {
                        "type": "text",
                        "text": format!(
                            "Inspect `{path}` with `unrealizer_scan` (and `unrealizer_unpack_list` if it is a `.pak`/`.utoc` folder). \
                            Use `unrealizer_browse` or `unrealizer_list` if specific export names are needed, convert the requested assets with `unrealizer_convert` / `unrealizer_export_texture` / `unrealizer_export_sound`, and render a quick visual check with `unrealizer_render` if converting a 3D model."
                        )
                    }
                }]
            }))
        }
        "build-arena-map" => {
            let concept = arg_str("concept", "a small UT2004 deathmatch arena");
            Ok(json!({
                "description": "Design and export a playable UnrealEd .t3d + glTF map",
                "messages": [{
                    "role": "user",
                    "content": {
                        "type": "text",
                        "text": format!(
                            "Design this Unreal map using Unrealizer MCP: {concept}.\n\
                            1. Read `unrealizer://map-builder/schema` for brush, light, player_start, pickup, and mesh syntax.\n\
                            2. Keep UT99/UT2004 world rules in mind: start by carving room brushes with `csg: \"subtract\"`, add solid ramps/stairs/pillars, and ensure at least one player start and light.\n\
                            3. Run `unrealizer_build_map` with inline `project_json`, check any returned warnings, and optionally render the output `.gltf` with `unrealizer_render`."
                        )
                    }
                }]
            }))
        }
        "live-viewer-lookdev" => {
            let path = arg_str("path", "<path>");
            Ok(json!({
                "description": "Interactive 3D viewer inspection, material look-dev, animation posing, and screenshot capture",
                "messages": [{
                    "role": "user",
                    "content": {
                        "type": "text",
                        "text": format!(
                            "Inspect `{path}` interactively inside the live 3D viewer:\n\
                            1. Call `unrealizer_viewer_open` with `{path}` (plus `object` if picking an export inside a multi-asset package) to open and frame the model in `unrealizer-viewer`.\n\
                            2. Check the returned material slots and animation list (or call `unrealizer_viewer_status`).\n\
                            3. Try `unrealizer_viewer_set_material` to swap skins/shaders or tune roughness/metallic/emissive, `unrealizer_viewer_animation` to scrub a pose or play an animation, and `unrealizer_viewer_camera` + `unrealizer_viewer_view` to frame key angles or inspect Clay/Wireframe/Normals shading.\n\
                            4. Capture screenshots via `unrealizer_viewer_screenshot` at any step to visually verify the live viewport."
                        )
                    }
                }]
            }))
        }
        other => Err(format!("Unknown prompt `{other}`")),
    }
}
