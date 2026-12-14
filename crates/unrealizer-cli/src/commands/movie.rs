// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! `unrealizer movie`: shot files (`.movie.json`), Matinee import, presets,
//! and video renders through Photo mode's renderer (docs/movie.md).

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use anyhow::{anyhow, bail, Context};
use clap::{Args, Subcommand};
use unrealizer_core::assets::matinee;
use unrealizer_core::package::Package;
use unrealizer_viewer::movie::render::{self as movie_render, MovieStage, Output, RenderOptions};
use unrealizer_viewer::movie::{self, presets, Movie};
use unrealizer_viewer::photo::{self, PhotoRenderer};

#[derive(Subcommand, Debug)]
pub enum MovieCommand {
    /// List the Matinee scenes stored in a map
    Matinee {
        /// Map file (.ut2, .un2, ...)
        map: PathBuf,
        /// Print every action and sub action as JSON
        #[arg(long)]
        json: bool,
    },
    /// Turn a map's Matinee scenes into shot files (one per scene)
    Import(ImportArgs),
    /// Render a shot file to a video (.mp4 .mov .webm .gif) or a folder of PNG frames
    Render(RenderArgs),
    /// Render one moment of a shot file to a PNG, for quick checks
    Frame {
        movie: PathBuf,
        /// Seconds into the movie
        #[arg(long, short = 't', default_value_t = 0.0)]
        time: f32,
        #[arg(short, long)]
        output: PathBuf,
        /// Named canvas preset (720p, 1080p, 1440p, 4k, vertical, portrait, square, card, banner)
        #[arg(long)]
        size: Option<String>,
        /// Override the frame size
        #[arg(long)]
        width: Option<u32>,
        #[arg(long)]
        height: Option<u32>,
        /// Photo mode style (showcase, cinematic, neon, ...)
        #[arg(long)]
        style: Option<String>,
        #[command(flatten)]
        logo: LogoArgs,
    },
    /// Make a shot file from a template: orbit, dolly or flythrough
    Preset(PresetArgs),
    /// A two-character duel scene in a map: acting, weapons, effects,
    /// sound and five camera setups
    Duel(DuelArgs),
}

#[derive(Args, Debug, Clone)]
pub struct LogoArgs {
    /// Overlay a PNG/image logo on every frame
    #[arg(long)]
    pub logo: Option<PathBuf>,
    /// Logo placement: top-left, top, top-right, left, center, right, bottom-left, bottom, bottom-right
    #[arg(long, default_value = "top-right")]
    pub logo_anchor: String,
    /// Logo height as a fraction of frame height (default 0.10)
    #[arg(long, default_value_t = 0.10)]
    pub logo_size: f32,
    /// Logo opacity 0..1 (default 1.0)
    #[arg(long, default_value_t = 1.0)]
    pub logo_opacity: f32,
}

impl Default for LogoArgs {
    fn default() -> Self {
        LogoArgs {
            logo: None,
            logo_anchor: "top-right".into(),
            logo_size: 0.10,
            logo_opacity: 1.0,
        }
    }
}

#[derive(Args, Debug)]
pub struct DuelArgs {
    /// Map to fight in
    pub map: PathBuf,
    /// First fighter's package (e.g. HumanFemaleA.ukx)
    #[arg(long)]
    pub a: PathBuf,
    #[arg(long)]
    pub a_asset: Option<String>,
    /// minigun, shock, link, rocket, flak, assault or sniper
    #[arg(long, default_value = "minigun")]
    pub a_weapon: String,
    /// Second fighter's package (default: the first one's)
    #[arg(long)]
    pub b: Option<PathBuf>,
    #[arg(long)]
    pub b_asset: Option<String>,
    #[arg(long, default_value = "shock")]
    pub b_weapon: String,
    /// Music file (.ogg .mp3 .wav); default: the map's own UT2004 track if found
    #[arg(long)]
    pub music: Option<PathBuf>,
    /// No music
    #[arg(long)]
    pub no_music: bool,
    /// Player starts to use, e.g. 3,7 (default: picked)
    #[arg(long, value_delimiter = ',')]
    pub spawns: Vec<usize>,
    /// Shot file to write
    #[arg(short, long)]
    pub output: PathBuf,
    /// Also render it to this video
    #[arg(long)]
    pub render: Option<PathBuf>,
    #[arg(long)]
    pub draft: bool,
    /// Named canvas preset (720p, 1080p, 1440p, 4k, vertical, portrait, square, card, banner)
    #[arg(long)]
    pub size: Option<String>,
    #[arg(long)]
    pub width: Option<u32>,
    #[arg(long)]
    pub height: Option<u32>,
    /// Photo mode style for every frame (showcase, cinematic, neon, ...)
    #[arg(long)]
    pub style: Option<String>,
    #[command(flatten)]
    pub logo: LogoArgs,
}

