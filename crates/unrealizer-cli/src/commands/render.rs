// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! `unrealizer render`: scripted showcase renders (the viewer's Photo Mode
//! without the window). A JSON recipe sets everything; flags override it.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use anyhow::{anyhow, bail, Context};
use clap::Args;
use unrealizer_core::archive::LoadedPackage;
use unrealizer_viewer::loaders;
use unrealizer_viewer::photo::{
    self, Anchor, Background, LightPreset, Look, MapBackdrop, Overlay, PhotoRenderer,
    PhotoSettings, Rgb, Shot, ToneMap,
};
use unrealizer_viewer::Scene;

#[derive(Args, Debug)]
pub struct RenderArgs {
    /// Package, UT99 PS2 .lin map, .3d pair, or converted .gltf to render
    pub input: PathBuf,
    /// Output PNG
    #[arg(short, long)]
    pub output: PathBuf,
    /// Object inside the package (default: the first viewable mesh)
    #[arg(long)]
    pub asset: Option<String>,
    /// Render recipe JSON (the viewer's "Save recipe"); flags below override it
    #[arg(long)]
    pub recipe: Option<PathBuf>,
    /// One-click look: showcase, cinematic, neon, sunset, noir, comic, vapor, retro
    #[arg(long)]
    pub style: Option<String>,
    /// Named canvas preset (720p, 1080p, 1440p, 4k, vertical, portrait, square, card, banner)
    #[arg(long)]
    pub size: Option<String>,
    #[arg(long)]
    pub width: Option<u32>,
    #[arg(long)]
    pub height: Option<u32>,
    /// Render at N× and downsample (1-4)
    #[arg(long)]
    pub supersample: Option<u32>,
    /// front, three-quarter, side, back, hero, overhead, portrait
    #[arg(long)]
    pub shot: Option<String>,
    /// Extra turn around the subject, degrees
    #[arg(long)]
    pub orbit: Option<f32>,
    /// Lens focal length, mm (24 wide … 85 portrait)
    #[arg(long)]
    pub focal: Option<f32>,
    /// Depth-of-field aperture f-stop (e.g. 2.2); enables DoF
    #[arg(long)]
    pub fstop: Option<f32>,
    /// Disable Depth of Field bokeh even when enabled by a style/recipe
    #[arg(long)]
    pub no_dof: bool,
    /// Animation to pose from (default: bind pose)
    #[arg(long)]
    pub anim: Option<String>,
    /// Seconds into the animation
    #[arg(long)]
    pub time: Option<f32>,
    /// Frame number into the animation (instead of --time)
    #[arg(long)]
    pub frame: Option<u32>,
    /// Background: "#rrggbb", or "#top,#bottom" for a gradient
    #[arg(long)]
    pub background: Option<String>,
    /// Background picture (scaled to cover)
    #[arg(long)]
    pub bg_image: Option<PathBuf>,
    /// Equirectangular panorama (.hdr/.exr/.png/.jpg); also lights the subject
    #[arg(long)]
    pub hdri: Option<PathBuf>,
    /// Transparent background (PNG alpha)
    #[arg(long)]
    pub transparent: bool,
    /// Stand the subject in a map (.unr …) at a player start
    #[arg(long)]
    pub map: Option<PathBuf>,
    /// Which player start in --map
    #[arg(long)]
    pub spawn: Option<usize>,
    /// editor, studio, cinematic-studio, dramatic, sunset, neon, moonlight, flat
    #[arg(long)]
    pub light: Option<String>,
    /// none, cinematic, noir, vintage, synthwave, toon, retro
    #[arg(long)]
    pub look: Option<String>,
    /// Linear HDR tone map: agx, agx-high, aces
    #[arg(long)]
    pub tonemap: Option<String>,
    #[arg(long)]
    pub bloom: Option<f32>,
    /// Brightness threshold for bloom extraction (e.g. 1.2 for HDR)
    #[arg(long)]
    pub bloom_threshold: Option<f32>,
    /// Enable skin SSS, hard-surface clearcoat, and glossy cornea shaders
    #[arg(long)]
    pub cinematic_materials: bool,
    /// Disable cinematic character shaders even when enabled by a style/recipe
    #[arg(long, conflicts_with = "cinematic_materials")]
    pub no_cinematic_materials: bool,
    /// Outline width in pixels at 1080p
    #[arg(long)]
    pub outline: Option<f32>,
    #[arg(long)]
    pub outline_color: Option<Rgb>,
    #[arg(long)]
    pub vignette: Option<f32>,
    /// Turn off key-light shadows and ambient occlusion
    #[arg(long)]
    pub no_shadows: bool,
    /// Big title text (bottom left)
    #[arg(long)]
    pub title: Option<String>,
    /// Smaller line under the title
    #[arg(long)]
    pub subtitle: Option<String>,
    /// Logo image (default anchor: top-right)
    #[arg(long)]
    pub logo: Option<PathBuf>,
    /// Logo placement: top-left, top, top-right, left, center, right, bottom-left, bottom, bottom-right
    #[arg(long, default_value = "top-right")]
    pub logo_anchor: String,
    /// Logo height as a fraction of image height (default 0.12)
    #[arg(long, default_value_t = 0.12)]
    pub logo_size: f32,
    /// Logo opacity 0..1 (default 1.0)
    #[arg(long, default_value_t = 1.0)]
    pub logo_opacity: f32,
    /// Write the final recipe here, to tweak and re-run
    #[arg(long)]
    pub save_recipe: Option<PathBuf>,
}

