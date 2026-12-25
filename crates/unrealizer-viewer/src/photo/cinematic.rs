// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Cinematic character rendering helpers: AgX view transform, physical camera
//! depth-of-field parameters, auto eye/head focus targeting, half-float
//! decoding, and automatic character material classification (skin SSS, hard
//! surface/armor clear coat, and eyes/cornea).

use glam::Vec3;
use serde::{Deserialize, Serialize};

use super::Shot;
use crate::camera::OrbitCamera;
use crate::scene::{Scene, ViewMaterial};
use unrealizer_core::games::catalog::Title;
use unrealizer_core::ir::scale::{
    meters_per_uu_for_title, METERS_PER_UU_UE1_UE2, METERS_PER_UU_UE3, METERS_PER_UU_UE45,
};

/// Convert an IEEE-754 binary16 (`f16`) bit pattern to `f32`.
///
/// NaN clamps to `0.0` so stray shader singularities cannot poison bloom or
/// tone-mapping passes; `±Inf` clamps to `±65504.0` (max finite binary16) so
/// ultra-bright catchlights never turn into black dots.
pub fn f16_to_f32(bits: u16) -> f32 {
    let sign = ((bits & 0x8000) as u32) << 16;
    let exp = (bits >> 10) & 0x1f;
    let mant = (bits & 0x03ff) as u32;
    let f = if exp == 0 {
        if mant == 0 {
            f32::from_bits(sign)
        } else {
            let mut e = 127i32 - 14;
            let mut m = mant;
            while (m & 0x0400) == 0 {
                m <<= 1;
                e -= 1;
            }
            m &= 0x03ff;
            f32::from_bits(sign | ((e as u32) << 23) | (m << 13))
        }
    } else if exp == 0x1f {
        if mant == 0 {
            if sign != 0 {
                -65504.0
            } else {
                65504.0
            }
        } else {
            0.0
        }
    } else {
        let e = (exp as i32 - 15 + 127) as u32;
        f32::from_bits(sign | (e << 23) | (mant << 13))
    };
    if f.is_finite() {
        f
    } else {
        0.0
    }
}

/// Effective 35 mm full-frame focal length implied by an [`OrbitCamera`]'s
/// vertical FOV (`2 * atan(12 / focal_mm)`).
pub fn effective_focal_mm(camera: &OrbitCamera) -> f32 {
    12.0 / (camera.fov_y * 0.5).tan().clamp(0.01, 3.0)
}

/// View transform / tone mapper applied to linear HDR renders.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ToneMap {
    /// Narkowicz ACES filmic fit (Unreal's classic default and Photo Mode's
    /// original curve).
    #[default]
    Aces,
    /// Troy Sobotka's AgX view transform with a medium-high contrast look:
    /// rolls highlights softly and preserves saturated skin & emissive hues.
    Agx,
    /// AgX with a punchier high-contrast look for moody studio lighting.
    AgxHigh,
}

impl ToneMap {
    pub const ALL: [ToneMap; 3] = [ToneMap::Agx, ToneMap::AgxHigh, ToneMap::Aces];

    pub fn label(self) -> &'static str {
        match self {
            ToneMap::Aces => "ACES Filmic",
            ToneMap::Agx => "AgX Medium-High",
            ToneMap::AgxHigh => "AgX High Contrast",
        }
    }
}

/// Troy Sobotka's AgX view transform (`Rec.709` linear -> sRGB `0..1`).
///
/// Uses the standard 6th-order polynomial contrast approximation after log2
/// shaper encoding and inset/outset gamut compression matrices.
pub fn agx_tonemap(linear_rgb: [f32; 3], high_contrast: bool) -> [f32; 3] {
    // Row-major inset matrix: pulls bright primaries inward before compression
    // so highlights desaturate naturally toward white instead of skewing hue.
    const INSET: [[f32; 3]; 3] = [
        [0.842_479_06, 0.078_433_6, 0.079_223_75],
        [0.042_328_24, 0.878_468_64, 0.079_166_13],
        [0.042_375_65, 0.078_433_6, 0.879_143],
    ];
    const OUTSET: [[f32; 3]; 3] = [
        [1.196_879, -0.098_020_88, -0.099_029_74],
        [-0.052_896_85, 1.151_903_1, -0.098_961_18],
        [-0.052_971_64, -0.098_043_45, 1.151_073_7],
    ];
    const MIN_EV: f32 = -12.47393;
    const MAX_EV: f32 = 4.026069;
    const INV_RANGE: f32 = 1.0 / (MAX_EV - MIN_EV);

    let r = linear_rgb[0].max(0.0);
    let g = linear_rgb[1].max(0.0);
    let b = linear_rgb[2].max(0.0);

    let mul3 = |m: &[[f32; 3]; 3], v: [f32; 3]| -> [f32; 3] {
        [
            m[0][0] * v[0] + m[0][1] * v[1] + m[0][2] * v[2],
            m[1][0] * v[0] + m[1][1] * v[1] + m[1][2] * v[2],
            m[2][0] * v[0] + m[2][1] * v[1] + m[2][2] * v[2],
        ]
    };

    let inset = mul3(&INSET, [r, g, b]);
    let curved = inset.map(|c| {
        let x = ((c.max(1e-10).log2() - MIN_EV) * INV_RANGE).clamp(0.0, 1.0);
        let x2 = x * x;
        let x4 = x2 * x2;
        (15.5 * x4 * x2 - 40.14 * x4 * x + 31.96 * x4 - 6.868 * x2 * x + 0.4298 * x2 + 0.1191 * x
            - 0.00232)
            .clamp(0.0, 1.0)
    });

    let out = mul3(&OUTSET, curved).map(|c| c.clamp(0.0, 1.0));
    let (power, sat) = if high_contrast {
        (1.30f32, 1.12f32)
    } else {
        (1.15f32, 1.08f32)
    };
    let powed = out.map(|c| c.powf(power));
    let luma = 0.2126 * powed[0] + 0.7152 * powed[1] + 0.0722 * powed[2];
    powed.map(|c| (luma + (c - luma) * sat).clamp(0.0, 1.0))
}