#[derive(Args, Debug)]
pub struct ImportArgs {
    /// Map file (.ut2, .un2, ...)
    pub map: PathBuf,
    /// Shot file (one scene) or folder (one file per scene)
    #[arg(short, long)]
    pub output: PathBuf,
    /// Scene by tag or name (default: every scene that moves the camera)
    #[arg(long)]
    pub scene: Option<String>,
    /// Camera keys per second
    #[arg(long, default_value_t = movie::matinee::BAKE_RATE)]
    pub rate: f32,
    /// Also import scenes that move an actor instead of the camera
    #[arg(long)]
    pub include_actor_scenes: bool,
    /// Camera aim before the scene's first orientation change:
    /// interpolate (between point rotations), face-path, or none
    #[arg(long, default_value = "interpolate")]
    pub orientation: String,
}

#[derive(Args, Debug)]
pub struct RenderArgs {
    pub movie: PathBuf,
    /// Video file (.mp4 .mov .webm .gif) or a folder for PNG frames
    #[arg(short, long)]
    pub output: PathBuf,
    /// Named canvas preset (720p, 1080p, 1440p, 4k, vertical, portrait, square, card, banner)
    #[arg(long)]
    pub size: Option<String>,
    #[arg(long)]
    pub width: Option<u32>,
    #[arg(long)]
    pub height: Option<u32>,
    #[arg(long)]
    pub fps: Option<f32>,
    /// Render at this multiple and downsample (1-4)
    #[arg(long)]
    pub supersample: Option<u32>,
    /// Fast preview: no supersampling
    #[arg(long)]
    pub draft: bool,
    /// Start at this many seconds
    #[arg(long)]
    pub start: Option<f32>,
    /// Stop at this many seconds
    #[arg(long)]
    pub end: Option<f32>,
    /// Photo mode style for every frame (showcase, cinematic, neon, ...)
    #[arg(long)]
    pub style: Option<String>,
    #[command(flatten)]
    pub logo: LogoArgs,
}

#[derive(Args, Debug)]
pub struct PresetArgs {
    /// orbit, dolly or flythrough
    pub template: String,
    /// Character package/glTF (orbit, dolly) or map (flythrough)
    pub input: PathBuf,
    /// Shot file to write
    #[arg(short, long)]
    pub output: PathBuf,
    /// Object inside the package (character mesh)
    #[arg(long)]
    pub asset: Option<String>,
    /// Animation to play (orbit, dolly)
    #[arg(long)]
    pub anim: Option<String>,
    /// Stand the character in this map (orbit, dolly)
    #[arg(long)]
    pub map: Option<PathBuf>,
    /// Player start to stand on when --map is given
    #[arg(long, default_value_t = 0)]
    pub spawn: usize,
    /// Seconds (orbit, dolly)
    #[arg(long, default_value_t = 8.0)]
    pub duration: f32,
    /// Camera speed in Unreal units per second (flythrough)
    #[arg(long, default_value_t = 450.0)]
    pub speed: f32,
    /// Also render it to this video or frame folder
    #[arg(long)]
    pub render: Option<PathBuf>,
    /// Render as a fast draft
    #[arg(long)]
    pub draft: bool,
    /// Named canvas preset (720p, 1080p, 1440p, 4k, vertical, portrait, square, card, banner)
    #[arg(long)]
    pub size: Option<String>,
    #[arg(long)]
    pub width: Option<u32>,
    #[arg(long)]
    pub height: Option<u32>,
    /// Photo mode style for every frame (showcase, cinematic, neon, ...)
    #[arg(long)]
    pub style: Option<String>,
    #[command(flatten)]
    pub logo: LogoArgs,
}

