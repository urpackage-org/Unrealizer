// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Render a [`Movie`] frame by frame with Photo mode's renderer, keeping the
//! GPU device, meshes and textures alive between frames, and stream the
//! frames to ffmpeg (MP4, MOV, WebM, GIF) or write a PNG sequence.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::Instant;

use anyhow::{anyhow, bail, Context};
use eframe::egui_wgpu::wgpu;
use glam::{Mat4, Vec3};

use super::acting::{Blocking, Shot};
use super::fx::{self, FxRig};
use super::{title_lines, Movie};
use crate::anim::AnimLayer;
use crate::camera::OrbitCamera;
use crate::photo::{self, post, Anchor, PhotoRenderer, PhotoSettings};
use crate::scene::{Scene, ViewMesh};

/// Loads a mesh for a movie: `(file, object)`. The CLI passes one that also
/// knows UE4/UE5 game folders; [`default_loader`] covers files on disk.
pub type Loader<'a> = dyn Fn(&Path, Option<&str>) -> anyhow::Result<ViewMesh> + 'a;

/// Plain file loader (packages, glTF, maps).
pub fn default_loader(path: &Path, asset: Option<&str>) -> anyhow::Result<ViewMesh> {
    let entry = match asset {
        Some(name) => {
            let listing = crate::loaders::list_package(path)?;
            Some(
                listing
                    .viewable
                    .iter()
                    .find(|e| e.name.eq_ignore_ascii_case(name))
                    .cloned()
                    .ok_or_else(|| anyhow!("no {name:?} in {}", path.display()))?,
            )
        }
        None => None,
    };
    crate::loaders::load(path, entry.as_ref())
}

struct StagedWeapon {
    model: usize,
    /// Bone of the actor it hangs on.
    bone: Option<usize>,
    /// Weapon mesh -> bone frame.
    local: Mat4,
    /// Muzzle in weapon mesh space.
    muzzle: Vec3,
}

struct StagedActor {
    model: usize,
    mesh: Arc<ViewMesh>,
    /// Mesh space -> actor space (feet at the origin, scaled, facing +X).
    base: Mat4,
    /// Animation index by lower-case name.
    anims: std::collections::HashMap<String, usize>,
    /// Bones from the spine up, for upper-body layers.
    upper: Option<Vec<bool>>,
    height: f32,
    weapon: Option<StagedWeapon>,
    /// Updated each pose: where shots leave from, and the facing.
    muzzle: Vec3,
    forward: Vec3,
}

impl StagedActor {
    fn anim_len(&self, name: &str) -> Option<f32> {
        let skin = self.mesh.skin.as_ref()?;
        let i = *self.anims.get(&name.to_ascii_lowercase())?;
        Some(skin.animations[i].duration)
    }
}

/// Where a weapon's shots leave from, in its mesh space: a bone named like
/// a muzzle, else the front of the mesh.
fn muzzle_of(mesh: &ViewMesh) -> Vec3 {
    if let Some(b) = mesh.bones.iter().find(|b| {
        let n = b.name.to_ascii_lowercase();
        n.contains("flash") || n.contains("muzzle") || n == "tip" || n.contains("barrel_end")
    }) {
        return b.position;
    }
    match mesh.bounds() {
        Some((lo, hi)) => Vec3::new(hi.x, (lo.y + hi.y) * 0.5, (lo.z + hi.z) * 0.5),
        None => Vec3::ZERO,
    }
}

/// The loaded set for one movie, ready to render any moment of it.
pub struct MovieStage {
    pub scene: Scene,
    actors: Vec<StagedActor>,
    settings: PhotoSettings,
    depth: f32,
    has_map: bool,
    map: Option<Arc<ViewMesh>>,
    pub map_spawns: Vec<crate::scene::Spawn>,
    /// Where each actor's feet ended up and the extra turn a player start
    /// gave it (radians), in actor order.
    pub actor_spots: Vec<(Vec3, f32)>,
    pub blocking: Blocking,
    shots: Vec<Shot>,
    fx: Option<(usize, FxRig)>,
}