/// Physical Depth of Field settings for Photo Mode renders.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DofSettings {
    pub enabled: bool,
    /// Aperture f-stop (`1.4`..`16.0`, portrait default `2.2`).
    pub fstop: f32,
    /// Optional explicit focus distance in Unreal units; `None` auto-focuses
    /// on the nearest eye bone, head bone, or portrait face.
    pub focus_distance: Option<f32>,
    /// Fine focus trim in Unreal units added to the computed focus distance.
    pub focus_offset: f32,
}

impl Default for DofSettings {
    fn default() -> Self {
        DofSettings {
            enabled: false,
            fstop: 2.2,
            focus_distance: None,
            focus_offset: 0.0,
        }
    }
}

/// Broad character surface role inferred from Unreal material/texture names
/// and PBR flags so legacy packages get skin SSS, armor clearcoat, and glossy
/// eye highlights without hand-authored shader graphs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MaterialClass {
    #[default]
    Default,
    Skin,
    Armor,
    Eye,
}

impl MaterialClass {
    pub fn as_code(self) -> f32 {
        match self {
            MaterialClass::Default => 0.0,
            MaterialClass::Skin => 1.0,
            MaterialClass::Armor => 2.0,
            MaterialClass::Eye => 3.0,
        }
    }
}

/// Shader parameters derived for one material slot.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MaterialProfile {
    pub class: MaterialClass,
    pub sss_weight: f32,
    pub sss_radius: [f32; 3],
    pub coat_weight: f32,
    pub coat_roughness: f32,
    pub ior_f0: f32,
    pub micro_rough_min: f32,
    pub micro_rough_max: f32,
}

impl Default for MaterialProfile {
    fn default() -> Self {
        MaterialProfile {
            class: MaterialClass::Default,
            sss_weight: 0.0,
            sss_radius: [1.0, 0.35, 0.2],
            coat_weight: 0.0,
            coat_roughness: 0.15,
            ior_f0: 0.04,
            micro_rough_min: 0.42,
            micro_rough_max: 0.65,
        }
    }
}

/// Split an Unreal material or texture identifier into lowercase words along
/// separators (`_`, `-`, `.`, spaces, digits) and camelCase boundaries so
/// substrings like `"eye"` in `"Eyebrow"` or `"iron"` in `"Environment"` do not
/// misfire.
fn split_words(s: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut prev_lower_or_digit = false;
    for ch in s.chars() {
        if !ch.is_ascii_alphanumeric() {
            if !cur.is_empty() {
                words.push(std::mem::take(&mut cur));
            }
            prev_lower_or_digit = false;
            continue;
        }
        if ch.is_ascii_uppercase() && prev_lower_or_digit && !cur.is_empty() {
            words.push(std::mem::take(&mut cur));
        }
        cur.push(ch.to_ascii_lowercase());
        prev_lower_or_digit = ch.is_ascii_lowercase() || ch.is_ascii_digit();
    }
    if !cur.is_empty() {
        words.push(cur);
    }
    words
}

fn strip_word_digits(w: &str) -> &str {
    w.trim_end_matches(|c: char| c.is_ascii_digit())
}

fn word_matches_any(word: &str, tokens: &[&str]) -> bool {
    let w = strip_word_digits(word);
    tokens
        .iter()
        .any(|&t| w == t || (w.len() == t.len() + 1 && w.starts_with(t) && w.ends_with('s')))
}

fn contains_token(words: &[String], tokens: &[&str]) -> bool {
    words.iter().any(|w| word_matches_any(w, tokens))
}