pub fn run(cmd: &MovieCommand) -> anyhow::Result<()> {
    match cmd {
        MovieCommand::Matinee { map, json } => list_matinee(map, *json),
        MovieCommand::Import(args) => import(args),
        MovieCommand::Render(args) => render(args),
        MovieCommand::Frame {
            movie,
            time,
            output,
            size,
            width,
            height,
            style,
            logo,
        } => frame(
            movie,
            *time,
            output,
            size.as_deref(),
            *width,
            *height,
            style.as_deref(),
            logo,
        ),
        MovieCommand::Preset(args) => preset(args),
        MovieCommand::Duel(args) => duel(args),
    }
}

fn read_scenes(map: &Path) -> anyhow::Result<Vec<matinee::MatineeScene>> {
    let (pkg, data) =
        Package::open(map).with_context(|| format!("failed to open {}", map.display()))?;
    Ok(matinee::read_scenes(&pkg, &data)?)
}

fn list_matinee(map: &Path, json: bool) -> anyhow::Result<()> {
    let scenes = read_scenes(map)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&scenes)?);
        return Ok(());
    }
    if scenes.is_empty() {
        println!("{} has no Matinee scenes", map.display());
        return Ok(());
    }
    for s in &scenes {
        println!(
            "{}  tag={}  {:.1}s  {} actions{}",
            s.name,
            s.tag.as_deref().unwrap_or("-"),
            s.total_time(),
            s.actions.len(),
            if s.affects_actor {
                "  (moves an actor)"
            } else {
                ""
            }
        );
    }
    Ok(())
}

