// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Red, blue, green and gold team skins for UT2004 ports.
//!
//! UT2004 picks a team skin by name: `SpeciesType.SetTeamSkin` loads
//! `<BodySkin>_<team>` into `Skins[0]`, and `<FaceSkin>_<team>` into `Skins[1]`
//! when the record has `TeamFace=1`. Team 0 is red, 1 blue, 2 green, 3 gold.
//!
//! Each source game makes its team art its own way, and the port keeps that
//! way. Lookup order, per skin:
//!
//! 1. **All four in the source** (UT99 `<skin>T_0..3`, Unreal II
//!    `<stem>_Red/_Blue/_Green/_Gold`): used as they are.
//! 2. **Red and blue in the source** (UT3 `_VRed_`/`_VBlue_`, UT2004/UC1
//!    `<skin>_0/_1`): red and blue as they are; green and gold made the way
//!    UT99 makes its four, which are one painting with only the hue changed
//!    (measured on `Blkt1T_0..3` and `cmdo4t_0..3`: green and gold keep the
//!    red skin's saturation and brightness; blue alone is repainted). So green
//!    and gold are the red art hue-rotated inside the team region (the pixels
//!    where red and blue differ), until the region's mean hue lands on the UC2
//!    `TeamInfo` green (120°) or gold (60°). Checked against UT99's own green
//!    and gold: mean error 5-10 of 255 inside the region.
//! 3. **UC2 team texture** (`<stem>_Team`): UC2's `TeamSkinShader.psh`,
//!    `lerp(team, team * c0, saturate(128 * team.a))`, baked once per team with
//!    UC2's own `TeamInfo.uc` colours. Alpha comes from the neutral skin.

use std::cell::RefCell;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::ir::{IrTexture, IrTextureMip};
use crate::package::Package;

/// UT2004 team order.
pub const TEAM_NAMES: [&str; 4] = ["Red", "Blue", "Green", "Gold"];

/// UC2 `Engine/Classes/TeamInfo.uc` `TeamColors(n).TeamColor`, the only
/// Unreal source that defines all four team colours as constants.
pub const UC2_TEAM_COLORS: [[u8; 3]; 4] = [[200, 0, 0], [0, 0, 200], [0, 255, 0], [255, 255, 0]];

/// Hues of the UC2 green and gold constants. UT99's painted green and gold
/// skins measure 124-128° and 53-64°.
pub const GREEN_HUE: f32 = 120.0;
pub const GOLD_HUE: f32 = 60.0;

/// Red/blue difference (max channel, 0-255) where a pixel starts and ends
/// counting as team region; the ramp between keeps edges soft.
const REGION_LO: f32 = 8.0;
const REGION_HI: f32 = 24.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TeamMethod {
    /// All four team textures come from the source game.
    SourceFourTeams,
    /// Red and blue from the source; green and gold hue-rotated from them.
    RedBlueHueRotate,
    /// UC2 team texture tinted by UC2's `TeamSkinShader` with each team colour.
    Uc2TeamShader,
}

#[derive(Debug, Clone, Serialize)]
pub struct TeamSkinReport {
    pub slot_texture: String,
    pub method: TeamMethod,
    /// Source texture behind each team (red, blue, green, gold).
    pub sources: [String; 4],
    /// Share of pixels inside the team region (red vs blue, or UC2 selector).
    pub region_fraction: f32,
    /// Hue rotation applied for green and gold (degrees), when derived.
    pub hue_rotation: Option<[f32; 2]>,
}

pub struct TeamSkin {
    pub teams: [IrTexture; 4],
    /// The neutral skin, when the port has no texture of its own for the slot
    /// (a stock `PlayerSkins` reference that now has to be imported).
    pub neutral: Option<IrTexture>,
    pub report: TeamSkinReport,
}