impl MovieStage {
    /// Load the map and actors and place them.
    pub fn load(movie: &Movie, loader: &Loader) -> anyhow::Result<Self> {
        let settings = movie.photo_settings()?;
        let mut scene = Scene::default();
        let mut map_mesh: Option<Arc<ViewMesh>> = None;
        if let Some(path) = &movie.map {
            let mesh =
                loader(path, None).with_context(|| format!("loading map {}", path.display()))?;
            let mesh = Arc::new(mesh);
            map_mesh = Some(mesh.clone());
        }
        let mut actors = Vec::new();
        let mut actor_spots = Vec::new();
        let mut starts = Vec::new();
        for a in &movie.actors {
            let mesh = loader(&a.source, a.asset.as_deref())
                .with_context(|| format!("loading actor {} from {}", a.id, a.source.display()))?;
            let mesh = Arc::new(mesh);
            let (lo, hi) = mesh
                .bounds()
                .unwrap_or((Vec3::ZERO, Vec3::new(0.0, 0.0, 180.0)));
            let feet = Vec3::new((lo.x + hi.x) * 0.5, (lo.y + hi.y) * 0.5, lo.z);
            let (mut spot, mut yaw) = (Vec3::from(a.position), a.yaw.to_radians());
            let mut turn = 0.0;
            if let (Some(i), Some(map)) = (a.spawn, map_mesh.as_ref()) {
                if let Some(s) = map.spawns.get(i % map.spawns.len().max(1)) {
                    let floor = photo::floor_below(map, s.position + Vec3::Z * 10.0)
                        .unwrap_or(s.position.z - 40.0);
                    spot = Vec3::new(s.position.x, s.position.y, floor) + Vec3::from(a.position);
                    yaw += s.yaw;
                    turn = s.yaw;
                }
            }
            actor_spots.push((spot, turn));
            starts.push((spot, yaw));
            // In a map, draw the mesh at the size the game does (UE2 MeshScale).
            let game_scale = |m: &ViewMesh| {
                if movie.map.is_some() {
                    m.skin.as_ref().map_or(1.0, |s| s.game_scale)
                } else {
                    1.0
                }
            };
            let actor_game = game_scale(&mesh);
            let scale = a.scale.max(0.001) * actor_game;
            let base = Mat4::from_rotation_z(-photo::MESH_FORWARD_YAW)
                * Mat4::from_scale(Vec3::splat(scale))
                * Mat4::from_translation(-feet);
            let xf = Mat4::from_translation(spot) * Mat4::from_rotation_z(yaw) * base;
            let mut anims = std::collections::HashMap::new();
            if let Some(skin) = mesh.skin.as_ref() {
                for (i, x) in skin.animations.iter().enumerate() {
                    anims.entry(x.name.to_ascii_lowercase()).or_insert(i);
                }
            }
            for c in &a.anims {
                if !anims.contains_key(&c.name.to_ascii_lowercase()) {
                    let names: Vec<&str> = mesh
                        .skin
                        .as_ref()
                        .map(|s| s.animations.iter().map(|x| x.name.as_str()).collect())
                        .unwrap_or_default();
                    bail!(
                        "actor {}: no animation {:?}; it has: {}",
                        a.id,
                        c.name,
                        if names.is_empty() {
                            "none".into()
                        } else {
                            names.join(", ")
                        }
                    );
                }
            }
            let bone_names: Vec<String> = mesh.bones.iter().map(|b| b.name.clone()).collect();
            let upper = mesh.skin.as_ref().and_then(|s| {
                ["spine", "torso", "chest"]
                    .into_iter()
                    .find_map(|root| s.bone_mask(&bone_names, root))
            });
            let model = scene.add_shared(mesh.clone(), xf);
            let weapon = match &a.weapon {
                Some(w) => {
                    let wmesh = loader(&w.source, w.asset.as_deref()).with_context(|| {
                        format!("loading {}'s weapon from {}", a.id, w.source.display())
                    })?;
                    let wmesh = Arc::new(wmesh);
                    // UT2004's `righthand` is an attach name for `Bone_weapon`.
                    let wanted: Vec<&str> = if w.bone.eq_ignore_ascii_case("righthand") {
                        vec![
                            "righthand",
                            "Bone_weapon",
                            "weapon_bone",
                            "Bip01 R Hand",
                            "R Hand",
                        ]
                    } else {
                        vec![w.bone.as_str()]
                    };
                    let bone = wanted.iter().find_map(|name| {
                        mesh.bones
                            .iter()
                            .position(|b| b.name.eq_ignore_ascii_case(name))
                    });
                    if bone.is_none() {
                        let names: Vec<&str> = mesh.bones.iter().map(|b| b.name.as_str()).collect();
                        tracing::warn!(
                            "actor {}: no bone {:?} to hold the weapon; it floats at the feet. Bones: {}",
                            a.id,
                            w.bone,
                            names.join(", ")
                        );
                    }
                    let r = w.rot;
                    // UT2004 `Bone_weapon` points its X down the forearm;
                    // `*_3rd` weapon meshes need a quarter pitch to lie in it.
                    let socket = match bone {
                        Some(i) if mesh.bones[i].name.eq_ignore_ascii_case("Bone_weapon") => {
                            Mat4::from_rotation_y(std::f32::consts::FRAC_PI_2)
                        }
                        _ => Mat4::IDENTITY,
                    };
                    let local = Mat4::from_translation(Vec3::from(w.offset))
                        * Mat4::from_rotation_z(r[1].to_radians())
                        * Mat4::from_rotation_y(-r[0].to_radians())
                        * Mat4::from_rotation_x(r[2].to_radians())
                        * socket
                        * Mat4::from_scale(Vec3::splat(
                            // `*_3rd` meshes are built to the raw character
                            // size, so they follow the character's scale.
                            w.scale.max(0.001),
                        ));
                    let muzzle = muzzle_of(&wmesh);
                    let model = scene.add_shared(wmesh, xf);
                    Some(StagedWeapon {
                        model,
                        bone,
                        local,
                        muzzle,
                    })
                }
                None => None,
            };
            actors.push(StagedActor {
                model,
                mesh,
                base,
                anims,
                upper,
                height: (hi.z - lo.z) * scale,
                weapon,
                muzzle: spot + Vec3::Z * 60.0,
                forward: Vec3::new(yaw.cos(), yaw.sin(), 0.0),
            });
        }
        let mut map_spawns = Vec::new();
        if let Some(map) = &map_mesh {
            map_spawns = map.spawns.clone();
            scene.add_backdrop(map.clone(), Mat4::IDENTITY);
        }
        let has_map = movie.map.is_some();
        let depth = match scene.bounds() {
            Some((lo, hi)) if has_map => ((hi - lo).length() / 40.0).clamp(400.0, 2000.0),
            Some((lo, hi)) => ((hi - lo).length() * 0.5).max(30.0),
            None => 300.0,
        };
        let blocking = Blocking::new(movie, &starts);
        let shots = Blocking::shots(movie);
        let fx = FxRig::for_movie(movie).map(|rig| {
            let model = scene.add_backdrop(rig.mesh.clone(), Mat4::IDENTITY);
            (model, rig)
        });
        Ok(MovieStage {
            scene,
            actors,
            settings,
            depth,
            has_map,
            map: map_mesh,
            map_spawns,
            actor_spots,
            blocking,
            shots,
            fx,
        })
    }

    /// Length of animation `name` on actor `i`.
    pub fn anim_len(&self, i: usize, name: &str) -> Option<f32> {
        self.actors.get(i)?.anim_len(name)
    }

