// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Photo mode: showcase renders of a posed asset over a styled backdrop.
//!
//! One [`PhotoSettings`] (saved and loaded as a JSON "render recipe") drives
//! both the viewer's Photo Mode panel and the `unrealizer render` command:
//! camera shot, pose, background (colour, gradient, image, HDRI, or a
//! converted map to stand in), lighting preset, post effects and text/logo
//! overlays. The GPU draws the scene in tiles at any size with a transparent
//! background; everything else is CPU compositing in [`post`].

pub mod cinematic;
pub mod panel;
pub mod post;

pub use cinematic::{DofSettings, ToneMap};

use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;

use anyhow::{anyhow, Context};
use eframe::egui_wgpu::wgpu;
use glam::{Mat4, Vec3};
use serde::{Deserialize, Serialize};

use crate::camera::OrbitCamera;
use crate::render::{Lighting, RenderOptions, ViewMode, ViewportRenderer};
use crate::scene::{Scene, ViewMesh};

/// Output pixels above which supersampling steps down (memory guard).
const MAX_RENDER_PIXELS: u64 = 64 * 1024 * 1024;

/// Named canvas presets accepted by `--size` on `render` and `movie`.
pub const SIZE_PRESETS: &str = "720p, 1080p, 1440p, 4k, vertical (9:16), portrait (4:5), square (1:1), card (1200x675), banner (1920x480)";

/// Resolve a named output size preset into `(width, height)`.
pub fn parse_size_preset(name: &str) -> Option<(u32, u32)> {
    match name.trim().to_ascii_lowercase().as_str() {
        "720p" => Some((1280, 720)),
        "1080p" | "hd" | "landscape" | "16:9" | "16x9" => Some((1920, 1080)),
        "1440p" => Some((2560, 1440)),
        "4k" | "uhd" => Some((3840, 2160)),
        "vertical" | "shorts" | "story" | "9:16" | "9x16" => Some((1080, 1920)),
        "portrait" | "4:5" | "4x5" => Some((1080, 1350)),
        "square" | "1:1" | "1x1" => Some((1080, 1080)),
        "card" | "og" => Some((1200, 675)),
        "banner" => Some((1920, 480)),
        _ => None,
    }
}

/// An sRGB colour, written as `"#rrggbb"` in recipes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rgb(pub [f32; 3]);

impl Rgb {
    fn srgb_bytes(self) -> [u8; 3] {
        self.0.map(|c| (c.clamp(0.0, 1.0) * 255.0).round() as u8)
    }

    pub const fn hex(v: u32) -> Self {
        Rgb([
            ((v >> 16) & 255) as f32 / 255.0,
            ((v >> 8) & 255) as f32 / 255.0,
            (v & 255) as f32 / 255.0,
        ])
    }
}

impl std::fmt::Display for Rgb {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let [r, g, b] = self.srgb_bytes();
        write!(f, "#{r:02x}{g:02x}{b:02x}")
    }
}

impl FromStr for Rgb {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> anyhow::Result<Self> {
        let hex = s.trim().trim_start_matches('#');
        let v = u32::from_str_radix(hex, 16)
            .ok()
            .filter(|_| hex.len() == 6)
            .ok_or_else(|| anyhow!("colour {s:?} is not #rrggbb"))?;
        Ok(Rgb::hex(v))
    }
}

impl Serialize for Rgb {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Rgb {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        String::deserialize(d)?
            .parse()
            .map_err(serde::de::Error::custom)
    }
}

/// Everything one render needs. Missing recipe fields take the defaults.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PhotoSettings {
    pub width: u32,
    pub height: u32,
    /// Render at this multiple and downsample, for clean edges (1-4).
    pub supersample: u32,
    pub camera: CameraShot,
    pub pose: PoseChoice,
    pub background: Background,
    /// Stand the subject in a converted map; the background then shows
    /// wherever the level has no geometry (the sky).
    pub map: Option<MapBackdrop>,
    pub light: LightPreset,
    /// Swing the key light around the subject, degrees.
    pub light_angle: f32,
    pub post: PostEffects,
    pub overlays: Vec<Overlay>,
}

impl Default for PhotoSettings {
    fn default() -> Self {
        PhotoSettings {
            width: 1920,
            height: 1080,
            supersample: 2,
            camera: CameraShot::default(),
            pose: PoseChoice::default(),
            background: Background::Radial {
                center: Rgb::hex(0x3a4a60),
                edge: Rgb::hex(0x0b0d12),
            },
            map: None,
            light: LightPreset::Studio,
            light_angle: 0.0,
            post: PostEffects::default(),
            overlays: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CameraShot {
    pub shot: Shot,
    /// Extra turn around the subject, degrees.
    pub orbit: f32,
    /// Extra tilt, degrees (positive looks down from higher up).
    pub tilt: f32,
    /// Lens on a full-frame body: 24 wide, 50 normal, 85 portrait.
    pub focal_mm: f32,
    /// 1 fits the subject; above 1 moves closer.
    pub zoom: f32,
    /// An exact camera (what the viewer saves); wins over `shot`.
    pub exact: Option<CameraPose>,
    /// Physical Depth of Field (bokeh), auto-focusing on eyes/head.
    pub dof: DofSettings,
}

impl Default for CameraShot {
    fn default() -> Self {
        CameraShot {
            shot: Shot::ThreeQuarter,
            orbit: 0.0,
            tilt: 0.0,
            focal_mm: 50.0,
            zoom: 1.0,
            exact: None,
            dof: DofSettings::default(),
        }
    }
}

/// A saved orbit camera (Unreal space, degrees).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CameraPose {
    pub target: [f32; 3],
    pub yaw: f32,
    pub pitch: f32,
    pub distance: f32,
    pub fov: f32,
}

impl From<&OrbitCamera> for CameraPose {
    fn from(c: &OrbitCamera) -> Self {
        CameraPose {
            target: c.target.to_array(),
            yaw: c.yaw.to_degrees(),
            pitch: c.pitch.to_degrees(),
            distance: c.distance,
            fov: c.fov_y.to_degrees(),
        }
    }
}

impl From<CameraPose> for OrbitCamera {
    fn from(p: CameraPose) -> Self {
        OrbitCamera {
            target: Vec3::from(p.target),
            yaw: p.yaw.to_radians(),
            pitch: p.pitch.to_radians().clamp(-1.55, 1.55),
            distance: p.distance.max(1.0),
            fov_y: p.fov.to_radians().clamp(0.05, 3.0),
        }
    }
}

/// Framing presets, relative to the way the subject faces.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Shot {
    Front,
    #[default]
    ThreeQuarter,
    Side,
    Back,
    /// Low angle looking up: the "hero" shot.
    Hero,
    Overhead,
    /// Head and shoulders.
    Portrait,
}

impl Shot {
    pub const ALL: [Shot; 7] = [
        Shot::Front,
        Shot::ThreeQuarter,
        Shot::Side,
        Shot::Back,
        Shot::Hero,
        Shot::Overhead,
        Shot::Portrait,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Shot::Front => "Front",
            Shot::ThreeQuarter => "Three-quarter",
            Shot::Side => "Side",
            Shot::Back => "Back",
            Shot::Hero => "Hero (low)",
            Shot::Overhead => "Overhead",
            Shot::Portrait => "Portrait",
        }
    }