fn parse_enum<T: serde::de::DeserializeOwned>(what: &str, value: &str) -> anyhow::Result<T> {
    serde_json::from_value(serde_json::Value::String(value.to_ascii_lowercase()))
        .map_err(|_| anyhow!("unknown {what} {value:?}"))
}

/// Recipe from file + style + flags.
fn settings(args: &RenderArgs) -> anyhow::Result<PhotoSettings> {
    let mut s = match &args.recipe {
        Some(path) => PhotoSettings::load(path)?,
        None => PhotoSettings::default(),
    };
    if let Some(style) = &args.style {
        s.apply_style(style)?;
    }
    if args.no_shadows {
        s.post.shadows = false;
    }
    if let Some(size) = &args.size {
        let (w, h) = photo::parse_size_preset(size)
            .ok_or_else(|| anyhow!("unknown size preset {size:?}; use {}", photo::SIZE_PRESETS))?;
        s.width = w;
        s.height = h;
    }
    if let Some(v) = args.width {
        s.width = v;
    }
    if let Some(v) = args.height {
        s.height = v;
    }
    if let Some(v) = args.supersample {
        s.supersample = v;
    }
    if let Some(v) = &args.shot {
        s.camera.shot = parse_enum::<Shot>("shot", v)?;
        s.camera.exact = None;
    }
    if let Some(v) = args.orbit {
        s.camera.orbit = v;
        s.camera.exact = None;
    }
    if let Some(v) = args.focal {
        s.camera.focal_mm = v;
        s.camera.exact = None;
    }
    if let Some(v) = args.fstop {
        s.camera.dof.enabled = true;
        s.camera.dof.fstop = v;
    }
    if args.no_dof {
        s.camera.dof.enabled = false;
    }
    if let Some(v) = &args.anim {
        s.pose.animation = Some(v.clone());
    }
    if let Some(v) = args.time {
        s.pose.time = v;
        s.pose.frame = None;
    }
    if let Some(v) = args.frame {
        s.pose.frame = Some(v);
    }
    if let Some(v) = &args.background {
        s.background = match v.split_once(',') {
            Some((top, bottom)) => Background::Gradient {
                top: top.parse()?,
                bottom: bottom.parse()?,
            },
            None => Background::Solid { color: v.parse()? },
        };
    }
    if let Some(path) = &args.bg_image {
        s.background = Background::Image {
            path: path.clone(),
            blur: 0.0,
        };
    }
    if let Some(path) = &args.hdri {
        s.background = Background::Hdri {
            path: path.clone(),
            rotation: 0.0,
            exposure: 0.0,
            light_from_hdri: true,
        };
    }
    if args.transparent {
        s.background = Background::Transparent;
    }
    if let Some(path) = &args.map {
        s.map = Some(MapBackdrop {
            path: path.clone(),
            ..Default::default()
        });
    }
    if let (Some(i), Some(map)) = (args.spawn, s.map.as_mut()) {
        map.spawn = i;
    }
    if let Some(v) = &args.light {
        s.light = parse_enum::<LightPreset>("light preset", v)?;
    }
    if let Some(v) = &args.look {
        s.post.look = parse_enum::<Look>("look", v)?;
    }
    if let Some(v) = &args.tonemap {
        s.post.tonemap = parse_enum::<ToneMap>("tonemap", v)?;
    }
    if let Some(v) = args.bloom {
        s.post.bloom = v;
    }
    if let Some(v) = args.bloom_threshold {
        s.post.bloom_threshold = v;
    }
    if args.cinematic_materials {
        s.post.cinematic_materials = true;
    }
    if args.no_cinematic_materials {
        s.post.cinematic_materials = false;
    }
    if let Some(v) = args.outline {
        s.post.outline = v;
    }
    if let Some(v) = args.outline_color {
        s.post.outline_color = v;
    }
    if let Some(v) = args.vignette {
        s.post.vignette = v;
    }
    // Title over subtitle in the bottom-left corner. Overlays anchor
    // independently, so a trailing blank line lifts each above the next.
    if let Some(text) = &args.title {
        let lift = if args.subtitle.is_some() { "\n " } else { "" };
        s.overlays.push(Overlay::Text {
            text: format!("{text}{lift}"),
            anchor: Anchor::BottomLeft,
            size: 0.085,
            color: Rgb::hex(0xffffff),
            shadow: true,
            font: None,
        });
    }
    if let Some(text) = &args.subtitle {
        s.overlays.push(Overlay::Text {
            text: text.clone(),
            anchor: Anchor::BottomLeft,
            size: 0.035,
            color: Rgb::hex(0xc8d2e0),
            shadow: true,
            font: None,
        });
    }
    if let Some(path) = &args.logo {
        if !args.logo_size.is_finite() {
            anyhow::bail!("--logo-size must be a finite number");
        }
        if !args.logo_opacity.is_finite() {
            anyhow::bail!("--logo-opacity must be a finite number");
        }
        let abs = std::fs::canonicalize(path).unwrap_or_else(|_| {
            if path.is_relative() {
                std::env::current_dir()
                    .map(|d| d.join(path))
                    .unwrap_or_else(|_| path.clone())
            } else {
                path.clone()
            }
        });
        s.overlays.retain(|ov| !matches!(ov, Overlay::Logo { .. }));
        s.overlays.push(Overlay::Logo {
            path: abs,
            anchor: Anchor::parse(&args.logo_anchor)?,
            size: args.logo_size.clamp(0.01, 1.0),
            opacity: args.logo_opacity.clamp(0.0, 1.0),
        });
    }
    Ok(s)
}