/// Where to look for a character's team skins: the source, the given skin
/// packages (or the UC2 `T_CharacterSkins.utx` beside it) and same-named
/// sibling packages.
pub fn team_search_paths(source: &Path, skins: &[PathBuf]) -> Vec<PathBuf> {
    let mut out = vec![source.to_path_buf()];
    out.extend(skins.iter().cloned());
    let parent = source
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    if skins.is_empty() {
        if let Some(path) = [
            parent.join("T_CharacterSkins.utx"),
            parent.join("../Textures/T_CharacterSkins.utx"),
        ]
        .into_iter()
        .find(|p| p.is_file())
        {
            out.push(path);
        }
    }
    let stem = source
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let parts: Vec<&str> = stem.split('_').collect();
    if parts.len() >= 2 {
        let prefix = format!("{}_{}", parts[0], parts[1]);
        let mut siblings: Vec<PathBuf> = std::fs::read_dir(parent)
            .ok()
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("upk"))
                    && p.file_stem().and_then(|s| s.to_str()).is_some_and(|s| {
                        let s = s.to_ascii_lowercase();
                        s.starts_with(&prefix) && !s.contains("_anim") && !s.ends_with("_sf")
                    })
                    && p.file_name() != source.file_name()
                    && !out.contains(p)
            })
            .collect();
        siblings.sort();
        out.extend(siblings);
    }
    out
}

/// Looks textures up by name across packages, opening each package once.
/// An opened package and its file bytes.
type OpenPackage = (Package, Vec<u8>);

pub struct TextureSearch {
    paths: Vec<PathBuf>,
    open: RefCell<Vec<Option<Vec<OpenPackage>>>>,
}

impl TextureSearch {
    pub fn new(paths: Vec<PathBuf>) -> Self {
        let n = paths.len();
        TextureSearch {
            paths,
            open: RefCell::new((0..n).map(|_| None).collect()),
        }
    }

    fn load(path: &Path) -> Option<Vec<OpenPackage>> {
        let raw = std::fs::read(path).ok()?;
        let decode = |bytes| {
            let data = Package::decompress_if_compressed(bytes).ok()?;
            Some((Package::parse(&data).ok()?, data))
        };
        if path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("umd") || e.eq_ignore_ascii_case("umod"))
        {
            let archive = crate::archive::umod::read_umod(&raw).ok()?;
            return Some(
                archive
                    .entries
                    .iter()
                    .filter(|e| e.name.to_ascii_lowercase().ends_with(".utx"))
                    .filter_map(|e| {
                        let start = e.offset as usize;
                        let end = start.checked_add(e.size as usize)?;
                        decode(raw.get(start..end)?.to_vec())
                    })
                    .collect(),
            );
        }
        Some(decode(raw).into_iter().collect())
    }

    /// `<dir>/<name>.png` or `.tga` (case-insensitive), as a texture.
    fn find_image(dir: &Path, name: &str) -> Option<IrTexture> {
        let file = std::fs::read_dir(dir)
            .ok()?
            .flatten()
            .map(|e| e.path())
            .find(|p| {
                p.file_stem()
                    .and_then(|s| s.to_str())
                    .is_some_and(|s| s.eq_ignore_ascii_case(name))
                    && p.extension().and_then(|x| x.to_str()).is_some_and(|x| {
                        x.eq_ignore_ascii_case("png") || x.eq_ignore_ascii_case("tga")
                    })
            })?;
        let img = image::open(&file).ok()?.to_rgba8();
        let mut t = IrTexture::new(name);
        t.push_mip(IrTextureMip::new(img.width(), img.height(), img.into_raw()).ok()?)
            .ok()?;
        Some(t)
    }

    /// The first texture export named `name` (case-insensitive) that decodes;
    /// a search folder gives `<name>.png` / `.tga` instead.
    pub fn find(&self, name: &str) -> Option<IrTexture> {
        let mut open = self.open.borrow_mut();
        for (i, path) in self.paths.iter().enumerate() {
            if path.is_dir() {
                if let Some(t) = Self::find_image(path, name) {
                    return Some(t);
                }
                continue;
            }
            let packages = open[i].get_or_insert_with(|| Self::load(path).unwrap_or_default());
            for (pkg, data) in packages {
                if !pkg
                    .exports
                    .iter()
                    .any(|e| e.object_name.eq_ignore_ascii_case(name))
                {
                    continue;
                }
                if let Ok(t) = pkg.texture_by_name(name, data) {
                    if t.base().is_some() {
                        return Some(t);
                    }
                }
            }
        }
        None
    }
}

