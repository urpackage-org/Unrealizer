// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! `unrealizer print`: any character, weapon, mesh, map or mixed character
//! → printable STL / 3MF / OBJ (posed, scaled, repaired, optionally based,
//! solidified and split). The pipeline lives in `unrealizer-print`.

use std::path::{Path, PathBuf};

use anyhow::{bail, Context};
use clap::Args;
use unrealizer_core::files::{write_atomic, OutputGuard};
use unrealizer_print::{
    pose, BaseOptions, BaseShape, ColorMode, Pose, PrintOptions, PrintReport, Size, SolidMode,
    Source, Split,
};

#[derive(Args)]
pub struct PrintArgs {
    /// A package (.ukx/.usx/.u/.upk/.unr/.ut2…), UE1 *_d.3d, mixer recipe .json, or converted .gltf/.glb
    pub input: PathBuf,
    /// Output file: .3mf (colour, recommended), .stl or .obj
    #[arg(short, long)]
    pub output: Option<PathBuf>,
    /// Mesh inside the package (defaults to the first one)
    #[arg(long)]
    pub asset: Option<String>,
    /// Texture packages for skins (found next to the package when omitted)
    #[arg(long, num_args = 1..)]
    pub skins: Vec<PathBuf>,
    /// Map search folders (for map dioramas)
    #[arg(long)]
    pub search: Vec<PathBuf>,

    /// Animation to pose from (name or number); rest pose when omitted
    #[arg(long)]
    pub anim: Option<String>,
    /// Keyframe within the animation (0 = first)
    #[arg(long)]
    pub frame: Option<usize>,
    /// Time in seconds within the animation (instead of --frame)
    #[arg(long)]
    pub time: Option<f32>,
    /// List the animations you can pose from, then stop
    #[arg(long)]
    pub list_anims: bool,

    /// Model height in mm (default 100 mm)
    #[arg(long, conflicts_with_all = ["longest", "scale"])]
    pub height: Option<f32>,
    /// Longest side in mm (good for weapons and maps)
    #[arg(long, conflicts_with = "scale")]
    pub longest: Option<f32>,
    /// Real-world scale like 1:10, or a plain factor
    #[arg(long)]
    pub scale: Option<String>,

    /// Add a display base: round or square
    #[arg(long, value_parser = ["round", "square", "none"])]
    pub base: Option<String>,
    /// Base thickness in mm
    #[arg(long, default_value_t = 3.0)]
    pub base_height: f32,
    /// Base diameter / side in mm (fits the feet when omitted)
    #[arg(long)]
    pub base_size: Option<f32>,

    /// Remesh into one watertight solid: auto (only when needed), always, never
    #[arg(long, default_value = "auto", value_parser = ["auto", "always", "never"])]
    pub solid: String,
    /// Detail of the solid remesh in mm (smaller = finer, slower)
    #[arg(long)]
    pub detail: Option<f32>,
    /// Grow every wall by this many mm (implies solid remesh)
    #[arg(long, default_value_t = 0.0)]
    pub thicken: f32,
    /// Thinnest wall your printer handles in mm (FDM ≈ 0.8, resin ≈ 0.4)
    #[arg(long, default_value_t = 0.8)]
    pub min_wall: f32,

    /// Split into parts: none, pieces (separate parts), fit (cut to --bed)
    #[arg(long, default_value = "none", value_parser = ["none", "pieces", "fit"])]
    pub split: String,
    /// Build volume for --split fit, e.g. 256x256x256 (mm)
    #[arg(long, default_value = "220x220x250")]
    pub bed: String,
    /// Cut plane, e.g. z=60 (mm from the bottom); repeatable
    #[arg(long)]
    pub cut: Vec<String>,

    /// Colour: texture (full colour), palette or palette:N (N filament colours), none
    #[arg(long, default_value = "texture")]
    pub color: String,
    /// Also write the report as JSON here
    #[arg(long)]
    pub report: Option<PathBuf>,
}

fn parse_scale(s: &str) -> anyhow::Result<f32> {
    let number = |t: &str| {
        t.trim().parse::<f32>().with_context(|| {
            format!("--scale {s} is not a scale; use a ratio like 1:10 or a factor like 0.1")
        })
    };
    if let Some((a, b)) = s.split_once(':') {
        let (a, b) = (number(a)?, number(b)?);
        if !a.is_finite() || a <= 0.0 || !b.is_finite() || b <= 0.0 {
            bail!("scale ratio values must be positive");
        }
        return Ok(a / b);
    }
    let factor = number(s)?;
    if !factor.is_finite() || factor <= 0.0 {
        bail!("scale factor must be positive");
    }
    Ok(factor)
}

