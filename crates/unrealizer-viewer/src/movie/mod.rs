// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Movie mode: a shot file (`.movie.json`) that stages a map and characters,
//! moves cameras over time, cuts, fades and titles, and the evaluator that
//! turns a moment of it into an [`OrbitCamera`] and frame effects.
//!
//! The same file is written by the viewer's Movie panel, `unrealizer movie`,
//! the MCP tools, presets and the Matinee importer. Everything is in Unreal
//! space (Z up, Unreal units) and seconds.

pub mod acting;
pub mod audio;
pub mod cast;
pub mod fx;
pub mod matinee;
pub mod panel;
pub mod presets;
pub mod render;
pub mod scenario;

use std::path::{Path, PathBuf};

use anyhow::Context;
use glam::Vec3;
use serde::{Deserialize, Serialize};

use crate::camera::OrbitCamera;
use crate::photo::{self, Anchor, PhotoSettings, Rgb};

/// Current shot file version.
pub const MOVIE_VERSION: u32 = 1;

/// A whole movie. Missing fields take the defaults.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Movie {
    pub version: u32,
    pub title: String,
    pub fps: f32,
    pub width: u32,
    pub height: u32,
    /// Render at this multiple and downsample (1-4).
    pub supersample: u32,
    /// Seconds; when absent, the last key, fade or title decides.
    pub duration: Option<f32>,
    /// A Photo mode style name (`cinematic`, `showcase`, ...) applied first.
    pub style: Option<String>,
    /// Light, background and effects (Photo mode settings). Its size,
    /// camera, pose and map fields are not used by movies.
    pub photo: Option<PhotoSettings>,
    /// The set: a map file drawn as scenery.
    pub map: Option<PathBuf>,
    pub actors: Vec<Actor>,
    pub cameras: Vec<CameraTrack>,
    /// Which camera is live from when. Empty: the first camera throughout.
    pub cuts: Vec<Cut>,
    /// Colour over the frame: 0 clear, 1 solid.
    pub fade: Vec<FadeKey>,
    pub titles: Vec<Title>,
    /// Persistent image/logo/text overlays drawn on every frame (same format as Photo mode).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub overlays: Vec<crate::photo::Overlay>,
    /// Background music, mixed under everything else.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub music: Option<Music>,
    /// One-off sounds (voice lines, stingers) at a time, optionally placed
    /// on an actor so they pan and fade with distance.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub sounds: Vec<SoundCue>,
    /// Sound for a footstep; empty uses the game's own when it can be found.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub footstep: Option<SoundRef>,
    /// Where the movie came from (Matinee import, preset), for display.
    pub source: Option<String>,
}

impl Default for Movie {
    fn default() -> Self {
        Movie {
            version: MOVIE_VERSION,
            title: String::new(),
            fps: 30.0,
            width: 1920,
            height: 1080,
            supersample: 2,
            duration: None,
            style: None,
            photo: None,
            map: None,
            actors: Vec::new(),
            cameras: Vec::new(),
            cuts: Vec::new(),
            fade: Vec::new(),
            titles: Vec::new(),
            overlays: Vec::new(),
            music: None,
            sounds: Vec::new(),
            footstep: None,
            source: None,
        }
    }
}

/// A character, weapon or prop placed in the set.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Actor {
    pub id: String,
    /// Package, glTF or recipe file.
    pub source: PathBuf,
    /// Object inside `source` (e.g. `Anubis`).
    pub asset: Option<String>,
    /// Feet position, Unreal units.
    pub position: [f32; 3],
    /// Facing, degrees (0 faces +X).
    pub yaw: f32,
    pub scale: f32,
    /// Stand on this player start of the map instead of `position`.
    pub spawn: Option<usize>,
    /// Animations that play on top of walking and idling (see
    /// [`acting`]): gestures, taunts, hits, deaths.
    pub anims: Vec<AnimClip>,
    /// Walk or run somewhere at a time; the right animation plays itself.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub moves: Vec<Move>,
    /// Turn to face this actor when standing still (and while firing at it).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub face: Option<String>,
    /// Standing animation; default `Idle_Rifle`/`Idle_Biggun` with a weapon,
    /// else `Idle_Rest`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub idle: Option<String>,
    /// A weapon held in the hand.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub weapon: Option<WeaponSpec>,
    /// Bursts of fire from the weapon (or the hand without one).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub fire: Vec<Fire>,
    /// Play footstep sounds while walking or running.
    pub footsteps: bool,
}

impl Default for Actor {
    fn default() -> Self {
        Actor {
            id: "actor".into(),
            source: PathBuf::new(),
            asset: None,
            position: [0.0; 3],
            yaw: 0.0,
            scale: 1.0,
            spawn: None,
            anims: Vec::new(),
            moves: Vec::new(),
            face: None,
            idle: None,
            weapon: None,
            fire: Vec::new(),
            footsteps: true,
        }
    }
}

/// How an actor gets somewhere.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Gait {
    #[default]
    Run,
    Walk,
    Crouch,
}

impl Gait {
    /// UT2004 speeds: `GroundSpeed` 440, walking and crouching at 40 %.
    pub fn speed(self) -> f32 {
        match self {
            Gait::Run => 440.0,
            Gait::Walk | Gait::Crouch => 176.0,
        }
    }

    pub fn anim(self) -> &'static str {
        match self {
            Gait::Run => "RunF",
            Gait::Walk => "WalkF",
            Gait::Crouch => "CrouchF",
        }
    }
}

/// Go to `to` (offset from where the actor started, Unreal units) or up to
/// another actor, starting at `start` seconds (or when the previous move
/// ends, if later).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Move {
    pub start: f32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to: Option<[f32; 3]>,
    /// Walk up to this actor instead, stopping `stop_short` units away.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to_actor: Option<String>,
    pub stop_short: f32,
    pub gait: Gait,
    /// Units per second; default from the gait.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub speed: Option<f32>,
}