/// Case-insensitive replace of the first `from` in `s`.
fn replace_ci(s: &str, from: &str, to: &str) -> Option<String> {
    let pos = s.to_ascii_lowercase().find(&from.to_ascii_lowercase())?;
    Some(format!("{}{}{}", &s[..pos], to, &s[pos + from.len()..]))
}

/// Candidate source names for each team, per naming scheme.
fn schemes(name: &str) -> Vec<[String; 4]> {
    let mut out = vec![
        // UT99 multiskins.
        std::array::from_fn(|t| format!("{name}T_{t}")),
        // UT2004 / UC1 PlayerSkins.
        std::array::from_fn(|t| format!("{name}_{t}")),
    ];
    // UT3 `_V01_` neutral -> `_VRed_` / `_VBlue_`.
    let low = name.to_ascii_lowercase();
    if low.contains("_v01") {
        out.push(std::array::from_fn(|t| {
            replace_ci(name, "_V01", &format!("_V{}", TEAM_NAMES[t])).unwrap_or_default()
        }));
    }
    // `<name>_Red` .. `<name>_Gold` (Unreal II, and hand-made team skins).
    out.push(std::array::from_fn(|t| format!("{name}_{}", TEAM_NAMES[t])));
    // Unreal II `MarineMediumUpper` -> `MarineMediumUpperRed`.
    out.push(std::array::from_fn(|t| format!("{name}{}", TEAM_NAMES[t])));
    // Unreal II `MercFemHeavyTorso_Default` -> `MercFemHeavyTorsoRed_Default`.
    if low.ends_with("_default") && low.len() > "_default".len() {
        let stem = &name[..name.len() - "_default".len()];
        out.push(std::array::from_fn(|t| {
            format!("{stem}{}_Default", TEAM_NAMES[t])
        }));
    }
    // Unreal II `<stem>_Blue` / `<stem>Blue` / `<stem>_Default`.
    for suffix in ["Default", "Red", "Blue", "Green", "Gold"] {
        for sep in ["_", ""] {
            let tail = format!("{sep}{suffix}").to_ascii_lowercase();
            if low.ends_with(&tail) && low.len() > tail.len() {
                let stem = &name[..name.len() - tail.len()];
                out.push(std::array::from_fn(|t| {
                    format!("{stem}{sep}{}", TEAM_NAMES[t])
                }));
            }
        }
    }
    // Unreal II XMP: the blue class `<Cls>A_<Part>_Blue` and the red class
    // `<Cls>B_<Part>_Red` share one UV layout, so each is the other's team.
    for (own, color) in [("A_", "_blue"), ("B_", "_red")] {
        if let Some(stem) = low.strip_suffix(color) {
            if let Some(i) = stem.find(&own.to_ascii_lowercase()) {
                let (cls, part) = (&name[..i], &name[i + 2..stem.len()]);
                if !cls.is_empty() && !part.is_empty() {
                    out.push([
                        format!("{cls}B_{part}_Red"),
                        format!("{cls}A_{part}_Blue"),
                        format!("{cls}_{part}_Green"),
                        format!("{cls}_{part}_Gold"),
                    ]);
                }
            }
        }
    }
    out
}

/// The UC2 team texture for a neutral skin: `<stem>_Team`, with a trailing
/// `_Diffuse` dropped from the stem (`Necris_Female_Body_Diffuse` ->
/// `Necris_Female_Body_Team`).
fn uc2_team_name(name: &str) -> String {
    let stem = name
        .to_ascii_lowercase()
        .strip_suffix("_diffuse")
        .map_or(name, |_| &name[..name.len() - "_diffuse".len()]);
    format!("{stem}_Team")
}