/// Engine-specific physical units, micro-roughness weight, SSS/coat calibration,
/// and specular-mask handling for accurate cinematic rendering per Unreal title.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GameRenderProfile {
    pub label: &'static str,
    pub meters_per_unit: f32,
    pub procedural_roughness: f32,
    pub sss_scale: f32,
    pub coat_scale: f32,
    pub use_reflection_mask_for_coat: bool,
    pub shadow_softness_mult: f32,
}

impl Default for GameRenderProfile {
    fn default() -> Self {
        GameRenderProfile {
            label: "Unreal",
            meters_per_unit: METERS_PER_UU_UE1_UE2,
            procedural_roughness: 0.55,
            sss_scale: 1.0,
            coat_scale: 1.0,
            use_reflection_mask_for_coat: false,
            shadow_softness_mult: 1.0,
        }
    }
}

fn is_ue1_game(game: Option<Title>, source: &str) -> bool {
    matches!(
        game,
        Some(Title::Unreal | Title::Ut99 | Title::Ut99Dreamcast | Title::Ut99Ps2)
    ) || source.starts_with("UE1")
}

fn is_ue45_or_gltf(game: Option<Title>, source: &str) -> bool {
    matches!(game, Some(Title::Ut4 | Title::Ue5))
        || source.starts_with("UE4")
        || source.starts_with("UE5")
        || source.starts_with("glTF")
}

impl GameRenderProfile {
    const UE1: Self = GameRenderProfile {
        label: "UE1",
        meters_per_unit: METERS_PER_UU_UE1_UE2,
        procedural_roughness: 0.70,
        sss_scale: 1.0,
        coat_scale: 0.65,
        use_reflection_mask_for_coat: false,
        shadow_softness_mult: 1.10,
    };

    const UE2: Self = GameRenderProfile {
        label: "UE2",
        meters_per_unit: METERS_PER_UU_UE1_UE2,
        procedural_roughness: 0.62,
        sss_scale: 1.0,
        coat_scale: 1.0,
        use_reflection_mask_for_coat: true,
        shadow_softness_mult: 1.0,
    };

    const UE3: Self = GameRenderProfile {
        label: "UE3",
        // UE3 standardized around ~2 cm per Unreal unit (~90-96 UU characters).
        meters_per_unit: METERS_PER_UU_UE3,
        procedural_roughness: 0.38,
        sss_scale: 1.0,
        coat_scale: 0.90,
        use_reflection_mask_for_coat: false,
        shadow_softness_mult: 1.0,
    };

    const UE45: Self = GameRenderProfile {
        label: "UE4/5",
        meters_per_unit: METERS_PER_UU_UE45,
        procedural_roughness: 0.15,
        sss_scale: 0.75,
        coat_scale: 0.70,
        use_reflection_mask_for_coat: false,
        shadow_softness_mult: 0.90,
    };

    const GLTF: Self = GameRenderProfile {
        label: "glTF (PBR)",
        meters_per_unit: METERS_PER_UU_UE45,
        procedural_roughness: 0.08,
        sss_scale: 0.75,
        coat_scale: 0.50,
        use_reflection_mask_for_coat: false,
        shadow_softness_mult: 0.90,
    };

    const fn with_label(mut self, label: &'static str) -> Self {
        self.label = label;
        self
    }

    const fn with_meters_per_unit(mut self, meters_per_unit: f32) -> Self {
        self.meters_per_unit = meters_per_unit;
        self
    }
}

