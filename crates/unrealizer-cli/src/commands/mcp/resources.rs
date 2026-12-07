// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Read-only MCP resources exposing detected game installs, engine support, and schemas.

use std::path::PathBuf;

use serde_json::{json, Value};
use unrealizer_core::games::catalog::CATALOG;
use unrealizer_core::games::{default_steam_roots, detect_installs, plan_character_install};

pub fn list_resources() -> Value {
    json!([
        {
            "uri": "unrealizer://games",
            "name": "Detected Unreal Game Installs",
            "description": "Steam and local Unreal game installs detected on this machine, with character install readiness.",
            "mimeType": "application/json"
        },
        {
            "uri": "unrealizer://support",
            "name": "Unrealizer Engine & Game Support Matrix",
            "description": "Structured JSON summary of supported Unreal Engine generations (UE1-UE5) and console editions.",
            "mimeType": "application/json"
        },
        {
            "uri": "unrealizer://recipes/schema",
            "name": "Character & Weapon Mixer Recipe Guide",
            "description": "Field reference and working examples for Unrealizer character and weapon .recipe.json files.",
            "mimeType": "text/markdown"
        },
        {
            "uri": "unrealizer://map-builder/schema",
            "name": "Map Builder Project Schema",
            "description": "Field reference and example .map.json for building UT99/UT2004 .t3d and glTF arenas.",
            "mimeType": "text/markdown"
        },
        {
            "uri": "unrealizer://viewer/state",
            "name": "Live 3D Viewer State",
            "description": "Live snapshot of the running unrealizer-viewer window (loaded mesh, material slots, animations, camera, render settings).",
            "mimeType": "application/json"
        }
    ])
}

pub fn read_resource(uri: &str) -> Result<Value, String> {
    match uri {
        "unrealizer://games" => {
            let home = std::env::var_os("HOME")
                .or_else(|| std::env::var_os("USERPROFILE"))
                .map(PathBuf::from)
                .unwrap_or_default();
            let installs = detect_installs(&default_steam_roots(&home), &[]);
            let plans: Vec<_> = installs
                .iter()
                .map(|i| plan_character_install(i, "MyCharacter"))
                .collect();
            let text = serde_json::to_string_pretty(&plans).map_err(|e| e.to_string())?;
            Ok(json!([{
                "uri": uri,
                "mimeType": "application/json",
                "text": text
            }]))
        }
        "unrealizer://support" => {
            let text = serde_json::to_string_pretty(CATALOG).map_err(|e| e.to_string())?;
            Ok(json!([{
                "uri": uri,
                "mimeType": "application/json",
                "text": text
            }]))
        }
        "unrealizer://recipes/schema" => Ok(json!([{
            "uri": uri,
            "mimeType": "text/markdown",
            "text": RECIPES_GUIDE
        }])),
        "unrealizer://map-builder/schema" => Ok(json!([{
            "uri": uri,
            "mimeType": "text/markdown",
            "text": MAP_BUILDER_GUIDE
        }])),
        "unrealizer://viewer/state" => Ok(json!([{
            "uri": uri,
            "mimeType": "application/json",
            "text": super::viewer_tools::read_viewer_state_json()
        }])),
        other => Err(format!("Unknown resource URI: `{other}`")),
    }
}

const RECIPES_GUIDE: &str = r#"# Unrealizer Mixer Recipes (`unrealizer_recipe` v1)

Both character and weapon mixes accept either a bare recipe object or the shareable v1 wrapper (`unrealizer_recipe: 1`).
Portable paths use `<game>:<path_inside_game>` (for example `ut2004:Animations/HumanFemaleA.ukx`, `ut99:System/UPak.u`, `ut3:...`) plus `meta.games`.

## Character Recipe Regions
`head`, `torso`, `hips`, `left_arm`, `right_arm`, `left_hand`, `right_hand`, `left_leg`, `right_leg`, `left_foot`, `right_foot`.