/// Find or build the four team skins for the slot skin `name`. `neutral` is
/// the port's own texture for the slot, if it has one.
pub fn resolve_team_skin(
    name: &str,
    neutral: Option<&IrTexture>,
    search: &TextureSearch,
) -> Option<TeamSkin> {
    struct PartialTeam {
        names: [String; 4],
        red: IrTexture,
        blue: IrTexture,
        green: Option<IrTexture>,
        gold: Option<IrTexture>,
    }
    let mut red_blue: Option<PartialTeam> = None;
    for names in schemes(name) {
        let found: Vec<Option<IrTexture>> = names.iter().map(|n| search.find(n)).collect();
        if found.iter().all(Option::is_some) {
            let teams: [IrTexture; 4] =
                std::array::from_fn(|t| renamed(found[t].clone().unwrap(), name, t));
            let region = region_fraction(&teams[0], &teams[1]);
            return Some(TeamSkin {
                teams,
                neutral: neutral_or_search(name, neutral, search),
                report: TeamSkinReport {
                    slot_texture: name.to_string(),
                    method: TeamMethod::SourceFourTeams,
                    sources: names,
                    region_fraction: region,
                    hue_rotation: None,
                },
            });
        }
        if red_blue.is_none() {
            if let (Some(r), Some(b)) = (&found[0], &found[1]) {
                red_blue = Some(PartialTeam {
                    names: names.clone(),
                    red: r.clone(),
                    blue: b.clone(),
                    green: found[2].clone(),
                    gold: found[3].clone(),
                });
            }
        }
    }
    if let Some(PartialTeam {
        names,
        red,
        blue,
        green: src_green,
        gold: src_gold,
    }) = red_blue
    {
        let (derived_green, derived_gold, report) = derive_green_gold(&red, &blue)?;
        let (green, green_src) = match src_green {
            Some(g) => (g, names[2].clone()),
            None => (
                derived_green,
                format!("{} (hue-rotated to green)", names[0]),
            ),
        };
        let (gold, gold_src) = match src_gold {
            Some(y) => (y, names[3].clone()),
            None => (derived_gold, format!("{} (hue-rotated to gold)", names[0])),
        };
        return Some(TeamSkin {
            teams: [
                renamed(red, name, 0),
                renamed(blue, name, 1),
                renamed(green, name, 2),
                renamed(gold, name, 3),
            ],
            neutral: neutral_or_search(name, neutral, search),
            report: TeamSkinReport {
                slot_texture: name.to_string(),
                method: TeamMethod::RedBlueHueRotate,
                sources: [names[0].clone(), names[1].clone(), green_src, gold_src],
                region_fraction: report.0,
                hue_rotation: Some(report.1),
            },
        });
    }
    // UC2 names it `<stem>_Team` (Necris) or `<stem>_Team_Diffuse` (Raiden).
    let team_name = uc2_team_name(name);
    let team = search
        .find(&team_name)
        .or_else(|| search.find(&format!("{team_name}_Diffuse")))?;
    let neutral_in = neutral;
    let neutral = neutral_or_search(name, neutral, search);
    let ([r, b, g, y], region) = uc2_team_shader(&team, neutral.as_ref().or(neutral_in));
    Some(TeamSkin {
        teams: [
            renamed(r, name, 0),
            renamed(b, name, 1),
            renamed(g, name, 2),
            renamed(y, name, 3),
        ],
        neutral,
        report: TeamSkinReport {
            slot_texture: name.to_string(),
            method: TeamMethod::Uc2TeamShader,
            sources: std::array::from_fn(|t| {
                format!("{team_name} x UC2 TeamColors({t}) {:?}", UC2_TEAM_COLORS[t])
            }),
            region_fraction: region,
            hue_rotation: None,
        },
    })
}

fn neutral_or_search(
    name: &str,
    neutral: Option<&IrTexture>,
    search: &TextureSearch,
) -> Option<IrTexture> {
    match neutral {
        Some(_) => None,
        None => search.find(name),
    }
}