fn load_ue45_game_mesh(
    input: &Path,
    asset: Option<&str>,
) -> anyhow::Result<unrealizer_viewer::ViewMesh> {
    load_ue45_mesh_with_anim(input, asset, None)
}

/// A UE4/UE5 mesh (from `--game` archives or a loose file) with the
/// `AnimSequence` package `anim` baked onto its skeleton.
fn load_ue45_mesh_with_anim(
    input: &Path,
    asset: Option<&str>,
    anim: Option<&Path>,
) -> anyhow::Result<unrealizer_viewer::ViewMesh> {
    let lp = super::ue45::load(input)?;
    let content_root = super::ue45::content_root_for(input);
    let entry = asset.map(|name| loaders::PackageEntry {
        name: name.to_string(),
        class: String::new(),
        export_index: None,
    });
    let mut failed = None;
    let mut anims = |skeleton: &unrealizer_core::ir::IrSkeleton| {
        let Some(anim) = anim else {
            return Vec::new();
        };
        super::ue45::load_anims_for_mesh(&[anim.to_path_buf()], skeleton, content_root.as_deref())
            .unwrap_or_else(|e| {
                failed = Some(e);
                Vec::new()
            })
    };
    let actors: Vec<String> = super::ue45::game()?
        .into_iter()
        .flat_map(|game| game.external_actor_packages(&lp.path))
        .map(str::to_owned)
        .collect();
    let view = load_ue45_view(
        &lp,
        &actors,
        entry.as_ref(),
        format!("UE4/5 · {}", input.display()),
        |rel| {
            super::ue45::load_relative(rel, content_root.as_deref())
                .map_err(|e| unrealizer_core::ParseError::Unsupported(format!("{e:#}")))
        },
        &mut anims,
    )?;
    match failed {
        Some(e) => Err(e),
        None => Ok(view),
    }
}