fn safe_name(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn import(args: &ImportArgs) -> anyhow::Result<()> {
    let scenes = read_scenes(&args.map)?;
    let picked: Vec<_> = scenes
        .iter()
        .filter(|s| match &args.scene {
            Some(want) => {
                s.name.eq_ignore_ascii_case(want)
                    || s.tag
                        .as_deref()
                        .is_some_and(|t| t.eq_ignore_ascii_case(want))
            }
            None => {
                (args.include_actor_scenes || !s.affects_actor)
                    && s.total_time() > 0.0
                    && !s.actions.is_empty()
            }
        })
        .collect();
    if picked.is_empty() {
        let names: Vec<String> = scenes
            .iter()
            .map(|s| format!("{} ({})", s.tag.as_deref().unwrap_or("-"), s.name))
            .collect();
        bail!(
            "no matching Matinee scene in {}; it has: {}",
            args.map.display(),
            if names.is_empty() {
                "none".into()
            } else {
                names.join(", ")
            }
        );
    }
    let mode = match args.orientation.to_ascii_lowercase().as_str() {
        "interpolate" => matinee::CamOrientation::Interpolate,
        "face-path" | "facepath" => matinee::CamOrientation::FacePath,
        "none" => matinee::CamOrientation::None,
        other => bail!("unknown --orientation {other:?}; use interpolate, face-path or none"),
    };
    let map = std::fs::canonicalize(&args.map).unwrap_or_else(|_| args.map.clone());
    let single = picked.len() == 1 && args.output.extension().is_some_and(|e| e == "json");
    for s in picked {
        let m = movie::matinee::bake_with(s, &map, args.rate, mode);
        let path = if single {
            args.output.clone()
        } else {
            let stem = map
                .file_stem()
                .map(|x| x.to_string_lossy().into_owned())
                .unwrap_or_default();
            args.output.join(format!(
                "{}-{}.movie.json",
                safe_name(&stem),
                safe_name(s.tag.as_deref().unwrap_or(&s.name))
            ))
        };
        m.save(&path)?;
        println!(
            "{}: {:.1}s, {} camera keys, {} cuts -> {}",
            s.tag.as_deref().unwrap_or(&s.name),
            m.duration(),
            m.cameras.first().map_or(0, |c| c.keys.len()),
            m.cameras
                .first()
                .map_or(0, |c| c.keys.iter().filter(|k| k.cut).count()),
            path.display()
        );
    }
    Ok(())
}

fn loader(path: &Path, asset: Option<&str>) -> anyhow::Result<unrealizer_viewer::ViewMesh> {
    super::render::load_subject(path, asset)
}

fn render_with(movie: &Movie, output: &Output, opts: &RenderOptions) -> anyhow::Result<()> {
    let t0 = Instant::now();
    let mut stage = MovieStage::load(movie, &loader)?;
    eprintln!(
        "Loaded the set in {:.1}s ({} frames at {} fps, {}x{})",
        t0.elapsed().as_secs_f32(),
        movie.frame_count(),
        movie.fps,
        movie.width,
        movie.height
    );
    let (device, queue) = photo::headless_device()?;
    let mut gpu = PhotoRenderer::new(&device, &queue);
    let cancel = AtomicBool::new(false);
    let mut last_print = Instant::now();
    let done = movie_render::render_movie(
        movie,
        &mut stage,
        &mut gpu,
        &device,
        &queue,
        output,
        opts,
        &cancel,
        &mut |p| {
            if last_print.elapsed().as_secs_f32() > 2.0 || p.done == p.total {
                last_print = Instant::now();
                eprintln!(
                    "  frame {}/{}  {:.1} fps  about {:.0}s left",
                    p.done,
                    p.total,
                    p.done as f32 / p.elapsed_s.max(1e-3),
                    p.eta_s()
                );
            }
        },
    )?;
    let target = match output {
        Output::Video(p) | Output::Frames(p) => p.display().to_string(),
    };
    eprintln!(
        "Wrote {target} ({} frames in {:.1}s, {:.1} fps)",
        done.done,
        done.elapsed_s,
        done.done as f32 / done.elapsed_s.max(1e-3)
    );
    Ok(())
}

fn apply_size_and_logo(
    m: &mut Movie,
    size: Option<&str>,
    width: Option<u32>,
    height: Option<u32>,
    logo: &LogoArgs,
) -> anyhow::Result<()> {
    if let Some(s) = size {
        let (w, h) = photo::parse_size_preset(s)
            .ok_or_else(|| anyhow!("unknown size preset {s:?}; use {}", photo::SIZE_PRESETS))?;
        m.width = w;
        m.height = h;
    }
    if let Some(v) = width {
        if v == 0 {
            anyhow::bail!("--width must be greater than 0");
        }
        m.width = v;
    }
    if let Some(v) = height {
        if v == 0 {
            anyhow::bail!("--height must be greater than 0");
        }
        m.height = v;
    }
    if let Some(path) = &logo.logo {
        if !logo.logo_size.is_finite() {
            anyhow::bail!("--logo-size must be a finite number");
        }
        if !logo.logo_opacity.is_finite() {
            anyhow::bail!("--logo-opacity must be a finite number");
        }
        let anchor = photo::Anchor::parse(&logo.logo_anchor)?;
        let abs = std::fs::canonicalize(path).unwrap_or_else(|_| {
            if path.is_relative() {
                std::env::current_dir()
                    .map(|d| d.join(path))
                    .unwrap_or_else(|_| path.clone())
            } else {
                path.clone()
            }
        });
        m.overlays
            .retain(|ov| !matches!(ov, photo::Overlay::Logo { .. }));
        if let Some(photo_cfg) = m.photo.as_mut() {
            photo_cfg
                .overlays
                .retain(|ov| !matches!(ov, photo::Overlay::Logo { .. }));
        }
        m.overlays.push(photo::Overlay::Logo {
            path: abs,
            anchor,
            size: logo.logo_size.clamp(0.01, 1.0),
            opacity: logo.logo_opacity.clamp(0.0, 1.0),
        });
    }
    Ok(())
}

fn render(args: &RenderArgs) -> anyhow::Result<()> {
    let mut m = Movie::load(&args.movie)?;
    apply_size_and_logo(
        &mut m,
        args.size.as_deref(),
        args.width,
        args.height,
        &args.logo,
    )?;
    if let Some(v) = args.fps {
        m.fps = v.clamp(1.0, 240.0);
    }
    if let Some(v) = args.supersample {
        m.supersample = v.clamp(1, 4);
    }
    if let Some(s) = &args.style {
        m.style = Some(s.clone());
    }
    let opts = RenderOptions {
        start: args.start,
        end: args.end,
        draft: args.draft,
    };
    render_with(&m, &Output::from_path(&args.output), &opts)
}

#[allow(clippy::too_many_arguments)]
fn frame(
    path: &Path,
    t: f32,
    output: &Path,
    size: Option<&str>,
    width: Option<u32>,
    height: Option<u32>,
    style: Option<&str>,
    logo: &LogoArgs,
) -> anyhow::Result<()> {
    let mut m = Movie::load(path)?;
    if let Some(s) = style {
        m.style = Some(s.to_string());
    }
    apply_size_and_logo(&mut m, size, width, height, logo)?;
    let mut stage = MovieStage::load(&m, &loader)?;
    if let Some(c) = m.camera_at(t) {
        eprintln!(
            "Camera at ({:.0}, {:.0}, {:.0}), pitch {:.1}, yaw {:.1}, FOV {:.1} (Unreal)",
            c.eye.x,
            c.eye.y,
            c.eye.z,
            c.pitch,
            c.yaw.rem_euclid(360.0),
            movie::vertical_to_unreal_fov(c.fov_y)
        );
    }
    if let Some((lo, hi)) = stage.scene.bounds() {
        eprintln!(
            "Set bounds ({:.0}, {:.0}, {:.0}) to ({:.0}, {:.0}, {:.0})",
            lo.x, lo.y, lo.z, hi.x, hi.y, hi.z
        );
    }
    let (device, queue) = photo::headless_device()?;
    let mut gpu = PhotoRenderer::new(&device, &queue);
    let img = movie_render::render_still(&m, &mut stage, &mut gpu, &device, &queue, t)?;
    if let Some(dir) = output.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)?;
    }
    img.save(output)
        .with_context(|| format!("writing {}", output.display()))?;
    eprintln!("Wrote {} (t={t:.2}s)", output.display());
    Ok(())
}