/// Derive accurate scale and shading parameters from a detected [`Title`],
/// package `source` string, and raw mesh Z-height in Unreal units.
pub fn game_profile_for(
    game: Option<Title>,
    source: &str,
    raw_height_uu: f32,
) -> GameRenderProfile {
    let profile = match game {
        Some(Title::Unreal) => GameRenderProfile::UE1.with_label("Unreal (UE1)"),
        Some(Title::Ut99) => GameRenderProfile::UE1.with_label("UT99 (UE1)"),
        Some(Title::Ut99Dreamcast) => GameRenderProfile::UE1.with_label("UT99 Dreamcast (UE1)"),
        Some(Title::Ut99Ps2) => GameRenderProfile::UE1.with_label("UT99 PS2 (UE1)"),
        Some(t @ (Title::Ut2003 | Title::Ut2004 | Title::Uc1 | Title::Uc2 | Title::Unreal2)) => {
            let label = match t {
                Title::Ut2003 => "UT2003 (UE2)",
                Title::Ut2004 => "UT2004 (UE2)",
                Title::Uc1 => "Unreal Championship (UE2)",
                Title::Uc2 => "Unreal Championship 2 (UE2)",
                Title::Unreal2 => "Unreal II (UE2)",
                _ => unreachable!(),
            };
            GameRenderProfile::UE2.with_label(label)
        }
        Some(t @ (Title::Ut3 | Title::Ut3Ps3 | Title::Ut3Xbox360 | Title::Udk)) => {
            let label = match t {
                Title::Ut3 => "UT3 (UE3)",
                Title::Ut3Ps3 => "UT3 PS3 (UE3)",
                Title::Ut3Xbox360 => "UT3 Xbox 360 (UE3)",
                Title::Udk => "UDK (UE3)",
                _ => unreachable!(),
            };
            GameRenderProfile::UE3.with_label(label)
        }
        Some(Title::Ut4) => GameRenderProfile::UE45.with_label("UT4 (UE4)"),
        Some(Title::Ue5) => GameRenderProfile::UE45.with_label("UE5"),
        None => {
            if source.starts_with("glTF") {
                GameRenderProfile::GLTF
            } else if source.starts_with("UE5") {
                GameRenderProfile::UE45.with_label("UE5")
            } else if source.starts_with("UE4") {
                GameRenderProfile::UE45.with_label("UE4")
            } else if source.starts_with("UE3") {
                GameRenderProfile::UE3
            } else if source.starts_with("Unreal II") {
                GameRenderProfile::UE2.with_label("Unreal II (UE2)")
            } else if source.starts_with("UE2") {
                GameRenderProfile::UE2
            } else if source.starts_with("UE1") {
                GameRenderProfile::UE1
            } else {
                let mpu = if raw_height_uu > 135.0 {
                    METERS_PER_UU_UE45
                } else if raw_height_uu > 4.0 {
                    METERS_PER_UU_UE1_UE2
                } else {
                    1.0
                };
                GameRenderProfile {
                    label: "Custom",
                    meters_per_unit: mpu,
                    ..GameRenderProfile::default()
                }
            }
        }
    };
    profile.with_meters_per_unit(
        meters_per_uu_for_title(game, raw_height_uu).unwrap_or(profile.meters_per_unit),
    )
}

/// Resolve the active [`GameRenderProfile`] for the primary subject in `scene`.
pub fn game_profile(scene: &Scene) -> GameRenderProfile {
    let primary = scene.models().iter().find(|m| m.visible && !m.backdrop);
    let raw_h = primary
        .and_then(|m| m.mesh.bounds())
        .or_else(|| scene.bounds())
        .map(|(lo, hi)| {
            let z_h = hi.z - lo.z;
            if z_h > 1e-3 {
                z_h
            } else {
                (hi - lo).length() * 0.5
            }
        })
        .unwrap_or(90.0);
    match primary {
        Some(model) => game_profile_for(model.mesh.game, &model.mesh.source, raw_h),
        None => game_profile_for(None, "", raw_h),
    }
}

fn has_ut99_face_code(name: &str) -> bool {
    const UT99_FACE_PREFIXES: &[&str] = &[
        "cmdo",
        "fcmdo",
        "fcmd",
        "sgirl",
        "sldr",
        "sold",
        "commando",
        "fcommando",
        "blke",
        "blak",
        "goth",
        "bane",
        "male1",
        "male2",
        "male3",
        "female1",
        "female2",
        "jurzy",
        "ivan",
        "kregore",
        "warboss",
        "boss",
        "skaarj",
    ];
    let low = name.to_ascii_lowercase();
    for part in low.split(|c: char| !c.is_ascii_alphanumeric()) {
        for &prefix in UT99_FACE_PREFIXES {
            if let Some(rest) = part.strip_prefix(prefix) {
                if let Some(after4) = rest.strip_prefix('4') {
                    if after4.is_empty()
                        || after4
                            .chars()
                            .next()
                            .is_some_and(|c| c.is_ascii_alphabetic())
                    {
                        return true;
                    }
                }
            }
        }
    }
    false
}

fn contains_ironguard_team(words: &[String]) -> bool {
    words.windows(2).any(|w| {
        strip_word_digits(&w[0]) == "iron" && matches!(strip_word_digits(&w[1]), "guard" | "guards")
    })
}

fn contains_ut3_fused_head(words: &[String]) -> bool {
    words
        .iter()
        .any(|w| matches!(strip_word_digits(w), "mhead" | "fhead" | "ghead"))
}