    /// Place, turn and pose every actor for movie time `t`, hang weapons on
    /// their hands and draw the weapon effects.
    pub fn pose(&mut self, movie: &Movie, t: f32) {
        for (i, staged) in self.actors.iter_mut().enumerate() {
            let state = self.blocking.state(movie, i, t, &|n| staged.anim_len(n));
            let mut pos = state.pos;
            if let (Some(map), true) = (&self.map, !self.blocking.segments(i).is_empty()) {
                if let Some(z) = photo::floor_below(map, pos + Vec3::Z * 60.0) {
                    if (z - pos.z).abs() < 120.0 {
                        pos.z = z;
                    }
                }
            }
            let xf = Mat4::from_translation(pos) * Mat4::from_rotation_z(state.yaw) * staged.base;
            self.scene.move_model(staged.model, xf);
            staged.forward = Vec3::new(state.yaw.cos(), state.yaw.sin(), 0.0);
            let mut frames = Vec::new();
            if let Some(skin) = staged.mesh.skin.as_ref() {
                let layers: Vec<AnimLayer> = state
                    .layers
                    .iter()
                    .filter_map(|l| {
                        let ai = *staged.anims.get(&l.anim.to_ascii_lowercase())?;
                        let anim = &skin.animations[ai];
                        let time = if anim.duration <= 0.0 {
                            0.0
                        } else if l.looping {
                            l.time.rem_euclid(anim.duration)
                        } else {
                            l.time.clamp(0.0, anim.duration)
                        };
                        Some(AnimLayer {
                            anim,
                            time,
                            weight: l.weight,
                            mask: if l.upper {
                                staged.upper.as_deref()
                            } else {
                                None
                            },
                        })
                    })
                    .collect();
                if !layers.is_empty() {
                    let (pose, f) =
                        skin.pose_layers(&layers, &staged.mesh.positions, &staged.mesh.normals);
                    self.scene.set_pose(staged.model, Some(pose));
                    frames = f;
                } else {
                    self.scene.set_pose(staged.model, None);
                }
            }
            if let Some(w) = &staged.weapon {
                let bone = w
                    .bone
                    .and_then(|b| frames.get(b).copied())
                    .or_else(|| {
                        w.bone.and_then(|b| {
                            staged
                                .mesh
                                .bones
                                .get(b)
                                .map(|bb| Mat4::from_translation(bb.position))
                        })
                    })
                    .unwrap_or(Mat4::IDENTITY);
                let world = xf * bone * w.local;
                self.scene.move_model(w.model, world);
                staged.muzzle = world.transform_point3(w.muzzle);
            } else {
                staged.muzzle = pos + Vec3::Z * staged.height * 0.6 + staged.forward * 30.0;
            }
        }
        if let Some((model, rig)) = &self.fx {
            let eye = movie
                .camera_at(t)
                .map(|c| c.eye)
                .unwrap_or(Vec3::new(0.0, -800.0, 200.0));
            let actors = &self.actors;
            let blocking = &self.blocking;
            let muzzle = |i: usize| actors[i].muzzle;
            let chest = |i: usize| actors[i].height * 0.62;
            let aim = |s: &Shot| {
                let a = &actors[s.actor];
                fx::aim_point(movie, blocking, s, a.muzzle, a.forward, &chest)
            };
            let pose = rig.pose(movie, &self.shots, t, eye, &muzzle, &aim);
            self.scene.set_pose(*model, Some(pose));
        }
    }

    /// The camera at `t` (or a framing of the whole set when the movie has
    /// no camera yet) and the settings for that frame.
    pub fn camera(&self, movie: &Movie, t: f32) -> (OrbitCamera, PhotoSettings) {
        let mut settings = self.settings.clone();
        let aspect = settings.width as f32 / settings.height.max(1) as f32;
        let cam = match movie.camera_at(t) {
            Some(state) => {
                let depth = match (self.has_map, state.focus) {
                    (false, Some(f)) => f,
                    (false, None) => self.scene.bounds().map_or(self.depth, |(lo, hi)| {
                        (state.eye.distance((lo + hi) * 0.5)).max(30.0)
                    }),
                    (true, _) => self.depth,
                };
                if state.focus.is_some() {
                    settings.camera.dof.focus_distance = state.focus;
                }
                state.orbit(depth)
            }
            None => photo::shot_camera(&self.scene, &settings.camera, aspect),
        };
        (cam, settings)
    }
}

/// A finished frame plus what still has to go on top of it.
struct Frame {
    index: u32,
    image: image::RgbaImage,
    fade: (f32, [f32; 3]),
    titles: Vec<(usize, f32)>,
}

/// Render one moment to an image (fade and titles included).
pub fn render_still(
    movie: &Movie,
    stage: &mut MovieStage,
    gpu: &mut PhotoRenderer,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    t: f32,
) -> anyhow::Result<image::RgbaImage> {
    stage.pose(movie, t);
    let (cam, settings) = stage.camera(movie, t);
    let mut img = gpu.render(
        device,
        queue,
        &stage.scene,
        &settings,
        &cam,
        [settings.width, settings.height],
        settings.supersample,
    )?;
    let mut layers = TitleLayers::default();
    finish_frame(
        movie,
        &mut img,
        movie.fade_at(t),
        &titles_at(movie, t),
        &mut layers,
    )?;
    Ok(img)
}

fn titles_at(movie: &Movie, t: f32) -> Vec<(usize, f32)> {
    movie
        .titles
        .iter()
        .enumerate()
        .map(|(i, title)| (i, title.opacity(t)))
        .filter(|(_, o)| *o > 0.0)
        .collect()
}

#[derive(Default)]
struct TitleLayers {
    cache: post::Cache,
    layers: std::collections::HashMap<usize, Vec<post::Canvas>>,
}