fn preset(args: &PresetArgs) -> anyhow::Result<()> {
    let template = presets::Template::parse(&args.template).ok_or_else(|| {
        anyhow!(
            "unknown template {:?}; use orbit, dolly or flythrough",
            args.template
        )
    })?;
    let input = std::fs::canonicalize(&args.input).unwrap_or_else(|_| args.input.clone());
    let mut m = match template {
        presets::Template::Flythrough => {
            let map = loader(&input, None)?;
            eprintln!("Map has {} player starts", map.spawns.len());
            presets::flythrough(&input, &map.spawns, map.bounds(), args.speed)
        }
        presets::Template::Orbit | presets::Template::Dolly => {
            let mesh = loader(&input, args.asset.as_deref())
                .map_err(|e| super::explain_missing_asset(e, &args.input))?;
            let mut height = mesh.bounds().map_or(180.0, |(lo, hi)| hi.z - lo.z);
            if args.map.is_some() {
                // Placed in a map, the actor is drawn at the game's own size.
                height *= mesh.skin.as_ref().map_or(1.0, |s| s.game_scale);
            }
            let asset = args.asset.as_deref().or(Some(mesh.name.as_str()));
            let mut m = if template == presets::Template::Orbit {
                presets::orbit(
                    &input,
                    asset,
                    args.anim.as_deref(),
                    height,
                    args.duration,
                    1.0,
                )
            } else {
                presets::dolly(&input, asset, args.anim.as_deref(), height, args.duration)
            };
            // Keep the asset only when the user named it (the mesh name may
            // not be a listable export name).
            if args.asset.is_none() {
                m.actors[0].asset = None;
            }
            m
        }
    };
    if let Some(map) = &args.map {
        if template != presets::Template::Flythrough {
            let map = std::fs::canonicalize(map).unwrap_or_else(|_| map.clone());
            m.map = Some(map);
            m.actors[0].spawn = Some(args.spawn);
        }
    }
    if let Some(s) = &args.style {
        m.style = Some(s.clone());
    }
    apply_size_and_logo(
        &mut m,
        args.size.as_deref(),
        args.width,
        args.height,
        &args.logo,
    )?;
    // Map scenes need the camera moved to the spawn: presets frame the
    // character at the origin.
    if m.map.is_some() && template != presets::Template::Flythrough {
        shift_cameras_to_spawn(&mut m)?;
    }
    m.save(&args.output)?;
    eprintln!("Wrote {} ({:.1}s)", args.output.display(), m.duration());
    if let Some(out) = &args.render {
        render_with(
            &m,
            &Output::from_path(out),
            &RenderOptions {
                draft: args.draft,
                ..Default::default()
            },
        )?;
    }
    Ok(())
}