fn parse_bed(s: &str) -> anyhow::Result<[f32; 3]> {
    let v: Vec<f32> = s
        .split(['x', 'X', ','])
        .map(|p| p.trim().parse::<f32>())
        .collect::<Result<_, _>>()
        .with_context(|| format!("bed must look like 220x220x250, got `{s}`"))?;
    if v.iter().any(|x| !x.is_finite() || *x <= 0.0) {
        bail!("bed dimensions must be positive numbers, got `{s}`");
    }
    match v.as_slice() {
        [x, y, z] => Ok([*x, *y, *z]),
        [s] => Ok([*s; 3]),
        _ => bail!("bed must look like 220x220x250, got `{s}`"),
    }
}

fn parse_cut(s: &str) -> anyhow::Result<(usize, f32)> {
    let (axis, at) = s
        .split_once('=')
        .ok_or_else(|| anyhow::anyhow!("cut must look like z=60, got `{s}`"))?;
    let axis = match axis.trim().to_ascii_lowercase().as_str() {
        "x" => 0,
        "y" => 1,
        "z" => 2,
        other => bail!("cut axis must be x, y or z, got `{other}`"),
    };
    let val: f32 = at.trim().parse()?;
    if !val.is_finite() {
        bail!("cut height must be a finite number, got `{s}`");
    }
    Ok((axis, val))
}

fn parse_color(s: &str) -> anyhow::Result<ColorMode> {
    Ok(match s.to_ascii_lowercase().as_str() {
        "texture" | "full" => ColorMode::Texture,
        "none" | "off" => ColorMode::None,
        "palette" => ColorMode::Palette(4),
        p => match p.strip_prefix("palette:") {
            Some(n) => ColorMode::Palette(n.parse().context("palette:N needs a number")?),
            None => bail!("color must be texture, palette, palette:N or none"),
        },
    })
}

fn check_positive(flag: &str, v: f32) -> anyhow::Result<f32> {
    if !v.is_finite() || v <= 0.0 {
        bail!("{flag} must be a positive number, got {v}");
    }
    Ok(v)
}

fn check_non_negative(flag: &str, v: f32) -> anyhow::Result<f32> {
    if !v.is_finite() || v < 0.0 {
        bail!("{flag} must be a non-negative number, got {v}");
    }
    Ok(v)
}

fn options(a: &PrintArgs) -> anyhow::Result<PrintOptions> {
    if a.time.is_some_and(|t| !t.is_finite()) {
        bail!("--time must be finite");
    }
    let size = match (a.height, a.longest, &a.scale) {
        (Some(h), _, _) => Size::HeightMm(check_positive("--height", h)?),
        (_, Some(l), _) => Size::LongestMm(check_positive("--longest", l)?),
        // glTF metres × 1000 = mm.
        (_, _, Some(s)) => Size::Factor(parse_scale(s)?),
        _ => Size::HeightMm(100.0),
    };
    let detail = a
        .detail
        .map(|d| check_positive("--detail", d))
        .transpose()?;
    let thicken = check_non_negative("--thicken", a.thicken)?;
    if thicken > 0.0 && a.solid == "never" {
        bail!("--thicken requires solid remeshing, remove --solid never");
    }
    let min_wall = check_non_negative("--min-wall", a.min_wall)?;
    let mut split = match a.split.as_str() {
        "pieces" => Split::Pieces,
        "fit" => Split::FitBed(parse_bed(&a.bed)?),
        _ => Split::None,
    };
    if !a.cut.is_empty() {
        if split != Split::None {
            bail!("--cut cannot be combined with --split {}", a.split);
        }
        split = Split::Planes(
            a.cut
                .iter()
                .map(|c| parse_cut(c))
                .collect::<anyhow::Result<_>>()?,
        );
    }
    Ok(PrintOptions {
        size,
        solid: match a.solid.as_str() {
            "always" => SolidMode::Always,
            "never" => SolidMode::Never,
            _ => SolidMode::Auto,
        },
        solid_options: unrealizer_print::SolidOptions {
            voxel_mm: detail,
            thicken_mm: thicken,
            ..Default::default()
        },
        min_wall_mm: min_wall,
        base: match a.base.as_deref() {
            Some("round") | Some("square") => Some(BaseOptions {
                shape: if a.base.as_deref() == Some("square") {
                    BaseShape::Square
                } else {
                    BaseShape::Round
                },
                height_mm: check_positive("--base-height", a.base_height)?,
                size_mm: a
                    .base_size
                    .map(|v| check_positive("--base-size", v))
                    .transpose()?,
                ..Default::default()
            }),
            _ => None,
        },
        split,
        color: parse_color(&a.color)?,
    })
}