    /// (turn from facing, pitch, fraction of height kept from the top).
    fn params(self) -> (f32, f32, f32) {
        match self {
            Shot::Front => (0.0, 4.0, 1.0),
            Shot::ThreeQuarter => (35.0, 10.0, 1.0),
            Shot::Side => (90.0, 4.0, 1.0),
            Shot::Back => (180.0, 10.0, 1.0),
            Shot::Hero => (25.0, -14.0, 1.0),
            Shot::Overhead => (30.0, 52.0, 1.0),
            Shot::Portrait => (20.0, 4.0, 0.33),
        }
    }
}

/// Which animation frame to pose. No animation keeps the bind pose.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PoseChoice {
    pub animation: Option<String>,
    /// Seconds into the animation.
    pub time: f32,
    /// Frame number instead of `time`.
    pub frame: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum Background {
    Solid {
        color: Rgb,
    },
    /// Vertical gradient.
    Gradient {
        top: Rgb,
        bottom: Rgb,
    },
    /// Spotlight backdrop: bright centre falling off to the edges.
    Radial {
        center: Rgb,
        edge: Rgb,
    },
    /// A picture, scaled to cover the frame.
    Image {
        path: PathBuf,
        #[serde(default)]
        blur: f32,
    },
    /// An equirectangular panorama (.hdr, .exr, or .png/.jpg) seen through
    /// the camera; it can also light the subject.
    Hdri {
        path: PathBuf,
        #[serde(default)]
        rotation: f32,
        #[serde(default)]
        exposure: f32,
        #[serde(default = "yes")]
        light_from_hdri: bool,
    },
    /// Alpha in the PNG.
    Transparent,
}

fn yes() -> bool {
    true
}

impl Background {
    pub fn kind_label(&self) -> &'static str {
        match self {
            Background::Solid { .. } => "Solid colour",
            Background::Gradient { .. } => "Gradient",
            Background::Radial { .. } => "Spotlight",
            Background::Image { .. } => "Image",
            Background::Hdri { .. } => "HDRI panorama",
            Background::Transparent => "Transparent",
        }
    }
}

/// Stand the subject at one of a map's player starts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MapBackdrop {
    pub path: PathBuf,
    /// Player start index (wraps).
    pub spawn: usize,
    /// Unreal units added to the spot.
    pub offset: [f32; 3],
    /// Extra turn of the subject, degrees.
    pub turn: f32,
}