fn finish_frame(
    movie: &Movie,
    img: &mut image::RgbaImage,
    (amount, color): (f32, [f32; 3]),
    titles: &[(usize, f32)],
    layers: &mut TitleLayers,
) -> anyhow::Result<()> {
    let (w, h) = img.dimensions();
    // Video has no alpha: put transparent backgrounds on black.
    for px in img.pixels_mut() {
        if px.0[3] < 255 {
            let a = px.0[3] as f32 / 255.0;
            for c in &mut px.0[..3] {
                *c = (*c as f32 * a).round() as u8;
            }
            px.0[3] = 255;
        }
    }
    layers
        .layers
        .retain(|i, _| titles.iter().any(|(active, _)| active == i));
    for &(i, opacity) in titles {
        if !layers.layers.contains_key(&i) {
            let title = &movie.titles[i];
            let bottom = matches!(
                title.anchor,
                Anchor::BottomLeft | Anchor::Bottom | Anchor::BottomRight
            );
            let mut made = Vec::new();
            for (n, (text, size, rgb)) in title_lines(title).into_iter().enumerate() {
                // Title and subtitle share the anchor; pad so they stack.
                let text = match (n, bottom, title.subtitle.is_some()) {
                    (0, true, true) => format!("{text}\n "),
                    (1, false, _) => format!(" \n \n{text}"),
                    _ => text,
                };
                made.push(post::text_layer(
                    w,
                    h,
                    &mut layers.cache,
                    &text,
                    size,
                    title.anchor,
                    rgb,
                    true,
                )?);
            }
            layers.layers.insert(i, made);
        }
        for layer in &layers.layers[&i] {
            for (px, l) in img.pixels_mut().zip(&layer.px) {
                let a = (l[3] * opacity).clamp(0.0, 1.0);
                if a <= 0.0 {
                    continue;
                }
                for (dst, src) in px.0.iter_mut().zip(l).take(3) {
                    let top = src * opacity * 255.0;
                    *dst = (top + *dst as f32 * (1.0 - a)).round().clamp(0.0, 255.0) as u8;
                }
            }
        }
    }
    if amount > 0.0 {
        let col = color.map(|c| c.clamp(0.0, 1.0) * 255.0);
        for px in img.pixels_mut() {
            for (dst, src) in px.0.iter_mut().zip(col) {
                *dst = (*dst as f32 * (1.0 - amount) + src * amount).round() as u8;
            }
            px.0[3] = 255;
        }
    }
    Ok(())
}

/// Encode before replacing an existing frame.
pub fn write_frame(path: &Path, img: &image::RgbaImage) -> anyhow::Result<()> {
    let mut bytes = std::io::Cursor::new(Vec::new());
    img.write_to(&mut bytes, image::ImageFormat::from_path(path)?)?;
    unrealizer_core::files::write_atomic(path, bytes.get_ref())
        .with_context(|| format!("writing {}", path.display()))
}

/// The sound failed: keep the film rather than lose the render, but never put
/// it over an older video.
fn keep_silent_film(film: &TempOutput, path: &Path, e: anyhow::Error) -> anyhow::Result<()> {
    if !path.exists() {
        tracing::warn!("sound track skipped: {e:#}");
        return film.publish();
    }
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let ext = path.extension().unwrap_or_default().to_string_lossy();
    let kept = (1..)
        .map(|n| path.with_file_name(format!("{stem}.no-sound-{n}.{ext}")))
        .find(|p| !p.exists())
        .expect("free video name");
    std::fs::rename(&film.tmp, &kept).with_context(|| format!("saving {}", kept.display()))?;
    Err(e.context(format!(
        "{} is unchanged; the film without sound is {}",
        path.display(),
        kept.display()
    )))
}

/// Where frames go.
#[derive(Debug, Clone, PartialEq)]
pub enum Output {
    /// A video file through ffmpeg (format from the extension).
    Video(PathBuf),
    /// `frame_00001.png` ... in this folder.
    Frames(PathBuf),
}

fn frame_number(name: &str) -> Option<u64> {
    name.strip_prefix("frame_")?
        .strip_suffix(".png")?
        .parse()
        .ok()
}

impl Output {
    /// Check the interval and existing destinations before loading the set.
    pub fn check(
        &self,
        movie: &Movie,
        opts: &RenderOptions,
        shot: Option<&Path>,
    ) -> anyhow::Result<()> {
        let (first, last) = opts.frame_range(movie)?;
        let mut guard = movie.output_guard();
        if let Some(path) = shot {
            guard.protect(path);
        }
        match self {
            Output::Video(path) => {
                guard.export(path)?;
                if path.is_dir() {
                    bail!("{} is a directory, choose a video file", path.display());
                }
            }
            Output::Frames(dir) => {
                // A preset can write its shot file here before rendering starts.
                if let Some(path) = shot {
                    if let Some(name) = path.file_name() {
                        let lower = name.to_string_lossy().to_ascii_lowercase();
                        if (frame_number(&lower).is_some() || lower == "audio.wav")
                            && unrealizer_core::files::same_destination(path, &dir.join(name))
                        {
                            bail!("{} conflicts with the shot file", path.display());
                        }
                    }
                }
                if !dir.try_exists()? {
                    return Ok(());
                }
                let with_audio = super::audio::has_audio(movie);
                for entry in std::fs::read_dir(dir)? {
                    let entry = entry?;
                    let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
                    let frame = frame_number(&name);
                    if frame.is_some_and(|n| n > u64::from(last - first))
                        || (name == "audio.wav" && !with_audio)
                    {
                        bail!("{} would leave old frames or sound in the export; choose another folder", entry.path().display());
                    }
                    if frame.is_some() || name == "audio.wav" {
                        // Distinct frame names need only be checked against inputs.
                        guard.clone().export(&entry.path())?;
                    }
                }
            }
        }
        Ok(())
    }

    /// A path with a video extension is a video; anything else a folder.
    pub fn from_path(path: &Path) -> Self {
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase());
        match ext.as_deref() {
            Some("mp4" | "m4v" | "mkv" | "mov" | "webm" | "gif") => {
                Output::Video(path.to_path_buf())
            }
            _ => Output::Frames(path.to_path_buf()),
        }
    }
}