impl Default for Move {
    fn default() -> Self {
        Move {
            start: 0.0,
            to: None,
            to_actor: None,
            stop_short: 150.0,
            gait: Gait::Run,
            speed: None,
        }
    }
}

/// A weapon mesh attached to a bone (UT2004: a `*_3rd` mesh on `righthand`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WeaponSpec {
    pub source: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub asset: Option<String>,
    pub bone: String,
    /// Extra offset in the bone's frame, Unreal units.
    pub offset: [f32; 3],
    /// Extra turn in the bone's frame: pitch, yaw, roll degrees.
    pub rot: [f32; 3],
    pub scale: f32,
    /// `rifle` or `biggun` (which UT2004 aim and fire animations to use);
    /// default from the weapon's name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hold: Option<String>,
}

impl Default for WeaponSpec {
    fn default() -> Self {
        WeaponSpec {
            source: PathBuf::new(),
            asset: None,
            bone: "righthand".into(),
            offset: [0.0; 3],
            rot: [0.0; 3],
            scale: 1.0,
            hold: None,
        }
    }
}

impl WeaponSpec {
    /// True for the heavy weapons UT2004 holds at the hip.
    pub fn is_biggun(&self) -> bool {
        if let Some(h) = &self.hold {
            return h.eq_ignore_ascii_case("biggun");
        }
        let name = self
            .asset
            .clone()
            .unwrap_or_else(|| self.source.to_string_lossy().into_owned())
            .to_ascii_lowercase();
        [
            "minigun",
            "flak",
            "rocket",
            "redeemer",
            "painter",
            "ballauncher",
        ]
        .iter()
        .any(|k| name.contains(k))
    }
}

/// What a shot looks like.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FireKind {
    /// Bullets: muzzle flash, a fast tracer, sparks (minigun, assault rifle).
    #[default]
    Tracer,
    /// An instant beam (shock rifle, link gun, lightning gun).
    Beam,
    /// A slower glowing bolt (rockets, flak, bio).
    Bolt,
}

/// A burst of fire.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Fire {
    pub start: f32,
    pub duration: f32,
    /// Shots per second.
    pub rate: f32,
    pub kind: FireKind,
    /// Linear colour; default from the kind.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color: Option<[f32; 3]>,
    /// Aim at this actor's chest...
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// ...or at this point; neither: straight ahead.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub at: Option<[f32; 3]>,
    /// Scatter around the aim point, Unreal units.
    pub spread: f32,
    /// Played once per shot.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sound: Option<SoundRef>,
}

impl Default for Fire {
    fn default() -> Self {
        Fire {
            start: 0.0,
            duration: 1.0,
            rate: 8.0,
            kind: FireKind::Tracer,
            color: None,
            target: None,
            at: None,
            spread: 24.0,
            sound: None,
        }
    }
}

impl Fire {
    pub fn color(&self) -> [f32; 3] {
        self.color.unwrap_or(match self.kind {
            FireKind::Tracer => [1.0, 0.75, 0.35],
            FireKind::Beam => [0.55, 0.35, 1.0],
            FireKind::Bolt => [1.0, 0.45, 0.15],
        })
    }

    /// Shot times of the burst.
    pub fn shots(&self) -> Vec<f32> {
        let n = (self.duration * self.rate).floor().max(1.0) as usize;
        let gap = 1.0 / self.rate.max(0.1);
        (0..n.min(100_000))
            .map(|i| self.start + i as f32 * gap)
            .collect()
    }
}

/// A sound: a file (.wav .ogg .mp3 ...) or an object inside a package
/// (`.uax`, `.u`, `.umx`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct SoundRef {
    pub file: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub object: Option<String>,
    /// 0..1 and up; default 1.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub volume: Option<f32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Music {
    #[serde(flatten)]
    pub sound: SoundRef,
    /// Movie time the music starts.
    pub start: f32,
    /// Seconds into the track at `start`.
    pub offset: f32,
    pub fade_in: f32,
    pub fade_out: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct SoundCue {
    pub t: f32,
    #[serde(flatten)]
    pub sound: SoundRef,
    /// Place the sound on this actor (pan and distance).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub actor: Option<String>,
}

/// Play `name` from `start` until the next clip starts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AnimClip {
    pub start: f32,
    pub name: String,
    pub rate: f32,
    #[serde(rename = "loop")]
    pub looping: bool,
    /// Seconds into the animation at `start`.
    pub offset: f32,
    /// Stop here (looping clips); default: a looping clip runs until the
    /// next full-body clip, a one-shot until it ends.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end: Option<f32>,
    /// Keep the last frame after a one-shot ends (deaths, poses).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub hold: bool,
    /// Upper body only (from the spine up); the legs keep walking.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub upper: bool,
}