```json
{
  "unrealizer_recipe": 1,
  "kind": "character",
  "meta": {
    "title": "Night Merc",
    "games": ["ut2004"]
  },
  "recipe": {
    "name": "NightMerc",
    "base": "merc",
    "parts": [
      { "source": "egypt", "regions": ["head"] },
      { "source": "night", "regions": ["left_arm", "right_arm", "left_hand", "right_hand"] }
    ],
    "sources": {
      "merc":  { "package": "ut2004:Animations/HumanFemaleA.ukx", "asset": "MercFemaleB", "skins": ["ut2004:Textures/PlayerSkins.utx"] },
      "egypt": { "package": "ut2004:Animations/HumanFemaleA.ukx", "asset": "EgyptFemaleA", "skins": ["ut2004:Textures/PlayerSkins.utx"] },
      "night": { "package": "ut2004:Animations/HumanFemaleA.ukx", "asset": "NightFemaleA", "skins": ["ut2004:Textures/PlayerSkins.utx"] }
    }
  }
}
```

## Weapon Recipe Parts
`body`, `barrel`, `stock`, `scope`, `grip`, `magazine`, `hands`.

```json
{
  "unrealizer_recipe": 1,
  "kind": "weapon",
  "meta": {
    "title": "Rocket CAR",
    "games": ["ut99"]
  },
  "recipe": {
    "kind": "weapon",
    "name": "RocketCAR",
    "base": "car",
    "parts": [
      { "source": "rl", "parts": ["barrel"] },
      { "source": "gl", "parts": ["stock"], "scale": 1.0 }
    ],
    "remove": ["scope"],
    "fire_modes": [
      { "mode": "primary", "projectile": "rocket", "overrides": { "damage": 120 } },
      { "mode": "alt", "projectile": "grenade" }
    ],
    "sources": {
      "car": { "package": "ut99:System/UPak.u", "class": "CARifle" },
      "rl":  { "package": "ut99:System/UPak.u", "class": "RocketLauncher" },
      "gl":  { "package": "ut99:System/UPak.u", "asset": "GL1st" }
    },
    "projectiles": {
      "rocket":  { "package": "ut99:System/UPak.u", "class": "UPakRocket" },
      "grenade": { "package": "ut99:System/UPak.u", "class": "GLGrenade" }
    }
  }
}
```
"#;

const MAP_BUILDER_GUIDE: &str = r#"# Unrealizer Map Builder Project (`.map.json`)

Unreal worlds start solid (`csg: "subtract"` carves playable rooms; default solid brushes add blocks, pillars, ramps, or stairs).
Units are Unreal units (Z up); rotation is `[pitch, yaw, roll]` in degrees.
`game` is `"ut99"` or `"ut2004"`. Map prefixes select gametype (`DM-`, `CTF-`, `ONS-`, etc.).

Pickup ids: `health_vial`, `health_pack`, `health_keg`, `armor_small`, `armor_big`, `shield_belt`, `damage_amp`,
`assault`, `bio`, `shock`, `link`, `minigun`, `flak`, `rocket`, `sniper`, `ripper`, `redeemer`, and `<weapon>_ammo`.

```json
{
  "name": "DM-AgentArena",
  "title": "Agent Arena",
  "game": "ut2004",
  "items": [
    { "type": "brush", "shape": { "shape": "box", "x": 2048, "y": 2048, "z": 768 }, "csg": "subtract", "location": [0, 0, 384] },
    { "type": "brush", "shape": { "shape": "stairs", "steps": 8, "width": 256, "step_depth": 32, "step_height": 16 }, "location": [0, -512, 64] },
    { "type": "player_start", "location": [0, 0, 64], "rotation": [0, 90, 0] },
    { "type": "light", "location": [0, 0, 600], "radius": 64, "brightness": 160 },
    { "type": "pickup", "pickup": "flak", "location": [200, 0, 40] }
  ]
}
```
"#;