fn duel(args: &DuelArgs) -> anyhow::Result<()> {
    use unrealizer_viewer::movie::scenario;
    let map = std::fs::canonicalize(&args.map).unwrap_or_else(|_| args.map.clone());
    let mesh = loader(&map, None)?;
    let abs = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let a_src = abs(&args.a);
    let b_src = abs(args.b.as_deref().unwrap_or(&args.a));
    let spec = scenario::DuelSpec {
        map: map.clone(),
        a: scenario::ut2004_fighter(&a_src, args.a_asset.as_deref(), &args.a_weapon),
        b: scenario::ut2004_fighter(&b_src, args.b_asset.as_deref(), &args.b_weapon),
        music: if args.no_music {
            None
        } else {
            args.music
                .as_deref()
                .map(abs)
                .or_else(|| scenario::map_music(&map))
        },
        spawns: match args.spawns.as_slice() {
            [a, b] => Some((*a, *b)),
            [] => None,
            _ => bail!("--spawns takes two numbers, e.g. 3,7"),
        },
    };
    let mut spec = spec;
    for f in [&mut spec.a, &mut spec.b] {
        if let Ok(mesh) = loader(&f.source, f.asset.as_deref()) {
            let scale = mesh.skin.as_ref().map_or(1.0, |s| s.game_scale);
            f.height = mesh.bounds().map_or(0.0, |(lo, hi)| hi.z - lo.z) * scale;
        }
    }
    if spec.a.weapon.is_none() {
        eprintln!(
            "No Weapons.ukx next to {}: fighting bare-handed",
            a_src.display()
        );
    }
    let mut m = scenario::duel(&spec, &mesh)?;
    if let Some(s) = &args.style {
        m.style = Some(s.clone());
    }
    apply_size_and_logo(
        &mut m,
        args.size.as_deref(),
        args.width,
        args.height,
        &args.logo,
    )?;
    m.save(&args.output)?;
    eprintln!(
        "Wrote {} ({:.1}s){}",
        args.output.display(),
        m.duration(),
        m.music
            .as_ref()
            .map(|x| format!(", music {}", x.sound.file.display()))
            .unwrap_or_default()
    );
    if let Some(out) = &args.render {
        render_with(
            &m,
            &Output::from_path(out),
            &RenderOptions {
                draft: args.draft,
                ..Default::default()
            },
        )?;
    }
    Ok(())
}

/// Move a character preset's cameras to where its actor stands in the map.
fn shift_cameras_to_spawn(m: &mut Movie) -> anyhow::Result<()> {
    let stage = MovieStage::load(m, &loader)?;
    if let Some(&(spot, turn)) = stage.actor_spots.first() {
        presets::relocate(m, spot, turn);
    }
    Ok(())
}