pub fn run(a: &PrintArgs, json: bool) -> anyhow::Result<()> {
    let work = unrealizer_print::work_dir()?;
    let result = run_in(a, json, &work);
    let _ = std::fs::remove_dir_all(&work);
    result
}

fn auto_map(a: &PrintArgs, is_map: impl FnOnce(&Path) -> bool) -> bool {
    a.asset.is_none() && is_map(&a.input)
}

fn run_in(a: &PrintArgs, json: bool, work: &Path) -> anyhow::Result<()> {
    // A mistyped flag should not cost a conversion first.
    let opts = options(a)?;
    // Maps go through the map converter; everything else through the
    // print crate's stager.
    let ext = a
        .input
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let is_package = !matches!(ext.as_str(), "gltf" | "glb" | "json" | "3d");
    let quiet = || super::convert::Outputs::quiet(&a.input);
    let gltf = if super::ue45::using_game() && is_package && !a.input.is_file() {
        if a.asset.is_none() && ext == "umap" {
            let dir = work.join("map");
            super::ue45::convert_map_with_search(&a.input, &dir, &a.search, json, quiet()?)
                .context("failed to convert the map")?;
            find_gltf(&dir)?
        } else {
            let dir = work.join("ue45");
            std::fs::create_dir_all(&dir)?;
            super::ue45::export_textured_gltf_with_search(
                &a.input,
                a.asset.as_deref(),
                &[],
                &a.search,
                &dir,
                json,
                quiet()?,
            )?;
            find_gltf(&dir)?
        }
    } else if auto_map(a, super::ue45::is_ue45_umap) {
        let dir = work.join("map");
        super::ue45::convert_map_with_search(&a.input, &dir, &a.search, json, quiet()?)
            .context("failed to convert the map")?;
        find_gltf(&dir)?
    } else if is_package && auto_map(a, |p| super::convert_map::is_map(p).unwrap_or(false)) {
        let dir = work.join("map");
        super::convert_map::run_guarded(&a.input, &dir, quiet()?, &a.search, json)
            .context("failed to convert the map")?;
        find_gltf(&dir)?
    } else {
        unrealizer_print::stage::to_gltf(
            &Source {
                path: a.input.clone(),
                asset: a.asset.clone(),
                export_index: None,
                skins: a.skins.clone(),
            },
            work,
        )
        .map_err(|e| super::explain_missing_asset(e, &a.input))?
    };

    if a.list_anims {
        let anims = pose::list_animations(&gltf)?;
        if json {
            println!("{}", serde_json::to_string_pretty(&anims)?);
        } else if anims.len() == 1 && anims[0].name.is_empty() {
            println!(
                "Vertex animation with {} frames: pick one with --frame N (no --anim).",
                anims[0].frames
            );
        } else if anims.is_empty() {
            println!("No animations: this asset prints in its rest pose.");
        } else {
            println!("{} animation(s) (use --anim NAME --frame N):", anims.len());
            for (i, an) in anims.iter().enumerate() {
                println!(
                    "  {i:>3}  {:<28} {:>4} frames  {:.2} s",
                    an.name, an.frames, an.duration
                );
            }
        }
        return Ok(());
    }

    let output = match &a.output {
        Some(o) => o.clone(),
        None => {
            let stem = a
                .input
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("print");
            PathBuf::from(format!("{stem}-print.3mf"))
        }
    };
    let pose = Pose {
        animation: a.anim.clone(),
        frame: a.frame,
        time: a.time,
    };
    let model = pose::load_posed(&gltf, &pose)?;
    let (job, mut report) = unrealizer_print::prepare(model, &opts)?;
    // Neither the print nor the report may replace a file we read.
    let mut guard = OutputGuard::new(std::iter::once(&a.input).chain(&a.skins));
    if let Some(path) = &a.report {
        guard.export(path)?;
    }
    report.files = unrealizer_print::write::write_guarded(&job, &output, opts.color, &mut guard)?;

    if let Some(path) = &a.report {
        write_atomic(path, serde_json::to_string_pretty(&report)?.as_bytes())
            .with_context(|| format!("failed to write {}", path.display()))?;
    }
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print_report(&report);
    }
    Ok(())
}

fn find_gltf(dir: &Path) -> anyhow::Result<PathBuf> {
    std::fs::read_dir(dir)?
        .flatten()
        .map(|e| e.path())
        .find(|p| p.extension().is_some_and(|e| e == "gltf"))
        .ok_or_else(|| anyhow::anyhow!("map conversion produced no glTF"))
}