fn renamed(mut t: IrTexture, base: &str, team: usize) -> IrTexture {
    t.name = format!("{base}_{team}");
    t.mips.truncate(1);
    t
}

fn rgba(t: &IrTexture) -> Option<(u32, u32, &[u8])> {
    let b = t.base()?;
    Some((b.width, b.height, &b.pixels))
}

fn texture_from(name: &str, w: u32, h: u32, pixels: Vec<u8>) -> IrTexture {
    let mut t = IrTexture::new(name);
    t.push_mip(IrTextureMip {
        width: w,
        height: h,
        pixels,
    })
    .expect("w*h*4 pixels");
    t
}

/// Team-region weight from the red/blue difference of one pixel.
fn region_weight(r: &[u8], b: &[u8]) -> f32 {
    let d = (0..3)
        .map(|c| (r[c] as f32 - b[c] as f32).abs())
        .fold(0.0, f32::max);
    ((d - REGION_LO) / (REGION_HI - REGION_LO)).clamp(0.0, 1.0)
}

fn region_fraction(red: &IrTexture, blue: &IrTexture) -> f32 {
    let (Some((w, h, r)), Some((w2, h2, b))) = (rgba(red), rgba(blue)) else {
        return 0.0;
    };
    if (w, h) != (w2, h2) {
        return 0.0;
    }
    let n = (w * h) as usize;
    let inside = r
        .as_chunks::<4>()
        .0
        .iter()
        .zip(b.as_chunks::<4>().0.iter())
        .filter(|(p, q)| region_weight(*p, *q) >= 0.5)
        .count();
    inside as f32 / n.max(1) as f32
}

pub fn rgb_to_hsv(p: [f32; 3]) -> [f32; 3] {
    let [r, g, b] = p;
    let mx = r.max(g).max(b);
    let mn = r.min(g).min(b);
    let c = mx - mn;
    let h = if c <= 1e-6 {
        0.0
    } else if mx == r {
        60.0 * ((g - b) / c).rem_euclid(6.0)
    } else if mx == g {
        60.0 * ((b - r) / c + 2.0)
    } else {
        60.0 * ((r - g) / c + 4.0)
    };
    [h, if mx > 0.0 { c / mx } else { 0.0 }, mx]
}

pub fn hsv_to_rgb([h, s, v]: [f32; 3]) -> [f32; 3] {
    let h = h.rem_euclid(360.0) / 60.0;
    let c = v * s;
    let x = c * (1.0 - (h % 2.0 - 1.0).abs());
    let m = v - c;
    let (r, g, b) = match h as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    [r + m, g + m, b + m]
}

/// Saturation- and region-weighted circular mean hue of `px`.
fn mean_hue(px: &[u8], weight: &[f32]) -> f32 {
    let (mut sx, mut sy) = (0.0f64, 0.0f64);
    for (p, &w) in px.as_chunks::<4>().0.iter().zip(weight) {
        let [h, s, _] = rgb_to_hsv([
            p[0] as f32 / 255.0,
            p[1] as f32 / 255.0,
            p[2] as f32 / 255.0,
        ]);
        let k = (s * w) as f64;
        sx += k * (h as f64).to_radians().cos();
        sy += k * (h as f64).to_radians().sin();
    }
    (sy.atan2(sx).to_degrees() as f32).rem_euclid(360.0)
}

/// Rotate the hue of `px` by `deg` inside the region, keeping S, V and alpha.
fn rotate_hue(px: &[u8], weight: &[f32], deg: f32) -> Vec<u8> {
    let mut out = px.to_vec();
    for (o, &w) in out.as_chunks_mut::<4>().0.iter_mut().zip(weight) {
        if w <= 0.0 {
            continue;
        }
        let src = [
            o[0] as f32 / 255.0,
            o[1] as f32 / 255.0,
            o[2] as f32 / 255.0,
        ];
        let [h, s, v] = rgb_to_hsv(src);
        let rot = hsv_to_rgb([h + deg, s, v]);
        for c in 0..3 {
            o[c] = ((src[c] + (rot[c] - src[c]) * w) * 255.0)
                .round()
                .clamp(0.0, 255.0) as u8;
        }
    }
    out
}