impl Default for MapBackdrop {
    fn default() -> Self {
        MapBackdrop {
            path: PathBuf::new(),
            spawn: 0,
            offset: [0.0; 3],
            turn: 0.0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LightPreset {
    /// The viewport's own lighting.
    Editor,
    #[default]
    Studio,
    CinematicStudio,
    Dramatic,
    Sunset,
    Neon,
    Moonlight,
    Flat,
}

impl LightPreset {
    pub const ALL: [LightPreset; 8] = [
        LightPreset::Editor,
        LightPreset::Studio,
        LightPreset::CinematicStudio,
        LightPreset::Dramatic,
        LightPreset::Sunset,
        LightPreset::Neon,
        LightPreset::Moonlight,
        LightPreset::Flat,
    ];

    pub fn label(self) -> &'static str {
        match self {
            LightPreset::Editor => "Editor",
            LightPreset::Studio => "Studio",
            LightPreset::CinematicStudio => "Cinematic studio (3-point)",
            LightPreset::Dramatic => "Dramatic",
            LightPreset::Sunset => "Sunset",
            LightPreset::Neon => "Neon",
            LightPreset::Moonlight => "Moonlight",
            LightPreset::Flat => "Flat",
        }
    }

    pub fn lighting(self) -> Lighting {
        let base = Lighting::default();
        match self {
            LightPreset::Editor => base,
            // Three-point studio: warm key from the front left, a dim
            // camera-side fill, a cool back light on top edges.
            LightPreset::Studio => Lighting {
                key_yaw: 0.9,
                key_height: 0.9,
                key_color: [1.4, 1.34, 1.24],
                sky: [0.32, 0.34, 0.40],
                ground: [0.11, 0.105, 0.1],
                rim: [0.55, 0.62, 0.75],
                specular: 0.3,
                headlight: 0.16,
                back_light: true,
                ..base
            },
            LightPreset::CinematicStudio => crate::render::LightingPreset::CinematicStudio.rig(),
            LightPreset::Dramatic => Lighting {
                key_yaw: 1.6,
                key_height: 0.5,
                key_color: [1.25, 1.15, 1.0],
                sky: [0.10, 0.11, 0.14],
                ground: [0.03, 0.03, 0.04],
                rim: [0.55, 0.60, 0.75],
                specular: 0.35,
                ..base
            },
            LightPreset::Sunset => Lighting {
                key_yaw: 1.2,
                key_height: 0.25,
                key_color: [1.25, 0.72, 0.38],
                sky: [0.30, 0.22, 0.38],
                ground: [0.16, 0.09, 0.07],
                rim: [0.90, 0.45, 0.25],
                specular: 0.30,
                ..base
            },
            LightPreset::Neon => Lighting {
                key_yaw: 1.0,
                key_height: 0.4,
                key_color: [1.05, 0.25, 0.85],
                sky: [0.10, 0.18, 0.32],
                ground: [0.12, 0.04, 0.16],
                rim: [0.15, 0.95, 1.10],
                specular: 0.40,
                ..base
            },
            LightPreset::Moonlight => Lighting {
                key_yaw: 0.9,
                key_height: 1.2,
                key_color: [0.45, 0.55, 0.85],
                sky: [0.12, 0.15, 0.25],
                ground: [0.04, 0.05, 0.07],
                rim: [0.35, 0.45, 0.70],
                specular: 0.30,
                ..base
            },
            LightPreset::Flat => Lighting {
                key_color: [0.25, 0.25, 0.25],
                sky: [0.85, 0.85, 0.85],
                ground: [0.75, 0.75, 0.75],
                rim: [0.0; 3],
                specular: 0.0,
                ..base
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PostEffects {
    pub look: Look,
    /// Linear HDR view transform (`agx`, `agx-high`, or `aces`).
    pub tonemap: ToneMap,
    /// Enable skin SSS, hard-surface clearcoat, and glossy eye cornea shaders.
    pub cinematic_materials: bool,
    /// Glow around bright areas, 0 = off.
    pub bloom: f32,
    /// Brightness (0-1 in sRGB, or >1.0 in linear HDR) where glow starts.
    pub bloom_threshold: f32,
    /// Silhouette outline width in pixels at 1080p (scales with height).
    pub outline: f32,
    pub outline_color: Rgb,
    pub vignette: f32,
    /// Stops brighter (+) or darker (-).
    pub exposure: f32,
    pub contrast: f32,
    pub saturation: f32,
    pub grain: f32,
    /// Soft contact shadow under the subject (no map), 0 = off.
    pub ground_shadow: f32,
    /// Key-light shadows (on the subject and its floor) and ambient
    /// occlusion.
    #[serde(default = "yes")]
    pub shadows: bool,
}

impl Default for PostEffects {
    fn default() -> Self {
        PostEffects {
            look: Look::None,
            tonemap: ToneMap::Aces,
            cinematic_materials: false,
            bloom: 0.25,
            bloom_threshold: 0.75,
            outline: 0.0,
            outline_color: Rgb::hex(0xffffff),
            vignette: 0.35,
            exposure: 0.0,
            contrast: 1.0,
            saturation: 1.0,
            grain: 0.0,
            ground_shadow: 0.5,
            shadows: true,
        }
    }
}

/// Colour grades and stylised looks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Look {
    #[default]
    None,
    Cinematic,
    Noir,
    Vintage,
    Synthwave,
    /// Cel-shaded bands (the lighting is quantised too).
    Toon,
    /// Chunky pixels and a reduced palette.
    Retro,
}

impl Look {
    pub const ALL: [Look; 7] = [
        Look::None,
        Look::Cinematic,
        Look::Noir,
        Look::Vintage,
        Look::Synthwave,
        Look::Toon,
        Look::Retro,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Look::None => "Natural",
            Look::Cinematic => "Cinematic",
            Look::Noir => "Noir",
            Look::Vintage => "Vintage",
            Look::Synthwave => "Synthwave",
            Look::Toon => "Toon",
            Look::Retro => "Retro pixel",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Anchor {
    TopLeft,
    Top,
    TopRight,
    Left,
    Center,
    Right,
    #[default]
    BottomLeft,
    Bottom,
    BottomRight,
}

impl Anchor {
    pub const ALL: [Anchor; 9] = [
        Anchor::TopLeft,
        Anchor::Top,
        Anchor::TopRight,
        Anchor::Left,
        Anchor::Center,
        Anchor::Right,
        Anchor::BottomLeft,
        Anchor::Bottom,
        Anchor::BottomRight,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Anchor::TopLeft => "Top left",
            Anchor::Top => "Top",
            Anchor::TopRight => "Top right",
            Anchor::Left => "Left",
            Anchor::Center => "Centre",
            Anchor::Right => "Right",
            Anchor::BottomLeft => "Bottom left",
            Anchor::Bottom => "Bottom",
            Anchor::BottomRight => "Bottom right",
        }
    }

    /// Horizontal and vertical placement, 0 = left/top, 1 = right/bottom.
    pub fn factors(self) -> (f32, f32) {
        let i = Anchor::ALL.iter().position(|a| *a == self).unwrap_or(0);
        ((i % 3) as f32 * 0.5, (i / 3) as f32 * 0.5)
    }

    /// Parse a kebab-case or snake_case anchor name (e.g. `top-right`, `centre`).
    pub fn parse(name: &str) -> anyhow::Result<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "top-left" | "top_left" => Ok(Anchor::TopLeft),
            "top" => Ok(Anchor::Top),
            "top-right" | "top_right" => Ok(Anchor::TopRight),
            "left" => Ok(Anchor::Left),
            "center" | "centre" => Ok(Anchor::Center),
            "right" => Ok(Anchor::Right),
            "bottom-left" | "bottom_left" => Ok(Anchor::BottomLeft),
            "bottom" => Ok(Anchor::Bottom),
            "bottom-right" | "bottom_right" => Ok(Anchor::BottomRight),
            other => anyhow::bail!(
                "unknown anchor {other:?}; use top-left, top, top-right, left, center, right, bottom-left, bottom or bottom-right"
            ),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum Overlay {
    Text {
        text: String,
        #[serde(default)]
        anchor: Anchor,
        /// Letter height as a fraction of the image height.
        #[serde(default = "default_text_size")]
        size: f32,
        #[serde(default = "white")]
        color: Rgb,
        #[serde(default = "yes")]
        shadow: bool,
        /// A .ttf/.otf; the bundled Ubuntu Light when absent.
        #[serde(default)]
        font: Option<PathBuf>,
    },
    Logo {
        path: PathBuf,
        #[serde(default = "top_right")]
        anchor: Anchor,
        /// Height as a fraction of the image height.
        #[serde(default = "default_logo_size")]
        size: f32,
        #[serde(default = "one")]
        opacity: f32,
    },
}

fn default_text_size() -> f32 {
    0.07
}
fn default_logo_size() -> f32 {
    0.12
}
fn white() -> Rgb {
    Rgb::hex(0xffffff)
}
fn top_right() -> Anchor {
    Anchor::TopRight
}
fn one() -> f32 {
    1.0
}

/// One-click looks: background, light and effects together. Output size,
/// pose, map and overlays are left alone; `"cinematic"` also configures an 85 mm
/// portrait lens with physical Depth of Field and AgX color management.
pub const STYLES: [&str; 8] = [
    "showcase",
    "cinematic",
    "neon",
    "sunset",
    "noir",
    "comic",
    "vapor",
    "retro",
];

impl PhotoSettings {
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let text =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))
    }

    pub fn save(&self, path: &Path) -> anyhow::Result<()> {
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir)?;
        }
        unrealizer_core::files::write_atomic(path, &serde_json::to_vec_pretty(self)?)
            .with_context(|| format!("writing {}", path.display()))
    }

    /// Apply one of [`STYLES`].
    pub fn apply_style(&mut self, name: &str) -> anyhow::Result<()> {
        let fx = PostEffects::default();
        self.camera.dof = DofSettings::default();
        self.camera.focal_mm = 50.0;
        let (background, light, post) = match name {
            "showcase" => (
                Background::Radial {
                    center: Rgb::hex(0x3a4a60),
                    edge: Rgb::hex(0x0b0d12),
                },
                LightPreset::Studio,
                fx,
            ),
            "cinematic" => {
                self.camera.focal_mm = 85.0;
                self.camera.exact = None;
                self.camera.dof = DofSettings {
                    enabled: true,
                    fstop: 2.2,
                    focus_distance: None,
                    focus_offset: 0.0,
                };
                (
                    Background::Radial {
                        center: Rgb::hex(0x1d2028),
                        edge: Rgb::hex(0x08090c),
                    },
                    LightPreset::CinematicStudio,
                    PostEffects {
                        tonemap: ToneMap::Agx,
                        cinematic_materials: true,
                        bloom: 0.15,
                        bloom_threshold: 2.1,
                        vignette: 0.28,
                        exposure: 0.05,
                        ground_shadow: 0.45,
                        ..fx
                    },
                )
            }
            "neon" => (
                Background::Gradient {
                    top: Rgb::hex(0x14092e),
                    bottom: Rgb::hex(0x02010a),
                },
                LightPreset::Neon,
                PostEffects {
                    bloom: 0.6,
                    bloom_threshold: 0.55,
                    outline: 2.0,
                    outline_color: Rgb::hex(0x22e6ff),
                    vignette: 0.5,
                    saturation: 1.2,
                    ..fx
                },
            ),
            "sunset" => (
                Background::Gradient {
                    top: Rgb::hex(0x2b1d4a),
                    bottom: Rgb::hex(0xf08a4b),
                },
                LightPreset::Sunset,
                PostEffects {
                    look: Look::Cinematic,
                    bloom: 0.45,
                    vignette: 0.4,
                    ..fx
                },
            ),
            "noir" => (
                Background::Radial {
                    center: Rgb::hex(0x5a5a5a),
                    edge: Rgb::hex(0x050505),
                },
                LightPreset::Dramatic,
                PostEffects {
                    look: Look::Noir,
                    vignette: 0.6,
                    grain: 0.5,
                    bloom: 0.15,
                    ..fx
                },
            ),
            "comic" => (
                Background::Radial {
                    center: Rgb::hex(0xffe066),
                    edge: Rgb::hex(0xff7a00),
                },
                LightPreset::Studio,
                PostEffects {
                    look: Look::Toon,
                    outline: 5.0,
                    outline_color: Rgb::hex(0x111111),
                    bloom: 0.0,
                    vignette: 0.15,
                    ground_shadow: 0.35,
                    ..fx
                },
            ),
            "vapor" => (
                Background::Gradient {
                    top: Rgb::hex(0xff71ce),
                    bottom: Rgb::hex(0x01cdfe),
                },
                LightPreset::Neon,
                PostEffects {
                    look: Look::Synthwave,
                    bloom: 0.5,
                    vignette: 0.3,
                    ..fx
                },
            ),
            "retro" => (
                Background::Solid {
                    color: Rgb::hex(0x1d2b53),
                },
                LightPreset::Studio,
                PostEffects {
                    look: Look::Retro,
                    saturation: 1.2,
                    exposure: 0.3,
                    bloom: 0.0,
                    vignette: 0.0,
                    ground_shadow: 0.0,
                    ..fx
                },
            ),
            other => anyhow::bail!("unknown style {other:?} (try: {})", STYLES.join(", ")),
        };
        self.background = background;
        self.light = light;
        self.light_angle = 0.0;
        self.post = post;
        Ok(())
    }

    /// The lighting rig this recipe asks for (HDRI lighting is added by the
    /// renderer once the panorama is loaded).
    pub fn lighting(&self) -> Lighting {
        let mut rig = self.light.lighting();
        rig.key_yaw += self.light_angle.to_radians();
        if self.post.look == Look::Toon {
            rig.toon_bands = 3.0;
        }
        rig
    }
}

/// Field of view for a focal length on a 24 mm-high (full-frame) sensor.
pub fn focal_to_fov(mm: f32) -> f32 {
    2.0 * (12.0 / mm.clamp(4.0, 1200.0)).atan()
}

/// Which way the subject (model 0) faces: +X in its own space.
fn subject_facing(scene: &Scene) -> f32 {
    scene
        .models()
        .iter()
        .find(|m| !m.backdrop)
        .map(|m| {
            let f = m.transform.transform_vector3(MESH_FORWARD);
            f.y.atan2(f.x)
        })
        .unwrap_or(MESH_FORWARD_YAW)
}

/// Unreal meshes face +Y in their own space (UE2 to UE5 characters and
/// weapons; the game turns them a quarter to face the actor's +X).
const MESH_FORWARD: Vec3 = Vec3::Y;
pub(crate) const MESH_FORWARD_YAW: f32 = std::f32::consts::FRAC_PI_2;

/// The camera for a shot preset, fitted to the subject at `aspect`.
pub fn shot_camera(scene: &Scene, shot: &CameraShot, aspect: f32) -> OrbitCamera {
    if let Some(exact) = shot.exact {
        return exact.into();
    }
    let fov_y = focal_to_fov(shot.focal_mm);
    let bounds = crate::anim::gltf_pose_bounds(scene).or_else(|| scene.bounds());
    let (lo, hi) = bounds.unwrap_or((Vec3::new(-50.0, -50.0, 0.0), Vec3::new(50.0, 50.0, 180.0)));
    let (turn, pitch, keep) = shot.shot.params();
    let lo = Vec3::new(lo.x, lo.y, hi.z - (hi.z - lo.z) * keep);
    let yaw = subject_facing(scene) + (turn + shot.orbit).to_radians();
    let pitch = (pitch + shot.tilt).clamp(-80.0, 80.0).to_radians();
    let target = (lo + hi) * 0.5;
    let mut cam = OrbitCamera {
        target,
        yaw,
        pitch,
        distance: 1.0,
        fov_y,
    };
    // Fit every corner of the box inside the frame, with a margin.
    let dir = (cam.eye() - target).normalize();
    let forward = -dir;
    let right = forward.cross(Vec3::Z).normalize_or(Vec3::Y);
    let up = right.cross(forward).normalize_or(Vec3::Z);
    let fill = 0.86 * shot.zoom.max(0.05);
    let tan_v = (fov_y * 0.5).tan() * fill;
    let tan_h = tan_v * aspect.max(0.05);
    let mut distance: f32 = 1.0;
    for i in 0..8 {
        let c = Vec3::new(
            if i & 1 == 0 { lo.x } else { hi.x },
            if i & 2 == 0 { lo.y } else { hi.y },
            if i & 4 == 0 { lo.z } else { hi.z },
        );
        let rel = c - target;
        let depth = rel.dot(forward);
        distance = distance
            .max(rel.dot(right).abs() / tan_h - depth)
            .max(rel.dot(up).abs() / tan_v - depth);
    }
    cam.distance = distance;
    // Standing in a map: keep the lens above the floor (a low hero shot
    // would otherwise look up through it).
    if scene.models().iter().any(|m| m.backdrop) {
        let floor = bounds.map_or(lo.z, |b| b.0.z) + 15.0;
        if cam.eye().z < floor {
            cam.pitch = ((floor - target.z) / cam.distance).clamp(-1.0, 1.0).asin();
        }
    }
    cam
}

fn resolve_pose(scene: &Scene, choice: &PoseChoice) -> anyhow::Result<Option<(usize, f32)>> {
    let Some(name) = &choice.animation else {
        return Ok(None);
    };
    let mesh = scene
        .models()
        .first()
        .map(|m| m.mesh.clone())
        .ok_or_else(|| anyhow!("nothing to pose"))?;
    let skin = mesh
        .skin
        .as_ref()
        .ok_or_else(|| anyhow!("{} has no playable animations", mesh.name))?;
    let index = skin
        .animations
        .iter()
        .position(|a| a.name.eq_ignore_ascii_case(name))
        .ok_or_else(|| {
            let names: Vec<&str> = skin.animations.iter().map(|a| a.name.as_str()).collect();
            anyhow!(
                "no animation {name:?}; {} has: {}",
                mesh.name,
                names.join(", ")
            )
        })?;
    let anim = &skin.animations[index];
    let time = match choice.frame {
        Some(f) if anim.frame_count > 0 => f as f32 * anim.duration / anim.frame_count as f32,
        Some(f) if anim.frame_count == 0 => anim.key_time(f as usize).unwrap_or(choice.time),
        _ => choice.time,
    }
    .clamp(0.0, anim.duration);
    Ok(Some((index, time)))
}

/// The format a render is saved in, from its file name.
pub fn picture_format(path: &Path) -> anyhow::Result<image::ImageFormat> {
    use image::ImageFormat::{Jpeg, Png, Tga};
    match image::ImageFormat::from_path(path) {
        Ok(format @ (Jpeg | Png | Tga)) => Ok(format),
        _ => anyhow::bail!("Choose a PNG, TGA or JPEG file for the render"),
    }
}

/// Encode a render first and write it after, so a failure keeps an older picture.
pub fn save_picture(image: &image::RgbaImage, path: &Path) -> anyhow::Result<()> {
    let format = picture_format(path)?;
    let mut bytes = std::io::Cursor::new(Vec::new());
    if format == image::ImageFormat::Jpeg {
        let mut flat = image.clone();
        flatten_on_black(&mut flat);
        image::DynamicImage::ImageRgba8(flat)
            .into_rgb8()
            .write_to(&mut bytes, format)?;
    } else {
        image.write_to(&mut bytes, format)?;
    }
    unrealizer_core::files::write_atomic(path, bytes.get_ref())
        .with_context(|| format!("writing {}", path.display()))
}

/// For formats without alpha (JPEG): lay the picture on black, so soft edges
/// stay soft.
fn flatten_on_black(image: &mut image::RgbaImage) {
    for p in image.pixels_mut() {
        let a = u32::from(p[3]);
        for c in &mut p.0[..3] {
            *c = ((u32::from(*c) * a + 127) / 255) as u8;
        }
        p[3] = 255;
    }
}

/// Pose model 0 as `choice` asks. Returns the animation used, if any.
pub fn apply_pose(scene: &mut Scene, choice: &PoseChoice) -> anyhow::Result<Option<String>> {
    let Some((index, time)) = resolve_pose(scene, choice)? else {
        let pose = scene.models().first().and_then(|m| {
            m.mesh
                .skin
                .as_ref()?
                .gltf_rest_pose(&m.mesh.positions, &m.mesh.normals)
        });
        scene.set_pose(0, pose);
        return Ok(None);
    };
    let mesh = scene.models()[0].mesh.clone();
    let skin = mesh.skin.as_ref().expect("resolved animation");
    let anim = &skin.animations[index];
    // A still has no further skinning: bake the pose into the mesh so framing,
    // floor and shadows follow the posed body (a reference pose can lie far
    // from every animated one, as the Coda UDK cast's does).
    scene.bake_pose(0, skin.pose(anim, time, &mesh.positions, &mesh.normals));
    Ok(Some(anim.name.clone()))
}

/// Highest floor under `p` (straight down), from a map mesh in world space.
pub fn floor_below(map: &ViewMesh, p: Vec3) -> Option<f32> {
    let mut best: Option<f32> = None;
    for tri in map.indices.as_chunks::<3>().0 {
        let [a, b, c] = [tri[0], tri[1], tri[2]].map(|i| {
            map.positions
                .get(i as usize)
                .map_or(Vec3::splat(f32::NAN), |v| Vec3::from(*v))
        });
        // Barycentric test in XY, then interpolate Z.
        let d = (b.y - c.y) * (a.x - c.x) + (c.x - b.x) * (a.y - c.y);
        if d.abs() < 1e-6 || !d.is_finite() {
            continue;
        }
        let w0 = ((b.y - c.y) * (p.x - c.x) + (c.x - b.x) * (p.y - c.y)) / d;
        let w1 = ((c.y - a.y) * (p.x - c.x) + (a.x - c.x) * (p.y - c.y)) / d;
        let w2 = 1.0 - w0 - w1;
        if w0 < 0.0 || w1 < 0.0 || w2 < 0.0 {
            continue;
        }
        let z = w0 * a.z + w1 * b.z + w2 * c.z;
        if z <= p.z && best.is_none_or(|b| z > b) {
            best = Some(z);
        }
    }
    best
}

/// Drop any map backdrop and put the subject back at the origin.
pub fn clear_backdrop(scene: &mut Scene) {
    while let Some(i) = scene.models().iter().position(|m| m.backdrop) {
        scene.remove(i);
    }
    if scene
        .models()
        .first()
        .is_some_and(|m| m.transform != Mat4::IDENTITY)
    {
        scene.set_transform(0, Mat4::IDENTITY);
    }
}

/// Add `map` as scenery and stand model 0 on the chosen player start's
/// floor, facing the way the start faces. Returns the number of starts.
pub fn place_on_map(scene: &mut Scene, map: Arc<ViewMesh>, backdrop: &MapBackdrop) -> usize {
    while let Some(i) = scene.models().iter().position(|m| m.backdrop) {
        scene.remove(i);
    }
    let Some(subject) = scene.models().first() else {
        return map.spawns.len();
    };
    let (slo, shi) = subject
        .pose
        .as_ref()
        .and_then(|pose| pose.bounds(Mat4::IDENTITY))
        .or_else(|| subject.mesh.bounds())
        .unwrap_or((Vec3::ZERO, Vec3::new(0.0, 0.0, 180.0)));
    let (spot, yaw) = match map.spawns.get(backdrop.spawn % map.spawns.len().max(1)) {
        Some(s) => (s.position, s.yaw),
        None => {
            // No player starts: the middle of the level, from the top.
            let (lo, hi) = map.bounds().unwrap_or((Vec3::ZERO, Vec3::ZERO));
            (
                Vec3::new((lo.x + hi.x) * 0.5, (lo.y + hi.y) * 0.5, hi.z),
                0.0,
            )
        }
    };
    let floor = floor_below(&map, spot + Vec3::Z * 10.0).unwrap_or(spot.z - 40.0);
    let game_scale = subject.mesh.skin.as_ref().map_or(1.0, |s| s.game_scale);
    let feet = Vec3::new((slo.x + shi.x) * 0.5, (slo.y + shi.y) * 0.5, slo.z);
    let xf = Mat4::from_translation(Vec3::new(spot.x, spot.y, floor) + Vec3::from(backdrop.offset))
        * Mat4::from_rotation_z(yaw - MESH_FORWARD_YAW + backdrop.turn.to_radians())
        * Mat4::from_scale(Vec3::splat(game_scale))
        * Mat4::from_translation(-feet);
    scene.set_transform(0, xf);
    let starts = map.spawns.len();
    scene.add_backdrop(map, Mat4::IDENTITY);
    starts
}

/// Renders [`PhotoSettings`] with a GPU device (the viewer's or a headless one).
pub struct PhotoRenderer {
    gpu: ViewportRenderer,
    cache: post::Cache,
}

impl PhotoRenderer {
    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Self {
        PhotoRenderer {
            gpu: ViewportRenderer::new(device, queue),
            cache: post::Cache::default(),
        }
    }

    /// Render `scene` (already posed and placed) at `size` through `camera`.
    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        scene: &Scene,
        settings: &PhotoSettings,
        camera: &OrbitCamera,
        size: [u32; 2],
        supersample: u32,
    ) -> anyhow::Result<image::RgbaImage> {
        let mut lighting = settings.lighting();
        if let Background::Hdri {
            path,
            rotation,
            light_from_hdri: true,
            ..
        } = &settings.background
        {
            let hdri = self.cache.hdri(path)?;
            hdri.light(&mut lighting, *rotation);
        }
        let use_hdr = settings.post.tonemap != ToneMap::Aces
            || settings.camera.dof.enabled
            || settings.post.cinematic_materials
            || lighting.three_point;

        let max_pixels = if use_hdr {
            MAX_RENDER_PIXELS / 2
        } else {
            MAX_RENDER_PIXELS
        };
        let ([w, h], ss, downscaled) = clamp_render_dimensions(size, supersample, max_pixels);
        if downscaled {
            tracing::warn!(
                "clamped photo render size {}x{} -> {w}x{h} (max {} pixels)",
                size[0],
                size[1],
                max_pixels
            );
        }

        let bounds_opt = crate::anim::gltf_pose_bounds(scene).or_else(|| scene.bounds());
        let profile = cinematic::game_profile(scene);
        if lighting.three_point {
            lighting.shadow_softness *= profile.shadow_softness_mult;
        }

        let options = RenderOptions {
            mode: ViewMode::Lit,
            show_grid: false,
            show_bones: false,
            background: [0.0; 3],
            lighting,
            exposure: 1.0,
            filmic: true,
            shadows: settings.post.shadows,
            hdr: use_hdr,
            cinematic_materials: settings.post.cinematic_materials,
            meters_per_unit: profile.meters_per_unit,
            procedural_roughness: profile.procedural_roughness,
            sss_scale: profile.sss_scale,
            coat_scale: profile.coat_scale,
            use_reflection_mask_for_coat: profile.use_reflection_mask_for_coat,
        };
        let view_proj = camera.view_proj(w as f32 / h as f32);
        let has_map = scene.models().iter().any(|m| m.backdrop);

        if use_hdr {
            let want_depth = settings.camera.dof.enabled;
            let capture = self.gpu.capture_hdr(
                device,
                queue,
                scene,
                camera,
                &options,
                [w * ss, h * ss],
                want_depth.then_some([w, h]),
            );
            let subject = post::Canvas::from_hdr_premultiplied(&capture.pixels, w * ss, h * ss, ss);
            let mut canvas =
                post::background_linear(&settings.background, w, h, view_proj, &mut self.cache)?;
            if !has_map && settings.post.ground_shadow > 0.0 {
                if let Some(bounds) = bounds_opt {
                    post::ground_shadow(
                        &mut canvas,
                        view_proj,
                        bounds,
                        settings.post.ground_shadow,
                    );
                    if let Some(key) = &capture.key_shadow {
                        let shadowed = self.gpu.floor_shadow(
                            device,
                            queue,
                            key,
                            view_proj,
                            bounds.0.z,
                            post::CAST_SHADOW_BIAS,
                            [w, h],
                        );
                        post::cast_shadow(&mut canvas, &shadowed, settings.post.ground_shadow);
                    }
                }
            }
            let (auto_dist, _) =
                cinematic::auto_focus_distance(scene, camera, settings.camera.shot);
            let focus_dist = settings.camera.dof.focus_distance.unwrap_or(auto_dist)
                + settings.camera.dof.focus_offset;
            post::finish_hdr(
                &mut canvas,
                subject,
                capture.depth.as_deref(),
                camera,
                focus_dist.max(camera.near_far().0),
                profile.meters_per_unit,
                settings,
                &mut self.cache,
            )?;
            return Ok(canvas.to_image());
        }

        let capture = self
            .gpu
            .capture(device, queue, scene, camera, &options, [w * ss, h * ss]);
        let subject = post::Canvas::from_premultiplied(&capture.pixels, w * ss, h * ss, ss);

        let mut canvas = post::background(&settings.background, w, h, view_proj, &mut self.cache)?;
        if !has_map && settings.post.ground_shadow > 0.0 {
            if let Some(bounds) = bounds_opt {
                post::ground_shadow(&mut canvas, view_proj, bounds, settings.post.ground_shadow);
                if let Some(key) = &capture.key_shadow {
                    let shadowed = self.gpu.floor_shadow(
                        device,
                        queue,
                        key,
                        view_proj,
                        bounds.0.z,
                        post::CAST_SHADOW_BIAS,
                        [w, h],
                    );
                    post::cast_shadow(&mut canvas, &shadowed, settings.post.ground_shadow);
                }
            }
        }
        post::finish(&mut canvas, subject, settings, &mut self.cache)?;
        Ok(canvas.to_image())
    }
}

/// A GPU device without a window, for scripted renders.
pub fn headless_device() -> anyhow::Result<(wgpu::Device, wgpu::Queue)> {
    let instance =
        wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        ..Default::default()
    }))
    .context("no GPU adapter found (a Vulkan, Metal, DX12 or GL driver is needed)")?;
    tracing::info!("render adapter: {:?}", adapter.get_info());
    let limits = adapter.limits();
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("unrealizer-render"),
        required_limits: wgpu::Limits {
            max_texture_dimension_2d: limits.max_texture_dimension_2d,
            ..wgpu::Limits::downlevel_defaults()
        },
        ..Default::default()
    }))
    .context("could not open the GPU device")?;
    Ok((device, queue))
}