fn load_ue45_view(
    lp: &LoadedPackage,
    actors: &[String],
    entry: Option<&loaders::PackageEntry>,
    source: String,
    load: impl FnMut(&str) -> unrealizer_core::Result<LoadedPackage>,
    anims: loaders::Ue45Anims<'_>,
) -> anyhow::Result<unrealizer_viewer::ViewMesh> {
    if actors.is_empty() {
        loaders::load_ue45_loaded_animated(lp, entry, source, load, anims)
    } else {
        loaders::load_ue45_loaded_with_actors(lp, entry, source, Some(actors), load)
    }
}

/// `--anim` for a UE4/UE5 subject may name an `AnimSequence` package (a file,
/// or a path inside the `--game` archives) instead of a loaded animation:
/// the subject is then reloaded with it.
fn ue45_anim_package(
    input: &Path,
    asset: Option<&str>,
    subject: &unrealizer_viewer::ViewMesh,
    anim: &str,
) -> Option<anyhow::Result<unrealizer_viewer::ViewMesh>> {
    let loaded = subject.skin.as_ref().is_some_and(|s| {
        s.animations
            .iter()
            .any(|a| a.name.eq_ignore_ascii_case(anim))
    });
    let is_package = super::ue45::using_game()
        || Path::new(anim)
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("uasset"));
    (!loaded && is_package).then(|| load_ue45_mesh_with_anim(input, asset, Some(Path::new(anim))))
}

pub(crate) fn load_subject(
    input: &Path,
    asset: Option<&str>,
) -> anyhow::Result<unrealizer_viewer::ViewMesh> {
    if input
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("gem"))
    {
        let entry = asset.map(|name| loaders::PackageEntry {
            name: name.to_string(),
            class: "GemBlueprint".into(),
            export_index: None,
        });
        return loaders::load(input, entry.as_ref());
    }
    // An import script names its meshes itself (and may run other scripts).
    if input
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("mac"))
    {
        let entry = asset.map(|name| loaders::PackageEntry {
            name: name.to_string(),
            class: "Mesh".into(),
            export_index: None,
        });
        return loaders::load(input, entry.as_ref());
    }
    if super::ue45::using_game() {
        return load_ue45_game_mesh(input, asset);
    }
    let entry = match asset {
        Some(name) => {
            let listing = loaders::list_package(input)?;
            let found = listing
                .viewable
                .iter()
                .find(|e| e.name.eq_ignore_ascii_case(name))
                .cloned()
                .ok_or_else(|| {
                    let names: Vec<&str> =
                        listing.viewable.iter().map(|e| e.name.as_str()).collect();
                    anyhow!(
                        "no viewable {name:?} in {}; try: {}",
                        input.display(),
                        names.join(", ")
                    )
                })?;
            Some(found)
        }
        None => None,
    };
    loaders::load(input, entry.as_ref())
}