/// Classify a [`ViewMaterial`] into Eye, Armor, Skin, or Default and pick
/// physically grounded Principled BSDF parameters calibrated for `game`.
pub fn classify_material_for_game(
    mat: &ViewMaterial,
    game: Option<Title>,
    source: &str,
) -> MaterialProfile {
    let mut words = split_words(&mat.name);
    if let Some(tex) = &mat.texture {
        words.extend(split_words(&tex.name));
    }
    if let Some(emis) = &mat.surface.emissive_map {
        words.extend(split_words(&emis.name));
    }

    const EYE_TOKENS: &[&str] = &["eye", "cornea", "iris", "sclera", "pupil", "eyeball"];
    const ARMOR_TOKENS: &[&str] = &[
        "armor", "armour", "metal", "steel", "chrome", "iron", "visor", "helmet", "plate", "mech",
        "robot", "corrupt", "xan", "weapon", "gun", "rifle", "cannon", "blade", "sword", "shield",
        "cyber", "tech", "gold", "brass", "copper", "alloy", "gauntlet", "mhelmet", "fhelmet",
        "mtorso", "ftorso",
    ];
    const SKIN_TOKENS: &[&str] = &["head", "face", "skin", "flesh", "neck", "hand", "arm"];
    const NON_SKIN_EXCLUSIONS: &[&str] = &[
        "armor", "armour", "robot", "mech", "helmet", "visor", "skull", "metal", "chrome", "bot",
        "suit", "corrupt", "xan", "blade", "gun", "weapon", "mhelmet", "fhelmet", "chassis",
    ];
    const NECRIS_TOKENS: &[&str] = &["necris", "akasha", "loque", "malise", "kragoth"];
    const REPTILIAN_TOKENS: &[&str] = &["krall", "skaarj", "mokai", "genmokai", "brute"];

    if contains_token(&words, EYE_TOKENS)
        && !contains_token(&words, &["armor", "armour", "headgear", "eyeshield"])
    {
        return MaterialProfile {
            class: MaterialClass::Eye,
            sss_weight: 0.10,
            sss_radius: [1.0, 0.35, 0.2],
            coat_weight: 0.85,
            coat_roughness: 0.04,
            ior_f0: 0.025, // IOR 1.376 cornea
            micro_rough_min: 0.12,
            micro_rough_max: 0.18,
        };
    }

    let ut99_face = is_ue1_game(game, source)
        && (has_ut99_face_code(&mat.name)
            || mat
                .texture
                .as_ref()
                .is_some_and(|t| has_ut99_face_code(&t.name)));
    let explicit_head_or_skin =
        contains_token(&words, SKIN_TOKENS) || contains_ut3_fused_head(&words) || ut99_face;

    // `IronGuard` is a human/cyborg mercenary faction name across UT2004/UT3;
    // avoid treating its faction tag alone as solid iron when the slot is a face/head.
    let armor_keyword = if contains_ironguard_team(&words) && explicit_head_or_skin {
        words
            .iter()
            .any(|w| strip_word_digits(w) != "iron" && word_matches_any(w, ARMOR_TOKENS))
    } else {
        contains_token(&words, ARMOR_TOKENS)
    };

    let authored_pbr = is_ue45_or_gltf(game, source)
        && (mat.surface.metal_rough_map.is_some()
            || (mat.surface.roughness - 0.7).abs() > 0.05
            || mat.surface.metallic >= 0.05);

    let is_skin = explicit_head_or_skin
        && !contains_token(&words, NON_SKIN_EXCLUSIONS)
        && mat.surface.metallic < 0.4
        && !armor_keyword;

    if is_skin {
        if contains_token(&words, NECRIS_TOKENS) {
            return MaterialProfile {
                class: MaterialClass::Skin,
                sss_weight: 0.10,
                sss_radius: [0.55, 0.65, 0.72],
                coat_weight: 0.0,
                coat_roughness: 0.10,
                ior_f0: 0.04,
                micro_rough_min: 0.34,
                micro_rough_max: 0.52,
            };
        }
        if contains_token(&words, REPTILIAN_TOKENS) {
            return MaterialProfile {
                class: MaterialClass::Skin,
                sss_weight: 0.12,
                sss_radius: [0.45, 0.75, 0.35],
                coat_weight: 0.0,
                coat_roughness: 0.10,
                ior_f0: 0.04,
                micro_rough_min: 0.42,
                micro_rough_max: 0.64,
            };
        }
        return MaterialProfile {
            class: MaterialClass::Skin,
            sss_weight: 0.18,
            sss_radius: [1.0, 0.35, 0.2],
            coat_weight: 0.0,
            coat_roughness: 0.10,
            ior_f0: 0.04,
            micro_rough_min: 0.38,
            micro_rough_max: 0.58,
        };
    }

    if mat.surface.metallic >= 0.4 || mat.surface.reflection.is_some() || armor_keyword {
        return MaterialProfile {
            class: MaterialClass::Armor,
            sss_weight: 0.0,
            sss_radius: [1.0, 0.35, 0.2],
            // UE4/5 & glTF already author metallic/roughness maps, so keep coat restrained
            // unless lacquered/carapace keywords appear.
            coat_weight: if authored_pbr
                && !contains_token(&words, &["visor", "chrome", "lacquer", "glass", "carapace"])
            {
                0.12
            } else {
                0.32
            },
            coat_roughness: 0.10,
            ior_f0: 0.04,
            micro_rough_min: 0.15,
            micro_rough_max: 0.45,
        };
    }

    MaterialProfile::default()
}