/// Fit output dimensions and supersampling within the renderer's pixel budget.
pub(crate) fn clamp_output_dimensions(
    settings: &PhotoSettings,
    size: [u32; 2],
    supersample: u32,
) -> ([u32; 2], u32, bool) {
    let lighting = settings.lighting();
    let use_hdr = settings.post.tonemap != ToneMap::Aces
        || settings.camera.dof.enabled
        || settings.post.cinematic_materials
        || lighting.three_point;
    let max_pixels = if use_hdr {
        MAX_RENDER_PIXELS / 2
    } else {
        MAX_RENDER_PIXELS
    };
    clamp_render_dimensions(size, supersample, max_pixels)
}

/// Fit output dimensions and supersampling within `max_pixels` without OOM.
fn clamp_render_dimensions(
    size: [u32; 2],
    supersample: u32,
    max_pixels: u64,
) -> ([u32; 2], u32, bool) {
    let mut w = size[0].clamp(16, 16384);
    let mut h = size[1].clamp(16, 16384);
    let mut ss = supersample.clamp(1, 4);
    while ss > 1 && (w as u64 * h as u64 * (ss * ss) as u64) > max_pixels {
        ss -= 1;
    }
    let pixels = (w as u64) * (h as u64);
    if pixels <= max_pixels {
        return ([w, h], ss, false);
    }
    let scale = (max_pixels as f64 / pixels as f64).sqrt();
    w = ((w as f64 * scale).floor() as u32).max(16);
    h = ((h as f64 * scale).floor() as u32).max(16);
    if (w as u64) * (h as u64) > max_pixels {
        h = ((max_pixels / w as u64) as u32).max(16);
    }
    ([w, h], 1, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn with_dir(test: impl FnOnce(&Path)) {
        let dir = std::env::temp_dir().join(format!("photo-{}", getrandom::u64().unwrap()));
        std::fs::create_dir(&dir).unwrap();
        test(&dir);
        std::fs::remove_dir_all(dir).unwrap();
    }

    pub(super) fn animated_scene() -> Scene {
        use crate::anim::{RawTrack, Skin, ViewAnimation};
        use unrealizer_core::ir::{IrSkeletalMesh, IrVertex};
        let mut mesh = IrSkeletalMesh::new("test");
        mesh.add_vertex(IrVertex::new([0.0; 3], [0.0; 2]));
        let mut view = ViewMesh::from_ir(&mesh, crate::scene::AssetKind::Character, "test", &[]);
        let walk = ViewAnimation::from_raw_tracks(
            "Walk".into(),
            vec![Some(RawTrack {
                trans_times: vec![0.0, 0.25, 1.0],
                translations: vec![Vec3::ZERO, Vec3::X, Vec3::Y],
                ..Default::default()
            })],
        );
        view.skin = Skin::from_gltf(
            vec![None],
            vec![(Vec3::ZERO, glam::Quat::IDENTITY, Vec3::ONE)],
            vec![Mat4::IDENTITY],
            vec![vec![(0, 1.0)]],
            vec![walk],
        )
        .map(Arc::new);
        let mut scene = Scene::default();
        scene.set_single(view);
        scene
    }

    #[test]
    fn recipe_save_replaces_the_file_atomically() {
        with_dir(|dir| {
            let path = dir.join("shot.json");
            let original = dir.join("original.json");
            let mut settings = PhotoSettings::default();
            settings.save(&path).unwrap();
            std::fs::hard_link(&path, &original).unwrap();
            let bytes = std::fs::read(&original).unwrap();
            settings.width += 1;
            settings.save(&path).unwrap();
            assert_eq!(std::fs::read(&original).unwrap(), bytes);
            assert_eq!(PhotoSettings::load(&path).unwrap().width, settings.width);
        });
    }

    #[test]
    fn gltf_frame_uses_actual_key_time() {
        let mut scene = animated_scene();
        let choice = PoseChoice {
            animation: Some("walk".into()),
            frame: Some(1),
            time: 0.0,
        };
        apply_pose(&mut scene, &choice).unwrap();
        assert_eq!(scene.models()[0].mesh.positions[0], [100.0, 0.0, 0.0]);
    }

    #[test]
    fn map_places_live_and_baked_feet_together() {
        let mut live = animated_scene();
        let mut baked = live.clone();
        let pose = crate::anim::Pose {
            positions: vec![[0.0, 0.0, -20.0]],
            normals: vec![],
            bones: vec![],
        };
        live.set_pose(0, Some(pose.clone()));
        baked.bake_pose(0, pose);
        let mut floor = (*live.models()[0].mesh).clone();
        floor.positions = vec![[-10.0, -10.0, 0.0], [10.0, -10.0, 0.0], [0.0, 10.0, 0.0]];
        floor.indices = vec![0, 1, 2];
        let map = Arc::new(floor);
        place_on_map(&mut live, map.clone(), &MapBackdrop::default());
        place_on_map(&mut baked, map, &MapBackdrop::default());
        assert_eq!(live.models()[0].transform, baked.models()[0].transform);
    }

    #[test]
    fn colours_round_trip_as_hex() {
        let c: Rgb = "#3a4A60".parse().unwrap();
        assert_eq!(c.to_string(), "#3a4a60");
        assert!("#12345".parse::<Rgb>().is_err());
    }

    #[test]
    fn recipe_defaults_fill_missing_fields() {
        let s: PhotoSettings = serde_json::from_str(
            r##"{"width": 800, "background": {"type": "solid", "color": "#ff0000"},
                "overlays": [{"type": "text", "text": "Hi"}]}"##,
        )
        .unwrap();
        assert_eq!(s.width, 800);
        assert_eq!(s.height, 1080);
        assert_eq!(
            s.background,
            Background::Solid {
                color: Rgb::hex(0xff0000)
            }
        );
        assert!(
            matches!(&s.overlays[0], Overlay::Text { size, shadow: true, .. } if *size == 0.07)
        );
        let back: PhotoSettings =
            serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(back, s);
    }

    #[test]
    fn every_style_applies() {
        let mut s = PhotoSettings::default();
        for name in STYLES {
            s.apply_style(name).unwrap();
        }
        // Switching away from cinematic resets portrait lens and DoF.
        s.apply_style("cinematic").unwrap();
        assert!(s.camera.dof.enabled);
        assert_eq!(s.camera.focal_mm, 85.0);
        s.apply_style("neon").unwrap();
        assert!(!s.camera.dof.enabled);
        assert_eq!(s.camera.focal_mm, 50.0);
        assert!(s.apply_style("nope").is_err());
    }

    #[test]
    fn shots_keep_the_subject_in_frame() {
        let mut scene = Scene::default();
        let mut mesh = crate::scene::ViewMesh {
            name: "box".into(),
            kind: crate::scene::AssetKind::StaticMesh,
            source: String::new(),
            meters_per_unit: 0.01,
            positions: vec![[-30.0, -20.0, 0.0], [30.0, 20.0, 180.0]],
            normals: vec![[0.0, 0.0, 1.0]; 2],
            uvs: vec![[0.0; 2]; 2],
            indices: vec![],
            sections: vec![],
            materials: vec![],
            bones: vec![],
            animation_names: vec![],
            morph_target_count: 0,
            skin: None,
            spawns: vec![],
            game: None,
        };
        mesh.repair_normals();
        scene.add(mesh, Mat4::IDENTITY);
        for shot in Shot::ALL {
            for aspect in [16.0 / 9.0, 1.0, 9.0 / 16.0] {
                let cam = shot_camera(
                    &scene,
                    &CameraShot {
                        shot,
                        ..Default::default()
                    },
                    aspect,
                );
                let vp = cam.view_proj(aspect);
                let keep = if shot == Shot::Portrait { 120.0 } else { 0.0 };
                for p in [
                    Vec3::new(-30.0, -20.0, keep),
                    Vec3::new(30.0, 20.0, 180.0),
                    Vec3::new(30.0, -20.0, keep),
                    Vec3::new(-30.0, 20.0, 180.0),
                ] {
                    let ndc = vp.project_point3(p);
                    assert!(
                        ndc.x.abs() <= 1.0 && ndc.y.abs() <= 1.0,
                        "{shot:?} at {aspect}: {p} -> {ndc}"
                    );
                }
            }
        }
    }

    #[test]
    fn floor_is_found_under_a_point() {
        let mut map = crate::scene::ViewMesh {
            name: "floor".into(),
            kind: crate::scene::AssetKind::Map,
            game: None,
            source: String::new(),
            meters_per_unit: 0.01,
            positions: vec![
                [-100.0, -100.0, 5.0],
                [100.0, -100.0, 5.0],
                [0.0, 100.0, 5.0],
                [-100.0, -100.0, 500.0],
                [100.0, -100.0, 500.0],
                [0.0, 100.0, 500.0],
            ],
            normals: vec![],
            uvs: vec![],
            indices: vec![0, 1, 2, 3, 4, 5],
            sections: vec![],
            materials: vec![],
            bones: vec![],
            animation_names: vec![],
            morph_target_count: 0,
            skin: None,
            spawns: vec![],
        };
        map.normals = vec![[0.0, 0.0, 1.0]; 6];
        assert_eq!(floor_below(&map, Vec3::new(0.0, 0.0, 100.0)), Some(5.0));
        assert_eq!(floor_below(&map, Vec3::new(500.0, 0.0, 100.0)), None);
    }

    #[test]
    fn place_on_map_applies_game_scale_and_keeps_feet_on_floor() {
        let mut ir = unrealizer_core::ir::IrSkeletalMesh::new("tiny");
        ir.vertices.push(unrealizer_core::ir::IrVertex::new(
            [0.0, 0.0, 20.0],
            [0.0, 0.0],
        ));
        ir.vertices.push(unrealizer_core::ir::IrVertex::new(
            [0.0, 0.0, 180.0],
            [0.0, 0.0],
        ));
        ir.indices = vec![0, 0, 1];
        ir.sections.push(unrealizer_core::ir::IrMeshSection {
            material_index: 0,
            first_index: 0,
            index_count: 3,
        });
        let mut sk = unrealizer_core::ir::IrSkeleton::new();
        sk.bones.push(unrealizer_core::ir::IrBone::new("root", -1));
        ir.vertices[0]
            .influences
            .push(unrealizer_core::ir::IrInfluence {
                bone: 0,
                weight: 1.0,
            });
        ir.vertices[1]
            .influences
            .push(unrealizer_core::ir::IrInfluence {
                bone: 0,
                weight: 1.0,
            });
        let mut subject = ViewMesh::from_ir(&ir, crate::scene::AssetKind::Character, "t", &[]);
        let mut skin = crate::anim::Skin::from_ir(&ir, &sk, &[]).unwrap();
        skin.game_scale = 0.3125;
        subject.skin = Some(Arc::new(skin));

        let map = Arc::new(crate::scene::ViewMesh {
            name: "floor".into(),
            kind: crate::scene::AssetKind::Map,
            game: None,
            source: String::new(),
            meters_per_unit: 0.01,
            positions: vec![
                [-100.0, -100.0, 10.0],
                [100.0, -100.0, 10.0],
                [0.0, 100.0, 10.0],
            ],
            normals: vec![[0.0, 0.0, 1.0]; 3],
            uvs: vec![],
            indices: vec![0, 1, 2],
            sections: vec![],
            materials: vec![],
            bones: vec![],
            animation_names: vec![],
            morph_target_count: 0,
            skin: None,
            spawns: vec![crate::scene::Spawn {
                position: Vec3::new(0.0, 0.0, 50.0),
                yaw: 0.0,
            }],
        });

        let mut scene = Scene::default();
        scene.set_single(subject);
        place_on_map(&mut scene, map, &MapBackdrop::default());
        let model = &scene.models()[0];
        let foot = model.transform.transform_point3(Vec3::new(0.0, 0.0, 20.0));
        let head = model.transform.transform_point3(Vec3::new(0.0, 0.0, 180.0));
        assert!((foot.z - 10.0).abs() < 1e-4, "foot.z = {}", foot.z);
        assert!(
            ((head.z - foot.z) - 160.0 * 0.3125).abs() < 1e-4,
            "height = {}",
            head.z - foot.z
        );
    }

    #[test]
    fn clamp_render_dimensions_downscales_16k_under_hdr_budget() {
        let max_hdr = MAX_RENDER_PIXELS / 2;
        let ([w, h], ss, downscaled) = clamp_render_dimensions([16384, 16384], 4, max_hdr);
        assert!(downscaled);
        assert_eq!(ss, 1);
        assert!((w as u64) * (h as u64) <= max_hdr);

        let ([ok_w, ok_h], ok_ss, ok_down) = clamp_render_dimensions([1920, 1080], 2, max_hdr);
        assert!(!ok_down);
        assert_eq!([ok_w, ok_h], [1920, 1080]);
        assert_eq!(ok_ss, 2);
    }

    #[test]
    fn parse_size_preset_standard_formats() {
        assert_eq!(parse_size_preset("720p"), Some((1280, 720)));
        assert_eq!(parse_size_preset("1080p"), Some((1920, 1080)));
        assert_eq!(parse_size_preset("16:9"), Some((1920, 1080)));
        assert_eq!(parse_size_preset("1440p"), Some((2560, 1440)));
        assert_eq!(parse_size_preset("4K"), Some((3840, 2160)));
        assert_eq!(parse_size_preset("vertical"), Some((1080, 1920)));
        assert_eq!(parse_size_preset("9:16"), Some((1080, 1920)));
        assert_eq!(parse_size_preset("shorts"), Some((1080, 1920)));
        assert_eq!(parse_size_preset("portrait"), Some((1080, 1350)));
        assert_eq!(parse_size_preset("4:5"), Some((1080, 1350)));
        assert_eq!(parse_size_preset("square"), Some((1080, 1080)));
        assert_eq!(parse_size_preset("1:1"), Some((1080, 1080)));
        assert_eq!(parse_size_preset("card"), Some((1200, 675)));
        assert_eq!(parse_size_preset("banner"), Some((1920, 480)));
        assert_eq!(parse_size_preset("unknown"), None);
    }
}