fn check_outputs(args: &RenderArgs, settings: &PhotoSettings) -> anyhow::Result<()> {
    photo::picture_format(&args.output)?;
    let mut guard = super::ue45::output_guard(&args.input)?;
    if let Some(path) = &args.recipe {
        guard.protect(path);
    }
    if let Some(map) = &settings.map {
        guard.protect(&map.path);
    }
    if let Some(anim) = &settings.pose.animation {
        guard.protect(anim);
    }
    if let Background::Image { path, .. } | Background::Hdri { path, .. } = &settings.background {
        guard.protect(path);
    }
    for overlay in &settings.overlays {
        match overlay {
            Overlay::Logo { path, .. }
            | Overlay::Text {
                font: Some(path), ..
            } => guard.protect(path),
            _ => {}
        }
    }
    guard.export(&args.output)?;
    if let Some(path) = &args.save_recipe {
        guard.export(path)?;
        if path.try_exists()? {
            let bytes = serde_json::to_vec_pretty(settings)?;
            if std::fs::metadata(path)?.len() != bytes.len() as u64 || std::fs::read(path)? != bytes
            {
                bail!(
                    "refusing to overwrite different content at {}",
                    path.display()
                );
            }
        }
    }
    Ok(())
}

fn pose_for_clip(settings: &PhotoSettings, clip: Option<String>) -> photo::PoseChoice {
    let mut pose = settings.pose.clone();
    if clip.is_some() {
        pose.animation = clip;
    }
    pose
}