/// Classify a [`ViewMaterial`] into Eye, Armor, Skin, or Default and pick
/// physically grounded Principled BSDF parameters.
pub fn classify_material(mat: &ViewMaterial) -> MaterialProfile {
    classify_material_for_game(mat, None, "")
}

/// Real-world scale factor (`meters per Unreal unit`) for the scene's detected
/// Unreal Engine game, normalizing UE1/UE2 (`0.01905`), UE3 (`0.02`), and
/// UE4/UE5/glTF (`0.01`) without distorting giant bosses or small props.
pub fn subject_meters_per_unit(scene: &Scene) -> f32 {
    game_profile(scene).meters_per_unit
}

/// Pick the focal plane distance (along the camera view vector, in Unreal units)
/// and a human-readable label explaining what the camera focused on.
pub fn auto_focus_distance(scene: &Scene, camera: &OrbitCamera, shot: Shot) -> (f32, &'static str) {
    let cam_eye = camera.eye();
    let cam_forward = (camera.target - cam_eye).normalize_or(Vec3::X);
    let (near, _) = camera.near_far();

    let (lo, hi) = scene
        .bounds()
        .unwrap_or((Vec3::new(-30.0, -30.0, 0.0), Vec3::new(30.0, 30.0, 170.0)));
    let subject_h = (hi.z - lo.z).max(1.0);

    let focus_from_point = |pt: Vec3| -> f32 { (pt - cam_eye).dot(cam_forward).max(near) };

    if let Some(model) = scene.models().iter().find(|m| m.visible && !m.backdrop) {
        let pos_at = |i: usize| -> Vec3 {
            let local = model
                .pose
                .as_ref()
                .and_then(|p| p.bones.get(i).copied())
                .unwrap_or(model.mesh.bones[i].position);
            model.transform.transform_point3(local)
        };

        // 1. Prefer eye bones across UE1-5 naming conventions, picking the eye
        // closest to the camera lens.
        let best_eye = model
            .mesh
            .bones
            .iter()
            .enumerate()
            .filter(|(_, b)| {
                let words = split_words(&b.name);
                contains_token(&words, &["eye", "eyeball"])
                    && !contains_token(&words, &["lid", "eyelid", "brow", "eyebrow"])
            })
            .map(|(i, _)| pos_at(i))
            .min_by(|a, b| {
                a.distance_squared(cam_eye)
                    .total_cmp(&b.distance_squared(cam_eye))
            });
        if let Some(pt) = best_eye {
            return (focus_from_point(pt), "eye bone");
        }

        // 2. Otherwise the primary head bone (`Head`, `Bip01 Head`, `b_Head`, `head_01`,
        // `FACIAL_C_FacialRoot`), nudged slightly toward the camera onto the front face.
        let head = model
            .mesh
            .bones
            .iter()
            .enumerate()
            .find(|(_, b)| {
                let words = split_words(&b.name);
                (contains_token(&words, &["head"])
                    || b.name.eq_ignore_ascii_case("FACIAL_C_FacialRoot"))
                    && !contains_token(&words, &["forehead", "headband", "headgear", "helmet"])
            })
            .map(|(i, _)| pos_at(i));
        if let Some(pt) = head {
            let to_cam = (cam_eye - pt).normalize_or_zero();
            return (
                focus_from_point(pt + to_cam * (subject_h * 0.055)),
                "head bone",
            );
        }

        // 3. Fallback neck bone (`Neck`, `Bip01 Neck`, `b_Neck`, `neck_01`).
        let neck = model
            .mesh
            .bones
            .iter()
            .enumerate()
            .find(|(_, b)| {
                let words = split_words(&b.name);
                contains_token(&words, &["neck"])
            })
            .map(|(i, _)| pos_at(i));
        if let Some(pt) = neck {
            let to_cam = (cam_eye - pt).normalize_or_zero();
            return (
                focus_from_point(pt + to_cam * (subject_h * 0.045)),
                "neck bone",
            );
        }
    }

    // 4. Unrigged / static portrait fallback: focus near upper bust / face.
    if shot == Shot::Portrait {
        let face = Vec3::new(
            (lo.x + hi.x) * 0.5,
            (lo.y + hi.y) * 0.5,
            lo.z + subject_h * 0.86,
        );
        let to_cam = (cam_eye - face).normalize_or_zero();
        return (
            focus_from_point(face + to_cam * (subject_h * 0.05)),
            "portrait face",
        );
    }

    (focus_from_point(camera.target), "camera target")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::{AssetKind, ViewBone, ViewMesh};
    use glam::Mat4;

    #[test]
    fn f16_decodes_zero_subnormal_normal_and_non_finite() {
        assert_eq!(f16_to_f32(0x0000), 0.0);
        assert_eq!(f16_to_f32(0x3c00), 1.0);
        assert_eq!(f16_to_f32(0xbc00), -1.0);
        assert!((f16_to_f32(0x3800) - 0.5).abs() < 1e-6);
        assert!((f16_to_f32(0x4000) - 2.0).abs() < 1e-6);
        assert!(f16_to_f32(0x0001) > 0.0 && f16_to_f32(0x0001) < 1e-4);
        assert_eq!(f16_to_f32(0x7c00), 65504.0); // +Inf clamped to max f16
        assert_eq!(f16_to_f32(0xfc00), -65504.0); // -Inf clamped to min f16
        assert_eq!(f16_to_f32(0x7e00), 0.0); // NaN clamped to 0
    }

    #[test]
    fn agx_is_monotonic_finite_and_preserves_mid_grey() {
        let mut prev = -1.0f32;
        for step in 0..=40 {
            let v = (step as f32) * 0.25;
            let out = agx_tonemap([v, v, v], false);
            assert!(out.iter().all(|c| c.is_finite() && (0.0..=1.0).contains(c)));
            assert!(out[0] >= prev - 1e-5, "step {v}: {} < {prev}", out[0]);
            prev = out[0];
        }
        let mid = agx_tonemap([0.18, 0.18, 0.18], false);
        assert!(
            (0.40..=0.52).contains(&mid[0]),
            "18% grey should land near sRGB mid-grey, got {mid:?}"
        );
        // Bright HDR red should roll smoothly without hard clipping or collapsing.
        let hdr_red = agx_tonemap([8.0, 0.2, 0.1], false);
        assert!(hdr_red[0] > hdr_red[1] && hdr_red[1] > 0.2);
    }

    #[test]
    fn material_classifier_distinguishes_skin_armor_and_eyes() {
        let mut skin = ViewMaterial::untextured("MI_MercFemale_Head", 0);
        assert_eq!(classify_material(&skin).class, MaterialClass::Skin);
        skin.surface.metallic = 0.85;
        assert_eq!(classify_material(&skin).class, MaterialClass::Armor);

        let robot_head = ViewMaterial::untextured("Robot_Head_Chassis", 1);
        assert_eq!(classify_material(&robot_head).class, MaterialClass::Armor);

        let eye = ViewMaterial::untextured("M_Eye_L", 2);
        let ep = classify_material(&eye);
        assert_eq!(ep.class, MaterialClass::Eye);
        assert!(ep.coat_weight > 0.5 && ep.coat_roughness < 0.05);

        let cloth = ViewMaterial::untextured("Trousers_Denim", 3);
        assert_eq!(classify_material(&cloth).class, MaterialClass::Default);

        // False-substring guards
        assert_eq!(
            classify_material(&ViewMaterial::untextured("Eyebrow_L", 4)).class,
            MaterialClass::Default
        );
        assert_eq!(
            classify_material(&ViewMaterial::untextured("Environment_Sky", 5)).class,
            MaterialClass::Default
        );
        assert_eq!(
            classify_material(&ViewMaterial::untextured("Alexander_Head", 6)).class,
            MaterialClass::Skin
        );
        assert_eq!(
            classify_material(&ViewMaterial::untextured("Template_Cloth", 7)).class,
            MaterialClass::Default
        );
    }

    #[test]
    fn auto_focus_prefers_nearest_eye_then_head() {
        let mut mesh = ViewMesh {
            name: "Hero".into(),
            kind: AssetKind::Character,
            source: String::new(),
            meters_per_unit: 0.01,
            positions: vec![[-20.0, -20.0, 0.0], [20.0, 20.0, 180.0]],
            normals: vec![[0.0, 0.0, 1.0]; 2],
            uvs: vec![[0.0; 2]; 2],
            indices: vec![],
            sections: vec![],
            materials: vec![],
            bones: vec![
                ViewBone {
                    name: "Head".into(),
                    parent: None,
                    position: Vec3::new(0.0, 0.0, 160.0),
                },
                ViewBone {
                    name: "Eye_L".into(),
                    parent: Some(0),
                    position: Vec3::new(-4.0, 10.0, 165.0),
                },
                ViewBone {
                    name: "Eye_R".into(),
                    parent: Some(0),
                    position: Vec3::new(4.0, 10.0, 165.0),
                },
            ],
            animation_names: vec![],
            morph_target_count: 0,
            skin: None,
            spawns: vec![],
            game: None,
        };
        let mut scene = Scene::default();
        scene.add(mesh.clone(), Mat4::IDENTITY);
        let cam = OrbitCamera {
            target: Vec3::new(0.0, 0.0, 155.0),
            yaw: 1.2,
            pitch: 0.05,
            distance: 100.0,
            fov_y: 0.4,
        };
        let (dist, label) = auto_focus_distance(&scene, &cam, Shot::Portrait);
        assert_eq!(label, "eye bone");
        assert!(dist > 10.0 && dist < 120.0);

        // Remove eyes -> falls back to head bone.
        mesh.bones.truncate(1);
        scene.set_single(mesh);
        let (_, label) = auto_focus_distance(&scene, &cam, Shot::Portrait);
        assert_eq!(label, "head bone");
    }

    #[test]
    fn game_profiles_match_unreal_engine_scales_and_shading() {
        let ue1 = game_profile_for(Some(Title::Ut99), "UE1 · UPak.u", 88.0);
        assert!((ue1.meters_per_unit - 0.01905).abs() < 1e-6);
        assert!(!ue1.use_reflection_mask_for_coat);

        let ps2 = game_profile_for(Some(Title::Ut99Ps2), "UE1 · Male1.u", 265.0);
        assert!((ps2.meters_per_unit - 0.0065).abs() < 1e-6);

        let ue2 = game_profile_for(Some(Title::Ut2004), "UE2 · HumanFemaleA.ukx", 90.0);
        assert!((ue2.meters_per_unit - 0.01905).abs() < 1e-6);
        assert!(ue2.use_reflection_mask_for_coat);

        let ue3 = game_profile_for(Some(Title::Ut3), "UE3 · CH_Krall_Cine.upk", 96.0);
        assert!((ue3.meters_per_unit - 0.02).abs() < 1e-6);
        assert!(!ue3.use_reflection_mask_for_coat);

        let ue5 = game_profile_for(Some(Title::Ue5), "UE5 · female_common.uasset", 175.0);
        assert!((ue5.meters_per_unit - 0.01).abs() < 1e-6);
        assert!(ue5.procedural_roughness < ue2.procedural_roughness);
    }

    #[test]
    fn per_game_material_classifier_handles_unreal_races_and_conventions() {
        // UT99 `<set>4<Name>` face convention (anchored to known skin prefixes)
        let ut99_face = ViewMaterial::untextured("cmdo4blake", 0);
        assert_eq!(
            classify_material_for_game(&ut99_face, Some(Title::Ut99), "UE1 · Soldier.u").class,
            MaterialClass::Skin
        );
        assert_eq!(
            classify_material_for_game(
                &ViewMaterial::untextured("ut4chars", 0),
                Some(Title::Ut99),
                "UE1 · Custom.u",
            )
            .class,
            MaterialClass::Default
        );
        assert_eq!(
            classify_material_for_game(
                &ViewMaterial::untextured("Bare_Chest", 0),
                Some(Title::Ut2004),
                "UE2 · Male.ukx",
            )
            .class,
            MaterialClass::Default
        );

        // Explicit Head with UE2 reflection stays Skin (not forced to chrome Armor)
        let mut reflected_head = ViewMaterial::untextured("MercFemaleA_Head", 0);
        reflected_head.surface.reflection = Some(std::sync::Arc::new(crate::scene::ViewImage {
            name: "env".into(),
            width: 1,
            height: 1,
            pixels: vec![255, 255, 255, 255],
        }));
        assert_eq!(
            classify_material_for_game(&reflected_head, Some(Title::Ut2004), "").class,
            MaterialClass::Skin
        );

        // UT3 `Mhead` / `Fhead` + `IronGuard` faction guard
        let ut3_head = ViewMaterial::untextured("MI_CH_IronGuard_Mhead01", 0);
        assert_eq!(
            classify_material_for_game(&ut3_head, Some(Title::Ut3), "UE3 · CH_IronGuard.upk").class,
            MaterialClass::Skin
        );
        let ut3_torso = ViewMaterial::untextured("MI_CH_IronGuard_MTorso01", 1);
        assert_eq!(
            classify_material_for_game(&ut3_torso, Some(Title::Ut3), "UE3 · CH_IronGuard.upk")
                .class,
            MaterialClass::Armor
        );

        // Necris pale cool scatter & Krall/Skaarj olive-green reptilian scatter
        let necris = classify_material_for_game(
            &ViewMaterial::untextured("MI_CH_Necris_Fhead01", 0),
            Some(Title::Ut3),
            "",
        );
        assert_eq!(necris.class, MaterialClass::Skin);
        assert!(necris.sss_radius[2] > necris.sss_radius[0]);

        let krall = classify_material_for_game(
            &ViewMaterial::untextured("MI_CH_Krall_Head", 0),
            Some(Title::Ut3),
            "",
        );
        assert_eq!(krall.class, MaterialClass::Skin);
        assert!(krall.sss_radius[1] > krall.sss_radius[0]);

        // UE5 authored PBR keeps coat subtle on armor
        let mut ue5_armor = ViewMaterial::untextured("MI_Armor_Plate", 0);
        ue5_armor.surface.roughness = 0.28;
        ue5_armor.surface.metallic = 0.9;
        let ue5_p = classify_material_for_game(&ue5_armor, Some(Title::Ue5), "UE5 · Knight.uasset");
        assert_eq!(ue5_p.class, MaterialClass::Armor);
        assert!(ue5_p.coat_weight < 0.2);
    }
}
