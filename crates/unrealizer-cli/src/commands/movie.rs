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

fn has_duration(scene: &matinee::MatineeScene) -> bool {
    scene.total_time() > 0.0
        || scene
            .actions
            .iter()
            .any(|a| a.constant_velocity && a.path_velocity > 0.0)
}

fn import_name(used: &mut std::collections::HashSet<String>, map: &str, scene: &str) -> String {
    let base = format!("{}-{}", safe_name(map), safe_name(scene));
    let mut stem = base.clone();
    let mut suffix = 2;
    while !used.insert(stem.to_ascii_lowercase()) {
        stem = format!("{base}-{suffix}");
        suffix += 1;
    }
    format!("{stem}.movie.json")
}

/// Whether `output` is one shot file rather than a folder for all `scenes`.
fn import_to_file(output: &Path, scenes: &[&str]) -> anyhow::Result<bool> {
    let is_json = output
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("json"));
    if !is_json || output.is_dir() {
        return Ok(false);
    }
    if scenes.len() > 1 {
        bail!(
            "{} scenes match, so -o must be a folder; or pick one with --scene: {}",
            scenes.len(),
            scenes.join(", ")
        );
    }
    Ok(true)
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
                    && has_duration(s)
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
    let names: Vec<&str> = picked.iter().map(|s| s.name.as_str()).collect();
    let to_file = import_to_file(&args.output, &names)?;
    let mut used = std::collections::HashSet::new();
    let mut guard = unrealizer_core::files::OutputGuard::new([&map]);
    let mut planned = Vec::new();
    for s in picked {
        let path = if to_file {
            args.output.clone()
        } else {
            let stem = map
                .file_stem()
                .map(|x| x.to_string_lossy().into_owned())
                .unwrap_or_default();
            args.output.join(import_name(
                &mut used,
                &stem,
                s.tag.as_deref().unwrap_or(&s.name),
            ))
        };
        guard.export(&path)?;
        if path.try_exists()? {
            movie::matinee::bake_with(s, &map, args.rate, mode).check_shot_path(&path)?;
        }
        planned.push((s, path));
    }
    for (s, path) in planned {
        let m = movie::matinee::bake_with(s, &map, args.rate, mode);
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

fn subject_path(path: &Path) -> anyhow::Result<PathBuf> {
    resolve_subject(path, super::ue45::using_game(), |p| {
        Ok(super::ue45::load(p)?.path)
    })
}

fn resolve_subject(
    path: &Path,
    game: bool,
    resolve: impl FnOnce(&Path) -> anyhow::Result<String>,
) -> anyhow::Result<PathBuf> {
    let disk = path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("gem") || e.eq_ignore_ascii_case("mac"));
    if game && !disk {
        let loaded = resolve(path)?;
        return Ok(PathBuf::from(format!(
            "/{}",
            loaded.trim_start_matches('/')
        )));
    }
    Ok(std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf()))
}

fn save_generated(m: &Movie, path: &Path, render: Option<&Path>) -> anyhow::Result<()> {
    let mut guard = m.output_guard();
    guard.export(path)?;
    if let Some(out) = render {
        guard.export(out)?;
        Output::from_path(out).check(m, &RenderOptions::default(), Some(path))?;
    }
    m.check_shot_path(path)?;
    m.save(path)
}

fn loader(path: &Path, asset: Option<&str>) -> anyhow::Result<unrealizer_viewer::ViewMesh> {
    super::render::load_subject(path, asset)
}

fn render_with(movie: &Movie, output: &Output, opts: &RenderOptions) -> anyhow::Result<()> {
    // A dying ffmpeg must be an error here, not a signal that ends the program
    // and leaves the unfinished video behind.
    #[cfg(unix)]
    // SAFETY: only changes how this process treats a broken pipe.
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
    }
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

/// `--style` beats the shot file's own `photo` settings, while a `style`
/// written in the file does not.
fn override_style(m: &mut Movie, style: &str) -> anyhow::Result<()> {
    let mut settings = m.photo.take().unwrap_or_default();
    settings.apply_style(style)?;
    m.photo = Some(settings);
    m.style = None;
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
        override_style(&mut m, s)?;
    }
    let opts = RenderOptions {
        start: args.start,
        end: args.end,
        draft: args.draft,
    };
    let output = Output::from_path(&args.output);
    output.check(&m, &opts, Some(&args.movie))?;
    render_with(&m, &output, &opts)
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
        override_style(&mut m, s)?;
    }
    apply_size_and_logo(&mut m, size, width, height, logo)?;
    let mut guard = m.output_guard();
    guard.protect(path);
    guard.export(output)?;
    photo::picture_format(output)?;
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
    photo::save_picture(&img, output)?;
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
    if template != presets::Template::Flythrough
        && (!args.duration.is_finite() || args.duration <= 0.0)
    {
        bail!("--duration must be finite and greater than 0");
    }
    let input = subject_path(&args.input)?;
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
            m.map = Some(subject_path(map)?);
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
    save_generated(&m, &args.output, args.render.as_deref())?;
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
    duel_with(args, &loader)
}