fn print_report(r: &PrintReport) {
    println!("unrealizer print: {}", r.name);
    let s = r.result.size_mm;
    println!(
        "  size      {:.1} × {:.1} × {:.1} mm   (scale ×{:.4})",
        s[0], s[1], s[2], r.scale_factor
    );
    println!(
        "  repair    {} open edges → {}, {} hole(s) filled, {} bad face(s) removed, {} flipped",
        r.before.open_edges,
        r.repaired.open_edges,
        r.holes_filled,
        r.faces_removed,
        r.faces_flipped
    );
    if r.solidified {
        println!(
            "  solid     remeshed at {:.2} mm → {} triangles, watertight: {}",
            r.voxel_mm.unwrap_or(0.0),
            r.result.triangles,
            yes(r.result.watertight)
        );
    } else {
        println!(
            "  surface   {} triangles, watertight: {}",
            r.result.triangles,
            yes(r.result.watertight)
        );
    }
    println!("  walls     {}", wall_summary(&r.thickness));
    println!("  volume    {:.1} cm³", r.result.volume_mm3 / 1000.0);
    if r.parts.len() > 1 {
        for p in &r.parts {
            println!(
                "  part      {:<24} {:.0}×{:.0}×{:.0} mm  watertight: {}",
                p.name,
                p.size_mm[0],
                p.size_mm[1],
                p.size_mm[2],
                yes(p.watertight)
            );
        }
    }
    for w in &r.warnings {
        println!("  warning   {w}");
    }
    for t in &r.tips {
        println!("  tip       {t}");
    }
    for f in &r.files {
        println!("  wrote     {}", f.display());
    }
}

fn wall_summary(wall: &unrealizer_print::ThicknessReport) -> String {
    if wall.min_wall_mm == 0.0 {
        "wall check disabled".into()
    } else if wall.thinnest_mm == 0.0 {
        format!(
            "no wall thinner than {:.2} mm (4 times the minimum)",
            4.0 * wall.min_wall_mm
        )
    } else {
        format!(
            "thinnest {:.2} mm, {:.1}% under {:.1} mm",
            wall.thinnest_mm, wall.thin_area_percent, wall.min_wall_mm
        )
    }
}

fn yes(b: bool) -> &'static str {
    if b {
        "yes"
    } else {
        "no"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(flags: &[&str]) -> PrintArgs {
        use clap::Parser;
        #[derive(Parser)]
        struct TestArgs {
            #[command(flatten)]
            args: PrintArgs,
        }
        TestArgs::try_parse_from(
            ["print", "Arena.ut2"]
                .into_iter()
                .chain(flags.iter().copied()),
        )
        .unwrap()
        .args
    }

    #[test]
    fn explicit_asset_disables_map_conversion() {
        assert!(!auto_map(&args(&["--asset", "Crate"]), |_| true));
        assert!(auto_map(&args(&[]), |_| true));
    }

    #[test]
    fn reject_manual_and_automatic_splits() {
        for mode in ["fit", "pieces"] {
            assert!(options(&args(&["--split", mode, "--cut", "z=50"])).is_err());
        }
        assert!(options(&args(&["--cut", "z=50"])).is_ok());
    }

    #[test]
    fn invalid_base_and_pose_flags_fail() {
        for flags in [
            &["--base", "round", "--base-height", "inf"],
            &["--base", "square", "--base-size", "NaN"],
            &["--anim", "Hold", "--time", "NaN"],
        ] {
            assert!(options(&args(flags)).is_err());
        }
    }

    #[test]
    fn unmeasured_walls_show_search_limit() {
        let wall = unrealizer_print::ThicknessReport {
            min_wall_mm: 0.8,
            ..Default::default()
        };
        assert!(wall_summary(&wall).contains("no wall thinner than 3.20 mm"));
    }

    #[test]
    fn print_flag_parsers_reject_zero_negative_and_nan() {
        assert!(parse_bed("0x200x200").is_err());
        assert!(parse_bed("-10x200x200").is_err());
        assert!(parse_bed("NaNx200x200").is_err());
        assert!(parse_scale("0").is_err());
        assert!(parse_scale("1:0").is_err());
        assert!(parse_scale("NaN").is_err());
        assert!(parse_cut("z=NaN").is_err());
        assert!(check_positive("--detail", 0.0).is_err());
        assert!(check_positive("--detail", -1.0).is_err());
        assert!(check_positive("--detail", f32::NAN).is_err());
    }
}
