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

use super::{title_lines, Movie};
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

struct StagedActor {
    model: usize,
    mesh: Arc<ViewMesh>,
    /// Animation index per clip of the actor.
    clips: Vec<Option<usize>>,
}

/// The loaded set for one movie, ready to render any moment of it.
pub struct MovieStage {
    pub scene: Scene,
    actors: Vec<StagedActor>,
    settings: PhotoSettings,
    depth: f32,
    has_map: bool,
    pub map_spawns: Vec<crate::scene::Spawn>,
    /// Where each actor's feet ended up and the extra turn a player start
    /// gave it (radians), in actor order.
    pub actor_spots: Vec<(Vec3, f32)>,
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
            let xf = Mat4::from_translation(spot)
                * Mat4::from_rotation_z(yaw - photo::MESH_FORWARD_YAW)
                * Mat4::from_scale(Vec3::splat(a.scale.max(0.001)))
                * Mat4::from_translation(-feet);
            let mut clips = Vec::new();
            for c in &a.anims {
                let skin = mesh.skin.as_ref();
                let found = skin.and_then(|s| {
                    s.animations
                        .iter()
                        .position(|x| x.name.eq_ignore_ascii_case(&c.name))
                });
                if found.is_none() {
                    let names: Vec<&str> = skin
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
                clips.push(found);
            }
            let model = scene.add_shared(mesh.clone(), xf);
            actors.push(StagedActor { model, mesh, clips });
        }
        let mut map_spawns = Vec::new();
        if let Some(map) = map_mesh {
            map_spawns = map.spawns.clone();
            scene.add_backdrop(map, Mat4::IDENTITY);
        }
        let has_map = movie.map.is_some();
        let depth = match scene.bounds() {
            Some((lo, hi)) if has_map => ((hi - lo).length() / 40.0).clamp(400.0, 2000.0),
            Some((lo, hi)) => ((hi - lo).length() * 0.5).max(30.0),
            None => 300.0,
        };
        Ok(MovieStage {
            scene,
            actors,
            settings,
            depth,
            has_map,
            map_spawns,
            actor_spots,
        })
    }

    /// Pose every actor for movie time `t`.
    pub fn pose(&mut self, movie: &Movie, t: f32) {
        for (actor, staged) in movie.actors.iter().zip(&self.actors) {
            let Some(ci) = actor
                .anims
                .iter()
                .rposition(|c| c.start <= t)
                .or((!actor.anims.is_empty()).then_some(0))
            else {
                continue;
            };
            let (Some(skin), Some(Some(ai))) = (staged.mesh.skin.as_ref(), staged.clips.get(ci))
            else {
                continue;
            };
            let anim = &skin.animations[*ai];
            let local = actor.anims[ci].local_time(t, anim.duration);
            let pose = skin.pose(anim, local, &staged.mesh.positions, &staged.mesh.normals);
            self.scene.set_pose(staged.model, Some(pose));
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
    // Video has no alpha: put transparent backgrounds on black.
    for px in img.pixels_mut() {
        if px.0[3] < 255 {
            let a = px.0[3] as f32 / 255.0;
            for c in 0..3 {
                px.0[c] = (px.0[c] as f32 * a).round() as u8;
            }
            px.0[3] = 255;
        }
    }
    Ok(())
}

/// Where frames go.
#[derive(Debug, Clone, PartialEq)]
pub enum Output {
    /// A video file through ffmpeg (format from the extension).
    Video(PathBuf),
    /// `frame_00001.png` ... in this folder.
    Frames(PathBuf),
}

impl Output {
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
    let first = (opts.start.unwrap_or(0.0).max(0.0) * fps).round() as u32;
    let last = ((opts.end.unwrap_or_else(|| movie.duration()) * fps).round() as u32)
        .min(movie.frame_count())
        .max(first + 1);
    let total = last - first;
    if opts.draft {
        stage.settings.supersample = 1;
    }
    // Even sizes: H.264/yuv420p needs them.
    stage.settings.width = stage.settings.width.max(16) & !1;
    stage.settings.height = stage.settings.height.max(16) & !1;
    let (w, h) = (stage.settings.width, stage.settings.height);

    // Finishing (titles, fade) and writing run on their own thread while the
    // GPU renders the next frame.
    let (tx, rx) = mpsc::sync_channel::<Frame>(3);
    let movie_bg = movie.clone();
    let output_bg = output.clone();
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
                        f.image
                            .save(&path)
                            .with_context(|| format!("writing {}", path.display()))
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
    Ok(Progress {
        done,
        total,
        elapsed_s: started.elapsed().as_secs_f32(),
    })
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
}