fn duel_with(args: &DuelArgs, loader: &movie_render::Loader) -> anyhow::Result<()> {
    use unrealizer_viewer::movie::scenario;
    let map = subject_path(&args.map)?;
    let mesh = loader(&map, None)?;
    let abs = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let a_src = subject_path(&args.a)?;
    let b_src = match &args.b {
        Some(path) => subject_path(path)?,
        None => a_src.clone(),
    };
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
        let mesh = loader(&f.source, f.asset.as_deref()).with_context(|| {
            format!(
                "loading fighter {} from {}",
                f.asset.as_deref().unwrap_or("(default)"),
                f.source.display()
            )
        })?;
        let scale = mesh.skin.as_ref().map_or(1.0, |s| s.game_scale);
        f.height = mesh.bounds().map_or(0.0, |(lo, hi)| hi.z - lo.z) * scale;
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
    save_generated(&m, &args.output, args.render.as_deref())?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Parser)]
    struct TestCommand {
        #[command(subcommand)]
        command: MovieCommand,
    }

    fn temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("movie-cli-{label}-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        dir
    }

    #[test]
    fn several_scenes_need_a_folder() {
        let file = Path::new("shots/intro.movie.json");
        assert!(import_to_file(file, &["Intro"]).unwrap());
        assert!(!import_to_file(Path::new("shots"), &["Intro", "Outro"]).unwrap());
        let err = import_to_file(file, &["Intro", "Outro"]).unwrap_err();
        assert!(err.to_string().contains("Intro, Outro"), "{err}");
    }

    #[test]
    fn repeated_scene_names_get_unique_suffixes() {
        let mut used = std::collections::HashSet::new();
        let names = ["Intro", "Intro", "intro", "A.B", "A B", "Intro-2"]
            .map(|s| import_name(&mut used, "DM-Test", s));
        assert_eq!(
            names,
            [
                "DM-Test-Intro.movie.json",
                "DM-Test-Intro-2.movie.json",
                "DM-Test-intro-3.movie.json",
                "DM-Test-A_B.movie.json",
                "DM-Test-A_B-2.movie.json",
                "DM-Test-Intro-2-2.movie.json"
            ]
        );
    }

    #[test]
    fn constant_velocity_counts_as_motion() {
        let point = |x| matinee::MatAction {
            name: "Move".into(),
            class: "ActionMoveCamera".into(),
            kind: matinee::ActionKind::MoveCamera,
            path_style: matinee::PathStyle::Linear,
            point: Some(matinee::InterpPoint {
                name: "point".into(),
                location: [x, 0.0, 0.0],
                rotation: [0; 3],
            }),
            duration: 0.0,
            comment: None,
            start_control: [0.0; 3],
            end_control: [0.0; 3],
            constant_velocity: true,
            path_velocity: 100.0,
            sub_actions: vec![],
        };
        let scene = matinee::MatineeScene {
            name: "Scene".into(),
            tag: None,
            affects_actor: false,
            affected_actor: None,
            looping: false,
            cinematic_view: true,
            next_scene_tag: None,
            actions: vec![point(0.0), point(300.0)],
        };
        assert!(has_duration(&scene));
        let movie = movie::matinee::bake(&scene, Path::new("map.ut2"), 30.0);
        assert!((movie.duration() - 3.0).abs() < 0.05);
    }

    #[test]
    fn generated_shot_protects_inputs_and_other_outputs() {
        let dir = temp_dir("outputs");
        let actor = dir.join("actor.gltf");
        let path = dir.join("shot.json");
        let map = dir.join("map.gltf");
        let weapon = dir.join("weapon.gltf");
        let mut m = Movie {
            map: Some(map.clone()),
            ..Default::default()
        };
        m.actors.push(movie::Actor {
            source: actor.clone(),
            weapon: Some(movie::WeaponSpec {
                source: weapon.clone(),
                ..Default::default()
            }),
            ..Default::default()
        });
        for input in [&actor, &map, &weapon] {
            std::fs::write(input, "mesh").unwrap();
            assert!(save_generated(&m, input, None).is_err());
            assert!(save_generated(&m, &path, Some(input)).is_err());
            assert_eq!(std::fs::read(input).unwrap(), b"mesh");
        }
        assert!(save_generated(&m, &path, Some(&path)).is_err());
        let frames = dir.join("frames");
        for name in ["frame_00001.png", "audio.wav"] {
            assert!(save_generated(&m, &frames.join(name), Some(&frames)).is_err());
            assert!(!frames.exists());
        }
        assert!(!path.exists());
        save_generated(&m, &path, None).unwrap();
        save_generated(&m, &path, None).unwrap();
        m.title = "changed".into();
        assert!(save_generated(&m, &path, None).is_err());
        assert!(Movie::load(&path).unwrap().title.is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn archive_paths_stay_rooted_and_disk_scripts_stay_local() {
        let dir = temp_dir("vfs");
        let path = dir.join("shot.json");
        let src = resolve_subject(Path::new("hero"), true, |_| {
            Ok("Game/Characters/hero.uasset".into())
        })
        .unwrap();
        let mut movie = Movie::default();
        movie.actors.push(movie::Actor {
            source: src,
            ..Default::default()
        });
        movie.save(&path).unwrap();
        assert_eq!(
            Movie::load(&path).unwrap().actors[0].source,
            Path::new("/Game/Characters/hero.uasset")
        );
        for name in ["hero.gem", "hero.MAC"] {
            let disk = dir.join(name);
            assert_eq!(resolve_subject(&disk, true, |_| panic!()).unwrap(), disk);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn character_presets_reject_bad_durations_before_loading() {
        for template in ["orbit", "dolly"] {
            for d in ["NaN", "inf", "0", "-1"] {
                let args = TestCommand::parse_from([
                    "test",
                    "preset",
                    template,
                    "missing.gltf",
                    "-o",
                    "bad.json",
                    &format!("--duration={d}"),
                ]);
                assert!(run(&args.command)
                    .unwrap_err()
                    .to_string()
                    .contains("--duration"));
            }
        }
    }

    #[test]
    fn failed_fighter_load_writes_no_duel() {
        let dir = temp_dir("duel");
        let out = dir.join("duel.json");
        let cmd = TestCommand::parse_from([
            "test",
            "duel",
            "map.ut2",
            "--a",
            "a.ukx",
            "--b",
            "b.ukx",
            "--b-asset",
            "Hero",
            "--no-music",
            "-o",
            out.to_str().unwrap(),
        ]);
        let MovieCommand::Duel(args) = cmd.command else {
            unreachable!()
        };
        let result = duel_with(&args, &|p, _| {
            if p.ends_with("b.ukx") {
                bail!("missing");
            }
            Ok(unrealizer_viewer::ViewMesh::from_ir(
                &unrealizer_core::ir::IrSkeletalMesh::new("empty"),
                unrealizer_viewer::scene::AssetKind::Map,
                "test",
                &[],
            ))
        });
        let error = result.unwrap_err().to_string();
        assert!(error.contains("Hero") && error.contains("b.ukx"), "{error}");
        assert!(!out.exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn command_line_style_beats_the_file_photo_settings() {
        let mut m: Movie = serde_json::from_str(
            r#"{"style":"neon","photo":{"background":{"type":"transparent"},"light_angle":20}}"#,
        )
        .unwrap();
        override_style(&mut m, "retro").unwrap();
        let s = m.photo_settings().unwrap();
        assert!(matches!(s.background, photo::Background::Solid { .. }));
        assert_eq!(s.light_angle, 0.0);
        assert!(override_style(&mut m, "nope").is_err());
    }

    #[test]
    fn frame_refuses_to_write_over_the_movie_or_logo() {
        let dir = temp_dir("frame");
        let shot = dir.join("movie.json");
        Movie::default().save(&shot).unwrap();
        let logo = dir.join("logo.png");
        std::fs::write(&logo, "logo").unwrap();
        let args = LogoArgs {
            logo: Some(logo.clone()),
            ..Default::default()
        };
        for out in [&shot, &logo] {
            let err = frame(&shot, 0.0, out, None, None, None, None, &args).unwrap_err();
            assert!(err.to_string().contains("overwrite"));
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}