/// ffmpeg arguments after the raw-video input, by output extension.
pub fn encoder_args(path: &Path, fps: f32) -> Vec<String> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();
    let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    let mut args = match ext.as_str() {
        "mov" => s(&["-c:v", "prores_ks", "-profile:v", "3", "-pix_fmt", "yuv422p10le"]),
        "webm" => s(&["-c:v", "libvpx-vp9", "-crf", "24", "-b:v", "0", "-row-mt", "1", "-pix_fmt", "yuv420p"]),
        "gif" => vec![
            "-vf".into(),
            format!(
                "fps={},split[a][b];[a]palettegen=stats_mode=diff[p];[b][p]paletteuse=dither=sierra2_4a",
                fps.min(30.0)
            ),
            "-loop".into(),
            "0".into(),
        ],
        _ => s(&[
            "-c:v", "libx264", "-preset", "slow", "-crf", "16", "-pix_fmt", "yuv420p", "-movflags",
            "+faststart",
        ]),
    };
    args.push(path.display().to_string());
    args
}

/// A unique sibling, with the extension ffmpeg needs, that replaces the
/// target only when published.
struct TempOutput {
    tmp: PathBuf,
    target: PathBuf,
}

impl TempOutput {
    fn beside(path: &Path) -> anyhow::Result<Self> {
        if let Some(dir) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir)?;
        }
        let ext = path.extension().unwrap_or_default().to_string_lossy();
        // Follow a link, and keep a read-only file: a rename would replace both.
        let target = if path.is_symlink() {
            std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
        } else {
            path.to_path_buf()
        };
        if target.is_file() {
            std::fs::OpenOptions::new()
                .write(true)
                .open(&target)
                .with_context(|| format!("writing {}", target.display()))?;
        }
        loop {
            let tmp =
                target.with_file_name(format!(".unrealizer-{:016x}.{ext}", getrandom::u64()?));
            match std::fs::File::create_new(&tmp) {
                Ok(_) => return Ok(Self { tmp, target }),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e.into()),
            }
        }
    }

    fn publish(&self) -> anyhow::Result<()> {
        std::fs::rename(&self.tmp, &self.target)
            .with_context(|| format!("saving {}", self.target.display()))
    }
}

impl Drop for TempOutput {
    fn drop(&mut self) {
        // Gone already once published.
        let _ = std::fs::remove_file(&self.tmp);
    }
}

struct Encoder {
    child: Child,
    stdin: Option<ChildStdin>,
}

impl Encoder {
    fn start(path: &Path, width: u32, height: u32, fps: f32) -> anyhow::Result<Self> {
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir)?;
        }
        let mut cmd = Command::new("ffmpeg");
        cmd.args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgba",
        ])
        .args([
            "-s",
            &format!("{width}x{height}"),
            "-r",
            &format!("{fps}"),
            "-i",
            "-",
        ])
        .args(encoder_args(path, fps))
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit());
        let mut child = cmd.spawn().map_err(|e| {
            anyhow!(
                "could not start ffmpeg ({e}). Install ffmpeg, or render to a folder of PNG frames instead (-o frames/)"
            )
        })?;
        let stdin = child.stdin.take();
        Ok(Encoder { child, stdin })
    }

    fn write(&mut self, img: &image::RgbaImage) -> anyhow::Result<()> {
        let stdin = self
            .stdin
            .as_mut()
            .ok_or_else(|| anyhow!("ffmpeg closed its input"))?;
        stdin
            .write_all(img.as_raw())
            .context("ffmpeg stopped taking frames (see its message above)")
    }

    fn finish(mut self) -> anyhow::Result<()> {
        drop(self.stdin.take());
        let status = self.child.wait()?;
        if !status.success() {
            bail!("ffmpeg failed ({status})");
        }
        Ok(())
    }
}

/// Render options beyond the movie file.
#[derive(Debug, Clone, Default)]
pub struct RenderOptions {
    /// Seconds; a part of the movie.
    pub start: Option<f32>,
    pub end: Option<f32>,
    /// Fast preview: no supersampling.
    pub draft: bool,
}