pub fn run(args: &RenderArgs) -> anyhow::Result<()> {
    let settings = settings(args)?;
    check_outputs(args, &settings)?;
    let mut scene = Scene::default();
    let subject = load_subject(&args.input, args.asset.as_deref())
        .map_err(|e| super::explain_missing_asset(e, &args.input))?;
    eprintln!(
        "Loaded {} ({} triangles, {} animations)",
        subject.name,
        subject.triangle_count(),
        subject.skin.as_ref().map_or(0, |s| s.animations.len())
    );
    if subject.triangle_count() == 0 {
        bail!(
            "{} has no geometry (0 triangles), so there is nothing to render",
            subject.name
        );
    }
    if subject
        .bounds()
        .is_some_and(|(lo, hi)| (hi - lo).length_squared() <= 1e-12)
    {
        bail!(
            "{} has zero-size geometry (all vertices at one point, nothing to render)",
            subject.name
        );
    }
    let mut clip = None;
    if let Some(anim) = settings.pose.animation.as_deref() {
        if let Some(reloaded) =
            ue45_anim_package(&args.input, args.asset.as_deref(), &subject, anim)
        {
            let reloaded = reloaded?;
            clip = reloaded
                .skin
                .as_ref()
                .and_then(|s| s.animations.first())
                .map(|a| a.name.clone());
            scene.set_single(reloaded);
        } else {
            scene.set_single(subject);
        }
    } else {
        scene.set_single(subject);
    }
    if let Some(anim) = photo::apply_pose(&mut scene, &pose_for_clip(&settings, clip))? {
        eprintln!("Posed from {anim}");
    }
    if let Some(map) = &settings.map {
        let mesh = if super::ue45::using_game() {
            load_ue45_game_mesh(&map.path, None)
        } else {
            loaders::load(&map.path, None)
        }
        .with_context(|| format!("loading map {}", map.path.display()))?;
        let starts = photo::place_on_map(&mut scene, Arc::new(mesh), map);
        eprintln!(
            "Standing in {} at player start {} of {starts}",
            map.path.display(),
            if starts == 0 { 0 } else { map.spawn % starts }
        );
    }

    let started = Instant::now();
    let (device, queue) = photo::headless_device()?;
    let mut renderer = PhotoRenderer::new(&device, &queue);
    let aspect = settings.width as f32 / settings.height.max(1) as f32;
    let camera = photo::shot_camera(&scene, &settings.camera, aspect);
    let profile = photo::cinematic::game_profile(&scene);
    if settings.camera.dof.enabled
        || settings.post.cinematic_materials
        || settings.post.tonemap != photo::cinematic::ToneMap::Aces
    {
        eprintln!(
            "Game profile: {} ({:.5} m/UU, tone map: {})",
            profile.label,
            profile.meters_per_unit,
            settings.post.tonemap.label()
        );
    }
    if settings.camera.dof.enabled {
        let (_, focus_label) =
            photo::cinematic::auto_focus_distance(&scene, &camera, settings.camera.shot);
        eprintln!(
            "DoF f/{:.1} focused on {focus_label}",
            settings.camera.dof.fstop,
        );
    }
    let image = renderer.render(
        &device,
        &queue,
        &scene,
        &settings,
        &camera,
        [settings.width, settings.height],
        settings.supersample,
    )?;
    if let Some(dir) = args.output.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)?;
    }
    photo::save_picture(&image, &args.output)?;
    eprintln!(
        "Wrote {} ({}×{}, {:.0} ms)",
        args.output.display(),
        image.width(),
        image.height(),
        started.elapsed().as_secs_f64() * 1000.0,
    );
    if let Some(path) = &args.save_recipe {
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir)?;
        }
        super::write_json_atomic(path, &settings)?;
        eprintln!("Recipe saved to {}", path.display());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_refuses_recipe_collisions_before_loading() {
        use clap::Parser;
        let dir =
            std::env::temp_dir().join(format!("unrealizer-render-guard-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let cli = crate::Cli::parse_from(["unrealizer", "render", "hero.gltf", "-o", "shot.png"]);
        let Some(crate::Command::Render(mut args)) = cli.command else {
            unreachable!()
        };
        args.input = dir.join("hero.gltf");
        args.output = dir.join("shot.png");
        args.map = Some(dir.join("map.unr"));
        args.logo = Some(dir.join("logo.png"));
        args.recipe = Some(dir.join("recipe.json"));
        super::super::write_json_atomic(args.recipe.as_ref().unwrap(), &PhotoSettings::default())
            .unwrap();
        for name in ["hero.gltf", "map.unr", "logo.png", "old.json"] {
            std::fs::write(dir.join(name), b"original").unwrap();
        }
        for name in [
            "hero.gltf",
            "map.unr",
            "logo.png",
            "old.json",
            "recipe.json",
            "shot.png",
        ] {
            let path = dir.join(name);
            let before = std::fs::read(&path).ok();
            args.save_recipe = Some(path.clone());
            let err = run(&args).unwrap_err().to_string();
            assert!(
                err.contains("refusing to overwrite") || err.contains("two outputs"),
                "{err}"
            );
            assert_eq!(std::fs::read(path).ok(), before);
            assert!(!args.output.exists());
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn recipe_keeps_external_animation_path() {
        let mut settings = PhotoSettings::default();
        settings.pose.animation = Some("Anims/Walk.uasset".into());
        let pose = pose_for_clip(&settings, Some("Walk".into()));
        assert_eq!(pose.animation.as_deref(), Some("Walk"));
        let saved = serde_json::to_vec(&settings).unwrap();
        let reopened: PhotoSettings = serde_json::from_slice(&saved).unwrap();
        assert_eq!(
            reopened.pose.animation.as_deref(),
            Some("Anims/Walk.uasset")
        );
    }

    #[test]
    fn archived_map_requests_external_actors() {
        use unrealizer_core::package::{fixtures::minimal_ue4_5_package, Package};
        let data = minimal_ue4_5_package(-7, 522, 0, "Level", "PersistentLevel");
        let map = LoadedPackage {
            path: "/Game/City.umap".into(),
            package: Package::parse(&data).unwrap(),
            data,
            bulk: None,
            optional: None,
            zen: false,
            legacy_offset_delta: 0,
            slot_materials: vec![],
        };
        let actors = vec!["/Game/__ExternalActors__/City/Tower.uasset".to_string()];
        let mut requested = Vec::new();
        let _ = load_ue45_view(
            &map,
            &actors,
            None,
            "City".into(),
            |path| {
                requested.push(path.to_owned());
                Err(unrealizer_core::ParseError::Unsupported(
                    "missing actor".into(),
                ))
            },
            &mut |_| Vec::new(),
        );
        assert_eq!(requested, actors);
    }
}