/// Green and gold from the red art, plus (region share, [green, gold]
/// rotation in degrees). `None` when red and blue differ in size.
pub fn derive_green_gold(
    red: &IrTexture,
    blue: &IrTexture,
) -> Option<(IrTexture, IrTexture, (f32, [f32; 2]))> {
    let (w, h, r) = rgba(red)?;
    let (w2, h2, b) = rgba(blue)?;
    if (w, h) != (w2, h2) {
        return None;
    }
    let weight: Vec<f32> = r
        .as_chunks::<4>()
        .0
        .iter()
        .zip(b.as_chunks::<4>().0.iter())
        .map(|(p, q)| region_weight(p, q))
        .collect();
    let region = weight.iter().filter(|&&x| x >= 0.5).count() as f32 / weight.len().max(1) as f32;
    let wrap = |d: f32| (d + 180.0).rem_euclid(360.0) - 180.0;
    let red_hue = mean_hue(r, &weight);
    let to_green = wrap(GREEN_HUE - red_hue);
    let to_gold = wrap(GOLD_HUE - red_hue);
    let green = texture_from("green", w, h, rotate_hue(r, &weight, to_green));
    let gold = texture_from("gold", w, h, rotate_hue(r, &weight, to_gold));
    Some((green, gold, (region, [to_green, to_gold])))
}