impl Default for AnimClip {
    fn default() -> Self {
        AnimClip {
            start: 0.0,
            name: String::new(),
            rate: 1.0,
            looping: true,
            offset: 0.0,
            end: None,
            hold: false,
            upper: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Interp {
    /// Centripetal Catmull-Rom through the keys.
    #[default]
    Smooth,
    Linear,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct CameraTrack {
    pub id: String,
    pub interp: Interp,
    pub keys: Vec<CameraKey>,
}

/// One camera key. Aim with `look_at` (a point) or `rot`; lens with `fov`
/// (Unreal style: horizontal degrees on a 4:3 screen) or `focal_mm`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct CameraKey {
    pub t: f32,
    pub pos: [f32; 3],
    /// Pitch, yaw, roll in degrees (Unreal rotator order). Roll is kept in
    /// the file but not drawn yet.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rot: Option<[f32; 3]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub look_at: Option<[f32; 3]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fov: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub focal_mm: Option<f32>,
    /// Focus distance for Depth of Field, Unreal units.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub focus: Option<f32>,
    /// Jump here instead of moving from the previous key.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub cut: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct Cut {
    pub t: f32,
    pub camera: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FadeKey {
    pub t: f32,
    pub amount: f32,
    /// 0-1 RGB as shown on screen.
    pub color: [f32; 3],
}

impl Default for FadeKey {
    fn default() -> Self {
        FadeKey {
            t: 0.0,
            amount: 0.0,
            color: [0.0; 3],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Title {
    pub start: f32,
    pub end: f32,
    pub text: String,
    pub subtitle: Option<String>,
    /// Seconds to fade in and out.
    pub fade: f32,
    pub anchor: Anchor,
    /// Letter height as a fraction of the frame height.
    pub size: f32,
}

impl Default for Title {
    fn default() -> Self {
        Title {
            start: 0.0,
            end: 3.0,
            text: String::new(),
            subtitle: None,
            fade: 0.5,
            anchor: Anchor::BottomLeft,
            size: 0.08,
        }
    }
}

/// Where a camera is and how it sees at one moment.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CameraState {
    pub eye: Vec3,
    /// Degrees.
    pub pitch: f32,
    pub yaw: f32,
    /// Vertical field of view, radians.
    pub fov_y: f32,
    pub focus: Option<f32>,
}

impl CameraState {
    pub fn forward(&self) -> Vec3 {
        let (p, y) = (self.pitch.to_radians(), self.yaw.to_radians());
        Vec3::new(p.cos() * y.cos(), p.cos() * y.sin(), p.sin())
    }

    /// The orbit camera that looks the same way. `depth` sets its target
    /// distance, which also sets the clip planes (near = depth / 200).
    pub fn orbit(&self, depth: f32) -> OrbitCamera {
        let d = depth.max(1.0);
        let f = self.forward();
        OrbitCamera {
            target: self.eye + f * d,
            yaw: (-f.y).atan2(-f.x),
            pitch: (-f.z).clamp(-1.0, 1.0).asin().clamp(-1.55, 1.55),
            distance: d,
            fov_y: self.fov_y.clamp(0.05, 3.0),
        }
    }
}

/// Unreal FOV (horizontal degrees at 4:3) to a vertical FOV in radians,
/// so a widescreen frame shows what a 4:3 player saw, plus the sides.
pub fn unreal_fov_to_vertical(fov_deg: f32) -> f32 {
    2.0 * ((fov_deg.clamp(1.0, 170.0).to_radians() * 0.5).tan() * 0.75).atan()
}

/// Inverse of [`unreal_fov_to_vertical`].
pub fn vertical_to_unreal_fov(fov_y: f32) -> f32 {
    (2.0 * ((fov_y * 0.5).tan() / 0.75).atan()).to_degrees()
}

/// Unreal rotator units (65536 per turn) to degrees.
pub fn rot_units_to_deg(u: f32) -> f32 {
    u * 360.0 / 65536.0
}

impl Movie {
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let text =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        let mut m: Movie = serde_json::from_str(&text)
            .with_context(|| format!("{} is not a valid movie file", path.display()))?;
        if m.version > MOVIE_VERSION {
            anyhow::bail!(
                "{} is movie file version {}; this Unrealizer reads up to {MOVIE_VERSION}",
                path.display(),
                m.version
            );
        }
        // Relative paths are relative to the movie file; anchor against an
        // absolute base directory so load -> save -> reload never doubles prefixes.
        let raw_base = path.parent().unwrap_or(Path::new(""));
        let base = if raw_base.is_relative() {
            std::env::current_dir()
                .map(|d| d.join(raw_base))
                .unwrap_or_else(|_| raw_base.to_path_buf())
        } else {
            raw_base.to_path_buf()
        };
        let fix = |p: &mut PathBuf| {
            if p.is_relative() && !p.has_root() && !p.as_os_str().is_empty() {
                *p = base.join(&*p);
            }
        };
        if let Some(map) = m.map.as_mut() {
            fix(map);
        }
        for a in &mut m.actors {
            fix(&mut a.source);
            if let Some(w) = a.weapon.as_mut() {
                fix(&mut w.source);
            }
            for f in &mut a.fire {
                if let Some(s) = f.sound.as_mut() {
                    fix(&mut s.file);
                }
            }
        }
        if let Some(music) = m.music.as_mut() {
            fix(&mut music.sound.file);
        }
        for c in &mut m.sounds {
            fix(&mut c.sound.file);
        }
        if let Some(f) = m.footstep.as_mut() {
            fix(&mut f.file);
        }
        let fix_overlays = |overlays: &mut [photo::Overlay]| {
            for ov in overlays {
                match ov {
                    photo::Overlay::Logo { path, .. } => fix(path),
                    photo::Overlay::Text { font: Some(p), .. } => fix(p),
                    photo::Overlay::Text { font: None, .. } => {}
                }
            }
        };
        fix_overlays(&mut m.overlays);
        if let Some(p) = m.photo.as_mut() {
            if let photo::Background::Image { path, .. } | photo::Background::Hdri { path, .. } =
                &mut p.background
            {
                let typed = path.clone();
                fix(path);
                // Older versions read it from the working folder; keep that working.
                if !path.exists() && typed.exists() {
                    *path = std::path::absolute(&typed).unwrap_or(typed);
                }
            }
            fix_overlays(&mut p.overlays);
        }
        m.normalize();
        Ok(m)
    }

    fn shot_json(&self) -> anyhow::Result<String> {
        Ok(serde_json::to_string_pretty(self)? + "\n")
    }

    /// A generated or typed destination may repeat an identical export.
    pub fn check_shot_path(&self, path: &Path) -> anyhow::Result<()> {
        if path.try_exists()? {
            let json = self.shot_json()?;
            if std::fs::metadata(path)?.len() != json.len() as u64
                || std::fs::read(path)? != json.as_bytes()
            {
                anyhow::bail!(
                    "{} already exists with different content; choose another shot file",
                    path.display()
                );
            }
        }
        Ok(())
    }

    /// Protect every file the movie needs, including assets used only for sound.
    pub fn output_guard(&self) -> unrealizer_core::files::OutputGuard {
        let mut guard = unrealizer_core::files::OutputGuard::new(&self.map);
        for a in &self.actors {
            guard.protect(&a.source);
            if let Some(w) = &a.weapon {
                guard.protect(&w.source);
            }
            for sound in a.fire.iter().filter_map(|f| f.sound.as_ref()) {
                guard.protect(&sound.file);
            }
        }
        for s in self
            .sounds
            .iter()
            .map(|c| &c.sound)
            .chain(self.music.iter().map(|m| &m.sound))
            .chain(&self.footstep)
        {
            guard.protect(&s.file);
        }
        if let Some(p) = &self.photo {
            if let photo::Background::Image { path, .. } | photo::Background::Hdri { path, .. } =
                &p.background
            {
                guard.protect(path);
            }
        }
        for overlay in self
            .overlays
            .iter()
            .chain(self.photo.iter().flat_map(|p| &p.overlays))
        {
            match overlay {
                photo::Overlay::Logo { path, .. }
                | photo::Overlay::Text {
                    font: Some(path), ..
                } => guard.protect(path),
                _ => {}
            }
        }
        guard
    }

    pub fn save(&self, path: &Path) -> anyhow::Result<()> {
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir)?;
        }
        unrealizer_core::files::write_atomic(path, self.shot_json()?.as_bytes())
            .with_context(|| format!("writing {}", path.display()))
    }

    /// Sort every track by time.
    pub fn normalize(&mut self) {
        let by_t = |a: f32, b: f32| a.total_cmp(&b);
        for c in &mut self.cameras {
            c.keys.sort_by(|a, b| by_t(a.t, b.t));
        }
        for a in &mut self.actors {
            a.anims.sort_by(|x, y| by_t(x.start, y.start));
            a.moves.sort_by(|x, y| by_t(x.start, y.start));
            a.fire.sort_by(|x, y| by_t(x.start, y.start));
        }
        self.cuts.sort_by(|a, b| by_t(a.t, b.t));
        self.fade.sort_by(|a, b| by_t(a.t, b.t));
        self.fps = self.fps.clamp(1.0, 240.0);
    }

    /// Length in seconds.
    pub fn duration(&self) -> f32 {
        if let Some(d) = self.duration {
            return d.max(0.0);
        }
        let mut end: f32 = 0.0;
        for c in &self.cameras {
            if let Some(k) = c.keys.last() {
                end = end.max(k.t);
            }
        }
        for f in &self.fade {
            end = end.max(f.t);
        }
        for t in &self.titles {
            end = end.max(t.end);
        }
        for a in &self.actors {
            for f in &a.fire {
                end = end.max(f.start + f.duration);
            }
        }
        if end <= 0.0 {
            5.0
        } else {
            end
        }
    }

    pub fn frame_count(&self) -> u32 {
        ((self.duration() * self.fps).round() as u32).max(1)
    }

    /// The camera live at `t`.
    pub fn live_camera(&self, t: f32) -> Option<&CameraTrack> {
        let id = self
            .cuts
            .iter()
            .rev()
            .find(|c| c.t <= t)
            .or(self.cuts.first())
            .map(|c| c.camera.as_str());
        match id {
            Some(id) => self
                .cameras
                .iter()
                .find(|c| c.id == id)
                .or(self.cameras.first()),
            None => self.cameras.first(),
        }
    }

    pub fn camera_at(&self, t: f32) -> Option<CameraState> {
        self.live_camera(t).and_then(|c| c.eval(t))
    }

    /// Fade amount and colour at `t`.
    pub fn fade_at(&self, t: f32) -> (f32, [f32; 3]) {
        let keys = &self.fade;
        let Some(first) = keys.first() else {
            return (0.0, [0.0; 3]);
        };
        if t <= first.t {
            return (first.amount.clamp(0.0, 1.0), first.color);
        }
        for w in keys.windows(2) {
            let (a, b) = (w[0], w[1]);
            if t <= b.t {
                let u = if b.t > a.t {
                    (t - a.t) / (b.t - a.t)
                } else {
                    1.0
                };
                let mix = |x: f32, y: f32| x + (y - x) * u;
                return (
                    mix(a.amount, b.amount).clamp(0.0, 1.0),
                    [0, 1, 2].map(|i| mix(a.color[i], b.color[i])),
                );
            }
        }
        let last = keys[keys.len() - 1];
        (last.amount.clamp(0.0, 1.0), last.color)
    }

    /// Photo settings for every frame (style, then the file's own).
    pub fn photo_settings(&self) -> anyhow::Result<PhotoSettings> {
        let mut s = self.photo.clone().unwrap_or_default();
        if let Some(style) = &self.style {
            s.apply_style(style)?;
            if let Some(p) = &self.photo {
                // A field left out reads as the default, so only changed fields count.
                let defaults = PhotoSettings::default();
                macro_rules! restore {
                    ($($field:ident$(.$part:ident)*),*) => {
                        $(if p.$field$(.$part)* != defaults.$field$(.$part)* {
                            s.$field$(.$part)* = p.$field$(.$part)*.clone();
                        })*
                    };
                }
                restore!(
                    background,
                    light,
                    light_angle,
                    camera.focal_mm,
                    camera.exact,
                    camera.dof.enabled,
                    camera.dof.fstop,
                    camera.dof.focus_distance,
                    camera.dof.focus_offset,
                    post.look,
                    post.tonemap,
                    post.cinematic_materials,
                    post.bloom,
                    post.bloom_threshold,
                    post.outline,
                    post.outline_color,
                    post.vignette,
                    post.exposure,
                    post.contrast,
                    post.saturation,
                    post.grain,
                    post.ground_shadow,
                    post.shadows
                );
            }
        }
        s.width = self.width;
        s.height = self.height;
        s.supersample = self.supersample;
        s.map = None;
        s.overlays.extend(self.overlays.iter().cloned());
        Ok(s)
    }
}

impl Title {
    /// Opacity at `t` (0 outside the title's time).
    pub fn opacity(&self, t: f32) -> f32 {
        if t < self.start || t > self.end {
            return 0.0;
        }
        if self.fade <= 0.0 {
            return 1.0;
        }
        ((t - self.start) / self.fade)
            .min((self.end - t) / self.fade)
            .clamp(0.0, 1.0)
    }
}

impl AnimClip {
    fn effective_looping(&self) -> bool {
        self.looping && !self.hold
    }

    /// Seconds into the animation at movie time `t`.
    pub fn local_time(&self, t: f32, anim_duration: f32) -> f32 {
        let local = (t - self.start).max(0.0) * self.rate + self.offset;
        if anim_duration <= 0.0 {
            0.0
        } else if self.effective_looping() {
            local.rem_euclid(anim_duration)
        } else {
            local.clamp(0.0, anim_duration)
        }
    }
}

impl Actor {
    /// The clip playing at `t`.
    pub fn clip_at(&self, t: f32) -> Option<&AnimClip> {
        self.anims
            .iter()
            .rev()
            .find(|c| c.start <= t)
            .or(self.anims.first())
    }
}

/// Aim of a key as (pitch, yaw) degrees, if it has one.
fn key_aim(k: &CameraKey) -> Option<[f32; 2]> {
    if let Some(target) = k.look_at {
        let d = Vec3::from(target) - Vec3::from(k.pos);
        if d.length_squared() > 1e-6 {
            let d = d.normalize();
            return Some([d.z.asin().to_degrees(), d.y.atan2(d.x).to_degrees()]);
        }
    }
    // Pitch is stored in any turn (Unreal rotators wrap); bring it to -180..180.
    k.rot
        .map(|r| [(r[0] + 180.0).rem_euclid(360.0) - 180.0, r[1]])
}

fn key_fov(k: &CameraKey) -> Option<f32> {
    match (k.fov, k.focal_mm) {
        (Some(f), _) => Some(unreal_fov_to_vertical(f)),
        (None, Some(mm)) => Some(photo::focal_to_fov(mm)),
        _ => None,
    }
}

/// Centripetal Catmull-Rom between `p1` and `p2` at `u` in 0..1.
pub fn catmull_rom(p0: Vec3, p1: Vec3, p2: Vec3, p3: Vec3, u: f32) -> Vec3 {
    let knot = |a: Vec3, b: Vec3| (a.distance(b)).sqrt().max(1e-4);
    let t0 = 0.0;
    let t1 = t0 + knot(p0, p1);
    let t2 = t1 + knot(p1, p2);
    let t3 = t2 + knot(p2, p3);
    let t = t1 + (t2 - t1) * u.clamp(0.0, 1.0);
    let a1 = p0 * ((t1 - t) / (t1 - t0)) + p1 * ((t - t0) / (t1 - t0));
    let a2 = p1 * ((t2 - t) / (t2 - t1)) + p2 * ((t - t1) / (t2 - t1));
    let a3 = p2 * ((t3 - t) / (t3 - t2)) + p3 * ((t - t2) / (t3 - t2));
    let b1 = a1 * ((t2 - t) / (t2 - t0)) + a2 * ((t - t0) / (t2 - t0));
    let b2 = a2 * ((t3 - t) / (t3 - t1)) + a3 * ((t - t1) / (t3 - t1));
    b1 * ((t2 - t) / (t2 - t1)) + b2 * ((t - t1) / (t2 - t1))
}

/// Uniform Catmull-Rom for scalars (angles already unwrapped).
fn catmull_scalar(p0: f32, p1: f32, p2: f32, p3: f32, u: f32) -> f32 {
    let u2 = u * u;
    let u3 = u2 * u;
    0.5 * ((2.0 * p1)
        + (-p0 + p2) * u
        + (2.0 * p0 - 5.0 * p1 + 4.0 * p2 - p3) * u2
        + (-p0 + 3.0 * p1 - 3.0 * p2 + p3) * u3)
}

/// `b` moved by whole turns to be within 180 degrees of `a`.
fn unwrap_deg(a: f32, b: f32) -> f32 {
    a + (b - a + 180.0).rem_euclid(360.0) - 180.0
}

impl CameraTrack {
    /// Evaluate the track at `t` (clamped to its keys).
    pub fn eval(&self, t: f32) -> Option<CameraState> {
        let keys = &self.keys;
        let first = keys.first()?;
        // Fill lens and aim from the nearest key that has them.
        let fov_of = |i: usize| -> f32 {
            (0..keys.len())
                .map(|d| [i.checked_sub(d), Some(i + d)])
                .flat_map(|c| c.into_iter().flatten())
                .filter(|&j| j < keys.len())
                .find_map(|j| key_fov(&keys[j]))
                .unwrap_or_else(|| unreal_fov_to_vertical(90.0))
        };
        let aim_of = |i: usize| -> [f32; 2] {
            (0..keys.len())
                .map(|d| [i.checked_sub(d), Some(i + d)])
                .flat_map(|c| c.into_iter().flatten())
                .filter(|&j| j < keys.len())
                .find_map(|j| key_aim(&keys[j]))
                .unwrap_or([0.0, 0.0])
        };
        let state = |i: usize| CameraState {
            eye: Vec3::from(keys[i].pos),
            pitch: aim_of(i)[0],
            yaw: aim_of(i)[1],
            fov_y: fov_of(i),
            focus: keys[i].focus,
        };
        if keys.len() == 1 || t <= first.t {
            return Some(state(0));
        }
        let last = keys.len() - 1;
        if t >= keys[last].t {
            return Some(state(last));
        }
        // The key interval holding t.
        let i = keys
            .partition_point(|k| k.t <= t)
            .saturating_sub(1)
            .min(last - 1);
        let (k1, k2) = (&keys[i], &keys[i + 1]);
        if k2.cut {
            return Some(state(i));
        }
        let u = if k2.t > k1.t {
            ((t - k1.t) / (k2.t - k1.t)).clamp(0.0, 1.0)
        } else {
            1.0
        };
        // Neighbours inside the same cut segment, mirrored at the ends.
        let has_prev = i > 0 && !k1.cut;
        let has_next = i + 2 <= last && !keys[i + 2].cut;
        let s1 = state(i);
        let s2 = state(i + 1);
        let s0 = if has_prev { state(i - 1) } else { s1 };
        let s3 = if has_next { state(i + 2) } else { s2 };

        let lerp = |a: f32, b: f32| a + (b - a) * u;
        let (eye, pitch, yaw, fov_y);
        // Unwrap yaw along the four keys.
        let y1 = s1.yaw;
        let y0 = unwrap_deg(y1, s0.yaw);
        let y2 = unwrap_deg(y1, s2.yaw);
        let y3 = unwrap_deg(y2, s3.yaw);
        match self.interp {
            Interp::Linear => {
                eye = s1.eye.lerp(s2.eye, u);
                pitch = lerp(s1.pitch, s2.pitch);
                yaw = lerp(y1, y2);
                fov_y = lerp(s1.fov_y, s2.fov_y);
            }
            Interp::Smooth => {
                let p0 = if has_prev {
                    s0.eye
                } else {
                    s1.eye * 2.0 - s2.eye
                };
                let p3 = if has_next {
                    s3.eye
                } else {
                    s2.eye * 2.0 - s1.eye
                };
                eye = if s1.eye.distance_squared(s2.eye) < 1e-8 {
                    s1.eye
                } else {
                    catmull_rom(p0, s1.eye, s2.eye, p3, u)
                };
                let end = |prev: bool, a: f32, b: f32, c: f32| if prev { a } else { 2.0 * b - c };
                pitch = catmull_scalar(
                    end(has_prev, s0.pitch, s1.pitch, s2.pitch),
                    s1.pitch,
                    s2.pitch,
                    end(has_next, s3.pitch, s2.pitch, s1.pitch),
                    u,
                )
                .clamp(-89.0, 89.0);
                yaw = catmull_scalar(
                    end(has_prev, y0, y1, y2),
                    y1,
                    y2,
                    end(has_next, y3, y2, y1),
                    u,
                );
                fov_y = catmull_scalar(
                    end(has_prev, s0.fov_y, s1.fov_y, s2.fov_y),
                    s1.fov_y,
                    s2.fov_y,
                    end(has_next, s3.fov_y, s2.fov_y, s1.fov_y),
                    u,
                )
                .max(0.05);
            }
        }
        // Look-at keys: aim at the moving target instead of blending angles.
        let (pitch, yaw) = match (k1.look_at, k2.look_at) {
            (Some(a), Some(b)) => {
                let target = Vec3::from(a).lerp(Vec3::from(b), u);
                let d = target - eye;
                if d.length_squared() > 1e-6 {
                    let d = d.normalize();
                    (d.z.asin().to_degrees(), d.y.atan2(d.x).to_degrees())
                } else {
                    (pitch, yaw)
                }
            }
            _ => (pitch, yaw),
        };
        let focus = match (s1.focus, s2.focus) {
            (Some(a), Some(b)) => Some(lerp(a, b)),
            (a, b) => a.or(b),
        };
        Some(CameraState {
            eye,
            pitch,
            yaw,
            fov_y,
            focus,
        })
    }
}

/// Text for one title, subtitle on its own line in a smaller size.
pub fn title_lines(t: &Title) -> Vec<(String, f32, Rgb)> {
    let mut out = vec![(t.text.clone(), t.size, Rgb::hex(0xffffff))];
    if let Some(sub) = t.subtitle.as_ref().filter(|s| !s.is_empty()) {
        out.push((sub.clone(), t.size * 0.45, Rgb::hex(0xc8d2e0)));
    }
    out
}

#[cfg(test)]
fn test_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("movie-{label}-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    dir
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(t: f32, pos: [f32; 3], yaw: f32) -> CameraKey {
        CameraKey {
            t,
            pos,
            rot: Some([0.0, yaw, 0.0]),
            ..Default::default()
        }
    }

    #[test]
    fn smooth_track_hits_every_key_and_stays_continuous() {
        let track = CameraTrack {
            id: "a".into(),
            interp: Interp::Smooth,
            keys: vec![
                key(0.0, [0.0, 0.0, 0.0], 0.0),
                key(1.0, [100.0, 0.0, 0.0], 90.0),
                key(2.0, [100.0, 100.0, 0.0], 180.0),
                key(3.0, [0.0, 100.0, 50.0], 270.0),
            ],
        };
        for k in &track.keys {
            let s = track.eval(k.t).unwrap();
            assert!(
                s.eye.distance(Vec3::from(k.pos)) < 1e-3,
                "key {} missed",
                k.t
            );
        }
        let mut prev = track.eval(0.0).unwrap();
        let mut t = 0.0;
        while t < 3.0 {
            t += 0.01;
            let s = track.eval(t).unwrap();
            assert!(s.eye.distance(prev.eye) < 5.0, "jump at {t}");
            assert!((s.yaw - prev.yaw).abs() < 5.0, "yaw jump at {t}");
            prev = s;
        }
        // 270 is reached the short way (keeps turning, never spins back).
        assert!((track.eval(3.0).unwrap().yaw - 270.0).abs() < 1e-3);
        assert!(track.eval(2.5).unwrap().yaw > 180.0);
    }

    #[test]
    fn wrapped_pitch_reads_as_looking_down() {
        let mut k = key(0.0, [0.0; 3], 0.0);
        k.rot = Some([351.0, 0.0, 0.0]);
        let track = CameraTrack {
            id: "a".into(),
            interp: Interp::Smooth,
            keys: vec![k.clone(), CameraKey { t: 1.0, ..k }],
        };
        assert!((track.eval(0.5).unwrap().pitch + 9.0).abs() < 1e-3);
    }

    #[test]
    fn yaw_takes_the_short_way_round() {
        let track = CameraTrack {
            id: "a".into(),
            interp: Interp::Linear,
            keys: vec![key(0.0, [0.0; 3], 350.0), key(1.0, [0.0; 3], 10.0)],
        };
        let mid = track.eval(0.5).unwrap().yaw.rem_euclid(360.0);
        assert!(mid < 1.0 || mid > 359.0, "{mid}");
    }

    #[test]
    fn cut_keys_jump_without_blending() {
        let mut b = key(1.0, [1000.0, 0.0, 0.0], 0.0);
        b.cut = true;
        let track = CameraTrack {
            id: "a".into(),
            interp: Interp::Smooth,
            keys: vec![
                key(0.0, [0.0; 3], 0.0),
                b,
                key(2.0, [1100.0, 0.0, 0.0], 0.0),
            ],
        };
        assert_eq!(track.eval(0.99).unwrap().eye, Vec3::ZERO);
        assert!(track.eval(1.0).unwrap().eye.x >= 1000.0 - 1e-3);
        // No overshoot back towards the pre-cut key.
        assert!(track.eval(1.01).unwrap().eye.x >= 1000.0);
    }

    #[test]
    fn look_at_keys_aim_at_the_target() {
        let track = CameraTrack {
            id: "a".into(),
            interp: Interp::Smooth,
            keys: vec![
                CameraKey {
                    t: 0.0,
                    pos: [-200.0, 0.0, 0.0],
                    look_at: Some([0.0, 0.0, 0.0]),
                    ..Default::default()
                },
                CameraKey {
                    t: 1.0,
                    pos: [0.0, -200.0, 0.0],
                    look_at: Some([0.0, 0.0, 0.0]),
                    ..Default::default()
                },
            ],
        };
        for t in [0.0, 0.3, 0.7, 1.0] {
            let s = track.eval(t).unwrap();
            let to_target = (Vec3::ZERO - s.eye).normalize();
            assert!(s.forward().dot(to_target) > 0.999, "t={t}");
        }
    }

    #[test]
    fn orbit_camera_matches_the_state() {
        let s = CameraState {
            eye: Vec3::new(10.0, 20.0, 30.0),
            pitch: -20.0,
            yaw: 135.0,
            fov_y: 1.0,
            focus: None,
        };
        let o = s.orbit(500.0);
        assert!(o.eye().distance(s.eye) < 1e-2);
        let f = (o.target - o.eye()).normalize();
        assert!(f.dot(s.forward()) > 0.9999);
    }

    #[test]
    fn fov_conversion_round_trips_and_90_is_4_3() {
        let v = unreal_fov_to_vertical(90.0);
        assert!((v.to_degrees() - 73.74).abs() < 0.05);
        assert!((vertical_to_unreal_fov(v) - 90.0).abs() < 1e-3);
    }

    #[test]
    fn fades_titles_and_clips_follow_time() {
        let m = Movie {
            fade: vec![
                FadeKey {
                    t: 0.0,
                    amount: 1.0,
                    color: [0.0; 3],
                },
                FadeKey {
                    t: 1.0,
                    amount: 0.0,
                    color: [0.0; 3],
                },
            ],
            titles: vec![Title {
                start: 1.0,
                end: 3.0,
                fade: 0.5,
                ..Default::default()
            }],
            ..Default::default()
        };
        assert_eq!(m.fade_at(-1.0).0, 1.0);
        assert!((m.fade_at(0.5).0 - 0.5).abs() < 1e-6);
        assert_eq!(m.fade_at(5.0).0, 0.0);
        assert_eq!(m.titles[0].opacity(0.9), 0.0);
        assert!((m.titles[0].opacity(1.25) - 0.5).abs() < 1e-6);
        assert_eq!(m.titles[0].opacity(2.0), 1.0);
        assert_eq!(m.duration(), 3.0);
        let clip = AnimClip {
            start: 1.0,
            rate: 2.0,
            ..Default::default()
        };
        assert!((clip.local_time(2.0, 1.5) - 0.5).abs() < 1e-6);
        let once = AnimClip {
            looping: false,
            ..clip
        };
        assert_eq!(once.local_time(10.0, 1.5), 1.5);
    }

    #[test]
    fn movie_json_round_trips_with_defaults() {
        let m: Movie = serde_json::from_str(
            r#"{"cameras":[{"id":"main","keys":[{"t":0,"pos":[0,0,0],"fov":90}]}]}"#,
        )
        .unwrap();
        assert_eq!(m.version, MOVIE_VERSION);
        assert_eq!(m.fps, 30.0);
        let text = serde_json::to_string(&m).unwrap();
        let back: Movie = serde_json::from_str(&text).unwrap();
        assert_eq!(m, back);
    }

    #[test]
    fn photo_settings_preserves_and_merges_overlays() {
        let photo_logo = photo::Overlay::Logo {
            path: PathBuf::from("photo-logo.png"),
            anchor: Anchor::BottomLeft,
            size: 0.1,
            opacity: 0.8,
        };
        let movie_logo = photo::Overlay::Logo {
            path: PathBuf::from("movie-logo.png"),
            anchor: Anchor::TopLeft,
            size: 0.08,
            opacity: 0.95,
        };
        let mut ps = PhotoSettings::default();
        ps.overlays.push(photo_logo.clone());
        let m = Movie {
            width: 1080,
            height: 1920,
            photo: Some(ps),
            overlays: vec![movie_logo.clone()],
            ..Default::default()
        };
        let resolved = m.photo_settings().unwrap();
        assert_eq!(resolved.width, 1080);
        assert_eq!(resolved.height, 1920);
        assert_eq!(resolved.overlays, vec![photo_logo, movie_logo]);
    }

    #[test]
    fn load_resolves_relative_overlay_paths() {
        let dir = std::env::temp_dir().join(format!("unrealizer-movie-ov-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("test.movie.json");
        let mut ps = PhotoSettings::default();
        ps.overlays.push(photo::Overlay::Text {
            text: "hi".into(),
            anchor: Anchor::BottomLeft,
            size: 0.05,
            color: Rgb::hex(0xffffff),
            shadow: true,
            font: Some(PathBuf::from("fonts/custom.ttf")),
        });
        let m = Movie {
            photo: Some(ps),
            overlays: vec![photo::Overlay::Logo {
                path: PathBuf::from("logos/brand.png"),
                anchor: Anchor::TopLeft,
                size: 0.08,
                opacity: 1.0,
            }],
            ..Default::default()
        };
        m.save(&path).unwrap();
        let loaded = Movie::load(&path).unwrap();
        let _ = std::fs::remove_dir_all(&dir);

        match &loaded.overlays[0] {
            photo::Overlay::Logo { path, .. } => assert_eq!(path, &dir.join("logos/brand.png")),
            _ => panic!("expected logo overlay"),
        }
        match &loaded.photo.as_ref().unwrap().overlays[0] {
            photo::Overlay::Text { font: Some(p), .. } => {
                assert_eq!(p, &dir.join("fonts/custom.ttf"))
            }
            _ => panic!("expected text overlay with font"),
        }
    }

    #[test]
    fn save_replaces_the_file_without_truncating_the_old_copy() {
        let dir = test_dir("atomic");
        let path = dir.join("shot.json");
        let old = dir.join("old.json");
        std::fs::write(&path, "old").unwrap();
        std::fs::hard_link(&path, &old).unwrap();
        Movie::default().save(&path).unwrap();
        assert_eq!(std::fs::read(&old).unwrap(), b"old");
        assert_eq!(Movie::load(&path).unwrap(), Movie::default());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn burst_count_is_bounded() {
        let burst: Fire = serde_json::from_str(r#"{"duration":1,"rate":1e30}"#).unwrap();
        assert_eq!(burst.shots().len(), 100_000);
    }

    #[test]
    fn backgrounds_are_relative_to_the_shot_file() {
        let dir = test_dir("background");
        let path = dir.join("movie.json");
        for kind in ["image", "hdri"] {
            let json = serde_json::json!({"map":"/Game/Set.umap","photo":{"background":{"type":kind,"path":"bg.png"}}});
            std::fs::write(&path, json.to_string()).unwrap();
            let m = Movie::load(&path).unwrap();
            assert_eq!(m.map.as_deref(), Some(Path::new("/Game/Set.umap")));
            match m.photo.unwrap().background {
                photo::Background::Image { path, .. } | photo::Background::Hdri { path, .. } => {
                    assert_eq!(path, dir.join("bg.png"))
                }
                _ => panic!("wrong background"),
            }
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_background_in_the_working_folder_is_still_found() {
        let dir = test_dir("cwd-background");
        let path = dir.join("movie.json");
        // Tests run in the crate folder, which holds Cargo.toml.
        std::fs::write(
            &path,
            r#"{"photo":{"background":{"type":"image","path":"Cargo.toml"}}}"#,
        )
        .unwrap();
        let found = |m: Movie| match m.photo.unwrap().background {
            photo::Background::Image { path, .. } => path,
            _ => panic!("wrong background"),
        };
        let cwd = std::env::current_dir().unwrap();
        assert_eq!(found(Movie::load(&path).unwrap()), cwd.join("Cargo.toml"));
        std::fs::write(dir.join("Cargo.toml"), "beside").unwrap();
        assert_eq!(found(Movie::load(&path).unwrap()), dir.join("Cargo.toml"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn photo_overrides_only_custom_style_fields() {
        let movie: Movie = serde_json::from_str(r#"{"style":"cinematic","photo":{"background":{"type":"transparent"},"camera":{"focal_mm":35},"post":{"bloom":0}}}"#).unwrap();
        let s = movie.photo_settings().unwrap();
        assert_eq!(s.background, photo::Background::Transparent);
        assert_eq!(s.camera.focal_mm, 35.0);
        assert_eq!(s.post.bloom, 0.0);
        assert!(s.camera.dof.enabled && s.post.cinematic_materials);
    }
}