impl RenderOptions {
    fn frame_range(&self, movie: &Movie) -> anyhow::Result<(u32, u32)> {
        let start = self.start.unwrap_or(0.0);
        let duration = movie.duration();
        let end = self.end.unwrap_or(duration);
        let first = (start.max(0.0) * movie.fps).round() as u32;
        let count = movie.frame_count();
        if !start.is_finite()
            || !end.is_finite()
            || first >= count
            // A movie of no length still renders its one frame.
            || (self.start.is_some() || self.end.is_some())
                && end.min(duration) <= start.max(0.0)
        {
            bail!("invalid render range {start}..{end} for a {duration} second movie");
        }
        let last = ((end * movie.fps).round() as u32).min(count).max(first + 1);
        Ok((first, last))
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Progress {
    pub done: u32,
    pub total: u32,
    pub elapsed_s: f32,
}

impl Progress {
    pub fn eta_s(&self) -> f32 {
        if self.done == 0 {
            return 0.0;
        }
        self.elapsed_s / self.done as f32 * (self.total - self.done) as f32
    }
}

/// Render `movie` to `output`. `progress` is called after every frame;
/// setting `cancel` stops after the current frame (the file is closed and
/// holds what was rendered).
#[allow(clippy::too_many_arguments)]
pub fn render_movie(
    movie: &Movie,
    stage: &mut MovieStage,
    gpu: &mut PhotoRenderer,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    output: &Output,
    opts: &RenderOptions,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(Progress),
) -> anyhow::Result<Progress> {
    let fps = movie.fps;
    output.check(movie, opts, None)?;
    let (first, last) = opts.frame_range(movie)?;
    let total = last - first;
    if opts.draft {
        stage.settings.supersample = 1;
    }
    let ([cw, ch], css, downscaled) = photo::clamp_output_dimensions(
        &stage.settings,
        [stage.settings.width, stage.settings.height],
        stage.settings.supersample,
    );
    if downscaled {
        tracing::warn!(
            "clamped movie render size {}x{} -> {cw}x{ch}",
            stage.settings.width,
            stage.settings.height
        );
    }
    stage.settings.supersample = css;
    // Even sizes only when encoding video (H.264/yuv420p requires even dims).
    let (w, h) = match output {
        Output::Video(_) => (cw.max(16) & !1, ch.max(16) & !1),
        Output::Frames(_) => (cw.max(16), ch.max(16)),
    };
    stage.settings.width = w;
    stage.settings.height = h;

    // Finishing (titles, fade) and writing run on their own thread while the
    // GPU renders the next frame.
    let (tx, rx) = mpsc::sync_channel::<Frame>(3);
    let movie_bg = movie.clone();
    // With a sound track, film to a side file first and add the sound after.
    let with_audio = super::audio::has_audio(movie)
        && match output {
            Output::Video(p) => super::audio::audio_codec(p).is_some(),
            Output::Frames(_) => true,
        };
    let video = match output {
        Output::Video(p) => Some(TempOutput::beside(p)?),
        Output::Frames(_) => None,
    };
    let output_bg = match &video {
        Some(tmp) => Output::Video(tmp.tmp.clone()),
        None => output.clone(),
    };
    let writer = std::thread::spawn(move || -> anyhow::Result<()> {
        let mut layers = TitleLayers::default();
        let mut encoder = match &output_bg {
            Output::Video(path) => Some(Encoder::start(path, w, h, fps)?),
            Output::Frames(dir) => {
                std::fs::create_dir_all(dir)
                    .with_context(|| format!("creating {}", dir.display()))?;
                None
            }
        };
        let mut result = Ok(());
        for mut f in rx {
            if result.is_err() {
                continue;
            }
            result = (|| {
                finish_frame(&movie_bg, &mut f.image, f.fade, &f.titles, &mut layers)?;
                if f.image.dimensions() != (w, h) {
                    f.image = image::imageops::resize(
                        &f.image,
                        w,
                        h,
                        image::imageops::FilterType::Triangle,
                    );
                }
                match (&mut encoder, &output_bg) {
                    (Some(enc), _) => enc.write(&f.image),
                    (None, Output::Frames(dir)) => {
                        let path = dir.join(format!("frame_{:05}.png", f.index + 1));
                        write_frame(&path, &f.image)
                    }
                    _ => Ok(()),
                }
            })();
        }
        if let Some(enc) = encoder {
            let done = enc.finish();
            result?;
            done
        } else {
            result
        }
    });

    let started = Instant::now();
    let mut done = 0;
    let mut render_err = None;
    for i in first..last {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let t = i as f32 / fps;
        stage.pose(movie, t);
        let (cam, settings) = stage.camera(movie, t);
        let image = match gpu.render(
            device,
            queue,
            &stage.scene,
            &settings,
            &cam,
            [w, h],
            settings.supersample,
        ) {
            Ok(img) => img,
            Err(e) => {
                render_err = Some(e);
                break;
            }
        };
        let frame = Frame {
            index: i - first,
            image,
            fade: movie.fade_at(t),
            titles: titles_at(movie, t),
        };
        if tx.send(frame).is_err() {
            break; // writer failed; its error is reported below
        }
        done += 1;
        progress(Progress {
            done,
            total,
            elapsed_s: started.elapsed().as_secs_f32(),
        });
    }
    drop(tx);
    let written = writer.join().map_err(|_| anyhow!("frame writer crashed"))?;
    if let Some(e) = render_err {
        return Err(e);
    }
    written?;
    if done == 0 {
        bail!("movie export stopped before the first frame");
    }
    // Cancelled: the frames done so far are kept, but never over an older video.
    let cancelled = done < total;
    if let Output::Video(path) = output {
        if cancelled && path.exists() {
            bail!("movie export cancelled; {} is unchanged", path.display());
        }
    }
    let sound = if with_audio && !cancelled {
        let t0 = first as f32 / fps;
        let length = total as f32 / fps;
        (|| -> anyhow::Result<()> {
            let target = match output {
                Output::Video(path) => path.clone(),
                Output::Frames(dir) => dir.join("audio.wav"),
            };
            let raw = TempOutput::beside(&target.with_extension("f32"))?;
            super::audio::write_raw(&raw.tmp, &sound_track(movie, stage, t0, length))?;
            let mixed = TempOutput::beside(&target)?;
            match &video {
                Some(silent) => super::audio::mux(&silent.tmp, &raw.tmp, &mixed.tmp)?,
                None => super::audio::write_wav(&raw.tmp, &mixed.tmp)?,
            }
            mixed.publish()
        })()
    } else {
        Ok(())
    };
    match (sound, output, &video) {
        (Ok(()), _, Some(film)) if !with_audio || cancelled => film.publish()?,
        (Ok(()), ..) => {}
        (Err(e), Output::Video(path), Some(film)) => keep_silent_film(film, path, e)?,
        // An older sound track would not belong to these frames.
        (Err(e), Output::Frames(dir), _) if dir.join("audio.wav").exists() => return Err(e),
        (Err(e), ..) => tracing::warn!("sound track skipped: {e:#}"),
    }
    Ok(Progress {
        done,
        total,
        elapsed_s: started.elapsed().as_secs_f32(),
    })
}

/// Camera position and on-screen right at movie time `t`.
fn listener_at(movie: &Movie, t: f32) -> (Vec3, Vec3) {
    let Some(state) = movie.camera_at(t) else {
        return (Vec3::new(0.0, -800.0, 200.0), Vec3::X);
    };
    let fwd = state.forward();
    let mut right = fwd.cross(Vec3::Z).normalize_or(Vec3::X);
    let vp = state.orbit(500.0).view_proj(16.0 / 9.0);
    let p = vp * (state.eye + fwd * 100.0 + right * 10.0).extend(1.0);
    if p.w != 0.0 && p.x / p.w < 0.0 {
        right = -right;
    }
    (state.eye, right)
}

/// The mixed sound track for `length` seconds from `t0`.
pub fn sound_track(movie: &Movie, stage: &MovieStage, t0: f32, length: f32) -> Vec<f32> {
    let mut events = super::audio::events(movie, &stage.blocking, &|i, n| stage.anim_len(i, n));
    super::audio::trim_events(&mut events, t0, length);
    let mut music_movie = movie.clone();
    if let Some(m) = music_movie.music.as_mut() {
        // Shift the music with the render window.
        if t0 > m.start {
            m.offset += t0 - m.start;
            m.start = 0.0;
        } else {
            m.start -= t0;
        }
    }
    let listener = |t: f32| listener_at(movie, t + t0);
    let mut bank = super::audio::SoundBank::default();
    let pcm = super::audio::mix(&music_movie, &events, &listener, length, &mut bank);
    for w in &bank.warnings {
        tracing::warn!("{w}");
    }
    pcm
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outputs_pick_the_encoder_by_extension() {
        assert_eq!(
            Output::from_path(Path::new("a.MP4")),
            Output::Video("a.MP4".into())
        );
        assert_eq!(
            Output::from_path(Path::new("frames")),
            Output::Frames("frames".into())
        );
        let mp4 = encoder_args(Path::new("x.mp4"), 60.0);
        assert!(mp4.contains(&"libx264".to_string()) && mp4.contains(&"yuv420p".to_string()));
        assert!(encoder_args(Path::new("x.mov"), 30.0).contains(&"prores_ks".to_string()));
        assert!(encoder_args(Path::new("x.gif"), 60.0)[1].starts_with("fps=30,"));
        assert_eq!(
            encoder_args(Path::new("out/x.webm"), 30.0).last().unwrap(),
            "out/x.webm"
        );
    }

    #[test]
    fn fade_and_titles_draw_over_the_frame() {
        let movie = Movie {
            titles: vec![super::super::Title {
                start: 0.0,
                end: 2.0,
                fade: 0.0,
                text: "HELLO".into(),
                anchor: Anchor::Center,
                size: 0.3,
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut img = image::RgbaImage::from_pixel(160, 90, image::Rgba([0, 0, 0, 255]));
        let mut layers = TitleLayers::default();
        finish_frame(&movie, &mut img, (0.0, [0.0; 3]), &[(0, 1.0)], &mut layers).unwrap();
        assert!(img.pixels().any(|p| p.0[0] > 200), "title drew white text");
        let mut img = image::RgbaImage::from_pixel(4, 4, image::Rgba([200, 100, 50, 255]));
        finish_frame(&movie, &mut img, (1.0, [1.0, 1.0, 1.0]), &[], &mut layers).unwrap();
        assert_eq!(img.get_pixel(0, 0).0, [255, 255, 255, 255]);
        let mut img = image::RgbaImage::from_pixel(4, 4, image::Rgba([200, 100, 50, 0]));
        finish_frame(&movie, &mut img, (0.0, [0.0; 3]), &[], &mut layers).unwrap();
        assert_eq!(img.get_pixel(0, 0).0, [0, 0, 0, 255]);
    }

    #[test]
    fn only_active_title_layers_are_cached() {
        let mut m = Movie::default();
        for i in 0..17 {
            m.titles.push(crate::movie::Title {
                text: format!("Title {i}"),
                start: i as f32,
                end: i as f32 + 1.0,
                ..Default::default()
            });
        }
        let mut img = image::RgbaImage::new(80, 48);
        let mut layers = TitleLayers::default();
        for i in 0..17 {
            let at = titles_at(&m, i as f32 + 0.5);
            finish_frame(&m, &mut img, (0.0, [0.0; 3]), &at, &mut layers).unwrap();
            assert_eq!(layers.layers.len(), 1);
            assert!(layers.layers.contains_key(&i));
        }
    }

    #[test]
    fn title_is_visible_on_transparent_background() {
        let movie = Movie {
            titles: vec![crate::movie::Title {
                text: "Title".into(),
                size: 0.3,
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut img = image::RgbaImage::new(160, 90);
        finish_frame(
            &movie,
            &mut img,
            (0.0, [0.0; 3]),
            &[(0, 1.0)],
            &mut TitleLayers::default(),
        )
        .unwrap();
        assert!(img.pixels().any(|p| p[0] > 200 && p[3] == 255));
    }

    #[test]
    fn render_range_rejects_empty_windows() {
        let range = |start, end| {
            RenderOptions {
                start: Some(start),
                end: Some(end),
                draft: false,
            }
            .frame_range(&Movie::default())
        };
        for (a, b) in [
            (2.0, 1.0),
            (1.0, 1.0),
            (5.0, 6.0),
            (f32::NAN, 2.0),
            (0.0, f32::INFINITY),
        ] {
            assert!(range(a, b).is_err());
        }
        assert_eq!(range(1.0, 1.001).unwrap(), (30, 31));
        assert_eq!(range(2.0, 7.0).unwrap(), (60, 150));
        let still = Movie {
            duration: Some(0.0),
            ..Default::default()
        };
        assert_eq!(
            RenderOptions::default().frame_range(&still).unwrap(),
            (0, 1)
        );
    }

    #[test]
    fn frame_folder_rejects_stale_frames_and_audio() {
        let dir = crate::movie::test_dir("frames");
        let out = Output::Frames(dir.clone());
        let mut m = Movie {
            duration: Some(1.0),
            ..Default::default()
        };
        let opts = RenderOptions::default();
        let last = dir.join("frame_00031.png");
        std::fs::write(&last, "old").unwrap();
        assert!(out.check(&m, &opts, None).is_err());
        m.duration = Some(2.0);
        out.check(&m, &opts, None).unwrap();
        let audio = dir.join("audio.wav");
        std::fs::write(&audio, "audio").unwrap();
        assert!(out.check(&m, &opts, None).is_err());
        m.sounds.push(crate::movie::SoundCue::default());
        out.check(&m, &opts, None).unwrap();
        assert_eq!(std::fs::read(last).unwrap(), b"old");
        assert_eq!(std::fs::read(audio).unwrap(), b"audio");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn render_preserves_source_files() {
        let dir = crate::movie::test_dir("guard");
        let video = dir.join("voice.mp4");
        let frame = dir.join("frame_00001.png");
        std::fs::write(&video, "voice").unwrap();
        std::fs::write(&frame, "shot").unwrap();
        let mut m = Movie::default();
        m.sounds.push(crate::movie::SoundCue {
            sound: crate::movie::SoundRef {
                file: video.clone(),
                ..Default::default()
            },
            ..Default::default()
        });
        let opts = RenderOptions::default();
        assert!(Output::Video(video).check(&m, &opts, None).is_err());
        assert!(Output::Frames(dir.clone())
            .check(&m, &opts, Some(&frame))
            .is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn frame_is_encoded_before_replacing_the_file() {
        let dir = crate::movie::test_dir("png");
        let path = dir.join("frame.png");
        let old = dir.join("old.png");
        std::fs::write(&path, "old").unwrap();
        std::fs::hard_link(&path, &old).unwrap();
        let img = image::RgbaImage::from_pixel(2, 1, image::Rgba([9, 7, 2, 255]));
        write_frame(&path, &img).unwrap();
        assert_eq!(std::fs::read(old).unwrap(), b"old");
        assert_eq!(image::open(path).unwrap().into_rgba8(), img);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn temporary_tracks_do_not_touch_siblings() {
        let dir = crate::movie::test_dir("siblings");
        for name in ["film.track.f32", "film.silent.mp4", "track.f32"] {
            let path = dir.join(name);
            std::fs::write(&path, "mine").unwrap();
            let a = TempOutput::beside(&path).unwrap();
            let b = TempOutput::beside(&path).unwrap();
            assert_ne!(a.tmp, b.tmp);
            assert_eq!(a.tmp.extension(), path.extension());
            drop((a, b));
            assert_eq!(std::fs::read(path).unwrap(), b"mine");
        }
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 3);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn unfinished_video_preserves_previous_render() {
        let dir = crate::movie::test_dir("unfinished");
        let path = dir.join("movie.mp4");
        std::fs::write(&path, "original").unwrap();
        let tmp = TempOutput::beside(&path).unwrap();
        std::fs::write(&tmp.tmp, "partial").unwrap();
        drop(tmp);
        assert_eq!(std::fs::read(&path).unwrap(), b"original");
        let tmp = TempOutput::beside(&path).unwrap();
        std::fs::write(&tmp.tmp, "finished").unwrap();
        tmp.publish().unwrap();
        assert_eq!(std::fs::read(path).unwrap(), b"finished");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn failed_video_rename_is_an_error() {
        let dir = crate::movie::test_dir("rename");
        let path = dir.join("film.mp4");
        std::fs::create_dir(&path).unwrap();
        let tmp = TempOutput::beside(&path).unwrap();
        assert!(tmp.publish().is_err());
        drop(tmp);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn failed_sound_keeps_the_film_and_the_old_video() {
        let dir = crate::movie::test_dir("no-sound");
        let path = dir.join("film.mp4");
        let film = TempOutput::beside(&path).unwrap();
        std::fs::write(&film.tmp, "silent").unwrap();
        keep_silent_film(&film, &path, anyhow!("no encoder")).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"silent");
        let film = TempOutput::beside(&path).unwrap();
        std::fs::write(&film.tmp, "newer").unwrap();
        assert!(keep_silent_film(&film, &path, anyhow!("no encoder")).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"silent");
        let kept = dir.join("film.no-sound-1.mp4");
        assert_eq!(std::fs::read(kept).unwrap(), b"newer");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_video_stays_a_link() {
        let dir = crate::movie::test_dir("link");
        let real = dir.join("real.mp4");
        let link = dir.join("latest.mp4");
        std::fs::write(&real, "old").unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let tmp = TempOutput::beside(&link).unwrap();
        std::fs::write(&tmp.tmp, "new").unwrap();
        tmp.publish().unwrap();
        assert!(link.is_symlink());
        assert_eq!(std::fs::read(real).unwrap(), b"new");
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn gesture_stage() -> (Movie, MovieStage) {
        use crate::anim::{Skin, ViewAnimation};
        let mut mesh = crate::movie::scenario::tests::room();
        mesh.bones = ["Root", "Torso", "Leg"]
            .map(|name| crate::scene::ViewBone {
                name: name.into(),
                parent: (name != "Root").then_some(0),
                position: Vec3::ZERO,
            })
            .to_vec();
        let mut gesture = ViewAnimation::from_raw_tracks("gesture".into(), vec![None; 3]);
        gesture.duration = 1.0;
        mesh.skin = Skin::from_gltf(
            vec![None, Some(0), Some(0)],
            vec![(Vec3::ZERO, glam::Quat::IDENTITY, Vec3::ONE); 3],
            vec![Mat4::IDENTITY; 3],
            vec![vec![(0, 1.0)]; mesh.positions.len()],
            vec![gesture],
        )
        .map(Arc::new);
        let mut movie = Movie::default();
        movie.actors.push(crate::movie::Actor {
            anims: vec![crate::movie::AnimClip {
                name: "gesture".into(),
                upper: true,
                looping: false,
                ..Default::default()
            }],
            ..Default::default()
        });
        let stage = MovieStage::load(&movie, &|_, _| Ok(mesh.clone())).unwrap();
        (movie, stage)
    }

    #[test]
    fn torso_mask_excludes_legs() {
        let (_, stage) = gesture_stage();
        assert_eq!(stage.actors[0].upper, Some(vec![false, true, false]));
    }

    #[test]
    fn ending_last_layer_restores_bind_pose() {
        let (m, mut stage) = gesture_stage();
        stage.pose(&m, 0.5);
        assert!(stage.scene.models()[0].pose.is_some());
        stage.pose(&m, 1.5);
        assert!(stage.scene.models()[0].pose.is_none());
    }
}