/// UC2 `TeamSkinShader.psh` baked per team: inside `saturate(128 * team.a)`
/// the team diffuse is multiplied by the team colour. Alpha is the neutral
/// skin's (resampled nearest if sizes differ), so the result behaves like it.
pub fn uc2_team_shader(team: &IrTexture, neutral: Option<&IrTexture>) -> ([IrTexture; 4], f32) {
    let (w, h, px) = rgba(team).expect("decoded team texture");
    let alpha_of = |x: u32, y: u32| -> u8 {
        match neutral.and_then(rgba) {
            Some((nw, nh, n)) => {
                let (sx, sy) = (
                    (x as u64 * nw as u64 / w as u64) as u32,
                    (y as u64 * nh as u64 / h as u64) as u32,
                );
                n[((sy * nw + sx) * 4 + 3) as usize]
            }
            None => 255,
        }
    };
    let sel: Vec<f32> = px
        .as_chunks::<4>()
        .0
        .iter()
        .map(|p| (128.0 * p[3] as f32 / 255.0).min(1.0))
        .collect();
    let region = sel.iter().filter(|&&s| s >= 0.5).count() as f32 / sel.len().max(1) as f32;
    let teams = std::array::from_fn(|t| {
        let c = UC2_TEAM_COLORS[t];
        let mut out = Vec::with_capacity(px.len());
        for (i, p) in px.as_chunks::<4>().0.iter().enumerate() {
            let s = sel[i];
            for k in 0..3 {
                let base = p[k] as f32;
                let tinted = base * c[k] as f32 / 255.0;
                out.push((base + (tinted - base) * s).round() as u8);
            }
            let (x, y) = (i as u32 % w, i as u32 / w);
            out.push(alpha_of(x, y));
        }
        texture_from(TEAM_NAMES[t], w, h, out)
    });
    (teams, region)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tex(px: Vec<[u8; 4]>) -> IrTexture {
        let n = px.len() as u32;
        texture_from("t", n, 1, px.concat())
    }

    #[test]
    fn team_search_opens_embedded_skin_packages() {
        let dir = super::super::test_dir("team-umd");
        let skin = |name, bgra: [u8; 4]| {
            use crate::package::compact_index::write_compact_index;
            let mut bytes =
                crate::package::fixtures::minimal_compact_package(119, false, "Texture", name);
            // Replace the fixture's empty export with one 1x1 mip.
            bytes.pop();
            let offset = bytes.len() as i32 + 3;
            let mut w = crate::binary::BinaryWriter::new();
            write_compact_index(&mut w, 21);
            write_compact_index(&mut w, offset);
            w.write_bytes(&[0, 1]); // None, one mip
            w.write_i32(offset + 11);
            w.write_u8(4);
            w.write_bytes(&bgra);
            w.write_i32(1);
            w.write_i32(1);
            w.write_bytes(&[0, 0]);
            bytes.extend(w.into_bytes());
            bytes
        };
        let archive = crate::archive::umod::tests::build_umod(&[
            ("Body.ukx", &skin("Suit_0", [0, 0, 0, 255])),
            (
                "Textures\\PlayerSkins.utx",
                &skin("Suit_0", [0, 0, 255, 255]),
            ),
            ("More.UTX", &skin("Suit_1", [255, 0, 0, 255])),
        ]);
        let stock = dir.join("PlayerSkins.utx");
        std::fs::write(&stock, skin("Suit_0", [0, 255, 0, 255])).unwrap();
        for ext in ["umd", "umod"] {
            let path = dir.join(format!("Game.{ext}"));
            std::fs::write(&path, &archive).unwrap();
            let search = TextureSearch::new(vec![path, stock.clone()]);
            let found = resolve_team_skin("Suit", None, &search).unwrap();
            assert_eq!(found.report.method, TeamMethod::RedBlueHueRotate);
            assert_eq!(found.teams[0].base().unwrap().pixels, [255, 0, 0, 255]);
            assert_eq!(found.teams[1].base().unwrap().pixels, [0, 0, 255, 255]);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn hsv_round_trip() {
        for p in [
            [0.8, 0.1, 0.1],
            [0.1, 0.2, 0.9],
            [0.5, 0.5, 0.5],
            [0.0, 0.0, 0.0],
            [0.3, 0.9, 0.4],
        ] {
            let q = hsv_to_rgb(rgb_to_hsv(p));
            for c in 0..3 {
                assert!((p[c] - q[c]).abs() < 1e-5, "{p:?} -> {q:?}");
            }
        }
    }

    #[test]
    fn green_gold_are_same_art_with_new_hue() {
        // One shading layer painted red and blue; a grey pixel outside the region.
        let shade = [0.9f32, 0.5, 0.2];
        let paint = |hue: f32| -> Vec<[u8; 4]> {
            let mut v: Vec<[u8; 4]> = shade
                .iter()
                .map(|&val| {
                    let c = hsv_to_rgb([hue, 0.8, val]);
                    [
                        (c[0] * 255.0).round() as u8,
                        (c[1] * 255.0).round() as u8,
                        (c[2] * 255.0).round() as u8,
                        255,
                    ]
                })
                .collect();
            v.push([120, 120, 120, 255]);
            v
        };
        let (green, gold, (region, _)) =
            derive_green_gold(&tex(paint(0.0)), &tex(paint(240.0))).unwrap();
        let (want_g, want_y) = (paint(GREEN_HUE), paint(GOLD_HUE));
        for (got, want) in [(&green, &want_g), (&gold, &want_y)] {
            for (a, b) in got
                .base()
                .unwrap()
                .pixels
                .as_chunks::<4>()
                .0
                .iter()
                .zip(want)
            {
                for c in 0..4 {
                    assert!((a[c] as i32 - b[c] as i32).abs() <= 1, "{a:?} vs {b:?}");
                }
            }
        }
        assert!((region - 0.75).abs() < 1e-6);
    }

    #[test]
    fn uc2_shader_tints_only_selected_pixels() {
        let team = tex(vec![
            [200, 100, 50, 0],
            [200, 100, 50, 255],
            [200, 100, 50, 1],
        ]);
        let (teams, _) = uc2_team_shader(&team, None);
        let red = &teams[0].base().unwrap().pixels;
        assert_eq!(&red[0..3], &[200, 100, 50]); // alpha 0: untouched
        assert_eq!(&red[4..7], &[157, 0, 0]); // 200 * 200/255
                                              // alpha 1/255: 128/255 of the way to the tint.
        assert_eq!(
            red[8],
            (200.0 + (157.0 - 200.0) * 128.0 / 255.0f32).round() as u8
        );
        let gold = &teams[3].base().unwrap().pixels;
        assert_eq!(&gold[4..7], &[200, 100, 0]);
    }

    #[test]
    fn schemes_cover_each_game() {
        let has =
            |name: &str, want: &str| schemes(name).iter().any(|s| s.iter().any(|n| n == want));
        assert!(has("Blkt1", "Blkt1T_3"));
        assert!(has("MercFemaleABodyA", "MercFemaleABodyA_1"));
        assert!(has(
            "T_CH_Krall_MBody01_D01_V01_SK1",
            "T_CH_Krall_MBody01_D01_VRed_SK1"
        ));
        assert!(has("MarineLightBody_Blue", "MarineLightBody_Gold"));
        assert!(has("MarineMediumUpperBlue", "MarineMediumUpperGold"));
        assert_eq!(
            uc2_team_name("Necris_Female_Body_Diffuse"),
            "Necris_Female_Body_Team"
        );
        assert_eq!(
            uc2_team_name("Necris_Female_Head"),
            "Necris_Female_Head_Team"
        );
    }

    #[test]
    fn unreal2_colour_before_default_and_plain_suffix() {
        let want = |a: &str, b: &str, c: &str, d: &str| [a, b, c, d].map(String::from);
        assert!(schemes("MarineMediumUpper").contains(&want(
            "MarineMediumUpperRed",
            "MarineMediumUpperBlue",
            "MarineMediumUpperGreen",
            "MarineMediumUpperGold"
        )));
        assert!(schemes("MercFemHeavyTorso_Default").contains(&want(
            "MercFemHeavyTorsoRed_Default",
            "MercFemHeavyTorsoBlue_Default",
            "MercFemHeavyTorsoGreen_Default",
            "MercFemHeavyTorsoGold_Default"
        )));
    }

    #[test]
    fn xmp_blue_and_red_classes_are_each_others_team() {
        let want = [
            "RangerB_Body_Red".to_string(),
            "RangerA_Body_Blue".to_string(),
            "Ranger_Body_Green".to_string(),
            "Ranger_Body_Gold".to_string(),
        ];
        assert!(schemes("RangerA_Body_Blue").contains(&want));
        assert!(schemes("RangerB_Body_Red").contains(&want));
    }

    #[test]
    fn resolve_team_skin_preserves_three_of_four_source_teams() {
        let dir = std::env::temp_dir().join(format!("unrealizer_team_3of4_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let save_png = |fname: &str, px: [u8; 4]| {
            let mut img = image::RgbaImage::new(2, 1);
            img.put_pixel(0, 0, image::Rgba(px));
            img.put_pixel(1, 0, image::Rgba([120, 120, 120, 255]));
            img.save(dir.join(fname)).unwrap();
        };
        save_png("MercFemMediumBody_Red.png", [220, 30, 30, 255]);
        save_png("MercFemMediumBody_Blue.png", [30, 40, 220, 255]);
        // Distinct sentinel gold pixel so we prove source Gold is kept verbatim.
        save_png("MercFemMediumBody_Gold.png", [245, 210, 42, 255]);

        let search = TextureSearch::new(vec![dir.clone()]);
        let neutral = tex(vec![[120, 120, 120, 255], [120, 120, 120, 255]]);
        let res = resolve_team_skin("MercFemMediumBody_Default", Some(&neutral), &search)
            .expect("should resolve 3-of-4 source teams");
        assert_eq!(res.report.method, TeamMethod::RedBlueHueRotate);
        assert_eq!(res.report.sources[0], "MercFemMediumBody_Red");
        assert_eq!(res.report.sources[1], "MercFemMediumBody_Blue");
        assert!(
            res.report.sources[2].contains("hue-rotated to green"),
            "got {}",
            res.report.sources[2]
        );
        assert_eq!(res.report.sources[3], "MercFemMediumBody_Gold");
        assert_eq!(
            &res.teams[3].base().unwrap().pixels[0..4],
            &[245, 210, 42, 255]
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
