// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
#![warn(clippy::all)]

//! 3D printing export for Unrealizer.
//!
//! Any asset the converters or the mixer produce (characters, weapons,
//! static meshes, mixed characters) goes through one pipeline:
//!
//! 1. [`pose`]: bake an animation frame (or the rest pose) into triangles
//! 2. scale to real-world millimetres and stand it on the build plate
//! 3. [`repair`]: weld seams, drop doubled faces, orient outward, fill holes
//! 4. [`base`]: optional display base
//! 5. [`solid`]: optional voxel remesh into one watertight, manifold solid
//!    (unions overlapping pieces, can thicken walls)
//! 6. [`cut`]: optional split into pieces or bed-sized parts
//! 7. [`thickness`]: check the finished parts
//! 8. [`write`]: STL, 3MF (colour/texture) or OBJ
//!
//! [`prepare`] runs 2–7 on a [`Model`]; [`export`] runs everything from a
//! file on disk to printable files and returns a [`PrintReport`].

pub mod base;
pub mod bvh;
pub mod color;
pub mod cut;
pub mod earcut;
pub mod model;
pub mod pose;
pub mod repair;
pub mod solid;
pub mod stage;
pub mod thickness;
pub mod write;

use std::path::{Path, PathBuf};

use glam::Vec3;
use serde::Serialize;
use unrealizer_core::files::OutputGuard;

pub use base::{BaseOptions, BaseShape};
pub use color::ColorMode;
pub use model::{Material, Mesh, Model};
pub use pose::{list_animations, AnimationInfo, Pose};
pub use repair::MeshStats;
pub use solid::SolidOptions;
pub use stage::Source;
pub use thickness::ThicknessReport;
pub use write::Format;

/// How big the print should be.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub enum Size {
    /// Total height (Z) in millimetres, base excluded.
    HeightMm(f32),
    /// Longest side in millimetres.
    LongestMm(f32),
    /// Multiply the model's real size by this factor,
    /// e.g. 0.1 for 1:10.
    Factor(f32),
}

/// When to remesh into one solid.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum SolidMode {
    /// For open or paper-thin surfaces, or when thickening is requested.
    Auto,
    Always,
    Never,
}

/// How to split into parts.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub enum Split {
    None,
    /// One part per separate piece.
    Pieces,
    /// Cut so every part fits this build volume (x, y, z in mm).
    FitBed([f32; 3]),
    /// Explicit cuts: (axis 0/1/2, position in mm from the model's bottom /
    /// left / front).
    Planes(Vec<(usize, f32)>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct PrintOptions {
    pub size: Size,
    pub solid: SolidMode,
    pub solid_options: SolidOptions,
    /// Thinnest wall the printer can make (0.8 mm suits FDM, 0.4 resin).
    pub min_wall_mm: f32,
    pub base: Option<BaseOptions>,
    pub split: Split,
    pub color: ColorMode,
}

impl Default for PrintOptions {
    fn default() -> Self {
        PrintOptions {
            size: Size::HeightMm(100.0),
            solid: SolidMode::Auto,
            solid_options: SolidOptions::default(),
            min_wall_mm: 0.8,
            base: None,
            split: Split::None,
            color: ColorMode::Texture,
        }
    }
}

/// One printable part.
#[derive(Debug, Clone, PartialEq)]
pub struct Part {
    pub name: String,
    pub mesh: Mesh,
}

/// Everything ready to write.
#[derive(Debug, Clone, PartialEq)]
pub struct PrintJob {
    pub name: String,
    pub parts: Vec<Part>,
    pub materials: Vec<Material>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PartInfo {
    pub name: String,
    pub size_mm: [f32; 3],
    pub triangles: usize,
    pub watertight: bool,
    pub volume_cm3: f32,
}

/// What happened, in numbers and plain-language advice.
#[derive(Debug, Clone, Default, Serialize)]
pub struct PrintReport {
    pub name: String,
    pub scale_factor: f32,
    /// As loaded (after welding seams).
    pub before: MeshStats,
    /// After surface repair.
    pub repaired: MeshStats,
    pub holes_filled: usize,
    pub faces_removed: usize,
    pub faces_flipped: usize,
    pub overlapping_pieces: usize,
    pub solidified: bool,
    pub voxel_mm: Option<f32>,
    /// Final mesh (all parts together).
    pub result: MeshStats,
    pub thickness: ThicknessReport,
    pub parts: Vec<PartInfo>,
    pub files: Vec<PathBuf>,
    pub warnings: Vec<String>,
    pub tips: Vec<String>,
}

/// Material index of the cut-face colour appended by [`prepare`].
fn push_material(materials: &mut Vec<Material>, m: Material) -> u32 {
    materials.push(m);
    (materials.len() - 1) as u32
}

/// Run the print pipeline on a posed model.
pub fn prepare(mut model: Model, opts: &PrintOptions) -> anyhow::Result<(PrintJob, PrintReport)> {
    let mut report = PrintReport {
        name: model.name.clone(),
        ..Default::default()
    };
    let mesh = &mut model.mesh;

    if opts.solid == SolidMode::Never && opts.solid_options.thicken_mm > 0.0 {
        anyhow::bail!("--thicken requires solid remeshing, remove --solid never");
    }
    // --- scale and place ------------------------------------------------
    let (lo, hi) = mesh
        .bounds()
        .ok_or_else(|| anyhow::anyhow!("the model has no triangles"))?;
    let ext = hi - lo;
    let factor = match opts.size {
        // Rounding noise can leave a flat model a hair of height.
        Size::HeightMm(_) if ext.z <= ext.max_element() * 1e-6 => {
            anyhow::bail!("the model has no height, size it by its longest side with --longest")
        }
        Size::HeightMm(h) => h / ext.z,
        Size::LongestMm(l) => l / ext.max_element().max(1e-6),
        // Loaded as metres×1000 from glTF.
        Size::Factor(f) => f,
    };
    if !factor.is_finite() || factor <= 0.0 {
        anyhow::bail!("invalid size: the model is flat or the size is not positive");
    }
    let centre = Vec3::new((lo.x + hi.x) * 0.5, (lo.y + hi.y) * 0.5, lo.z);
    mesh.transform(|p| (p - centre) * factor);
    report.scale_factor = factor;

    // --- surface repair -------------------------------------------------
    let diag = (ext * factor).length();
    repair::weld(mesh, (diag * 1e-6).max(1e-4));
    report.before = repair::analyze(mesh);
    report.faces_removed = repair::remove_degenerate(mesh);
    if mesh.triangles.is_empty() {
        anyhow::bail!("no triangles remain after surface repair");
    }
    report.faces_flipped = repair::orient(mesh);
    report.holes_filled = repair::fill_holes(mesh);
    if report.holes_filled > 0 {
        // The holes are closed now, but this was never a hollow model.
        repair::orient_pieces(mesh, false);
    }
    report.repaired = repair::analyze(mesh);
    report.overlapping_pieces = repair::intersecting_pieces(mesh);

    // --- base -------------------------------------------------------------
    if let Some(b) = &opts.base {
        let mut base = base::add_base(mesh, b);
        let mat = push_material(
            &mut model.materials,
            Material::solid("Base", [0.18, 0.18, 0.2, 1.0]),
        );
        base.material.iter_mut().for_each(|m| *m = mat);
        model.mesh.append(&base, 0);
    }
    let mesh = &mut model.mesh;

    // --- solid remesh -----------------------------------------------------
    let no_thickness = 2.0 * report.repaired.volume_mm3.abs() < 0.01 * report.repaired.area_mm2;
    if no_thickness && opts.solid == SolidMode::Never {
        report.warnings.push("The surface encloses practically no volume. There is nothing with thickness to print. Use solid mode.".into());
    }
    let solidify = match opts.solid {
        SolidMode::Always => true,
        SolidMode::Never => false,
        SolidMode::Auto => {
            no_thickness || !report.repaired.watertight || opts.solid_options.thicken_mm > 0.0
        }
    };
    if solidify {
        let v = solid::voxel_size(mesh, &opts.solid_options);
        *mesh = solid::solidify(mesh, &model.materials, &opts.solid_options);
        report.solidified = true;
        report.voxel_mm = Some(v);
        // Put it back on the plate (thickening grows downwards too).
        let Some((lo, _)) = mesh.bounds() else {
            anyhow::bail!("no triangles remain after solid remeshing");
        };
        mesh.transform(|p| p - Vec3::Z * lo.z);
    }
    let mesh = &model.mesh;
    report.result = repair::analyze(mesh);

    // --- split ------------------------------------------------------------
    let cut_mat = push_material(
        &mut model.materials,
        Material::solid("Cut face", [0.63, 0.63, 0.63, 1.0]),
    );
    let mut capped = true;
    let meshes: Vec<Mesh> = match &opts.split {
        Split::None => vec![model.mesh.clone()],
        Split::Pieces => cut::split_pieces(&model.mesh),
        Split::FitBed(bed) => {
            let (parts, ok) = cut::split_to_fit(&model.mesh, Vec3::from(*bed), cut_mat);
            capped = ok;
            parts
        }
        Split::Planes(planes) => {
            let (lo, _) = model.mesh.bounds().unwrap_or((Vec3::ZERO, Vec3::ZERO));
            let mut parts = vec![model.mesh.clone()];
            let mut sorted = planes.clone();
            sorted.sort_by(|a, b| {
                (a.0, a.1)
                    .partial_cmp(&(b.0, b.1))
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
            for (axis, at) in sorted {
                let axis = axis.min(2);
                let world = lo[axis] + at;
                let mut next = Vec::new();
                for p in parts {
                    let (plo, phi) = p.bounds().unwrap_or((Vec3::ZERO, Vec3::ZERO));
                    if world <= plo[axis] || world >= phi[axis] {
                        next.push(p);
                        continue;
                    }
                    let (a, b, ok) = cut::cut(&p, axis, world, cut_mat);
                    capped &= ok;
                    next.extend([a, b].into_iter().filter(|m| !m.triangles.is_empty()));
                }
                parts = next;
            }
            parts
        }
    };
    if !capped {
        report.warnings.push(
            "some cut outlines were open (the mesh was not watertight there) and could not be capped; use --solid always before cutting".into(),
        );
    }
    let parts = layout(meshes, &model.name);

    if parts.is_empty() {
        anyhow::bail!("no printable parts remain");
    }
    let mut area = 0.0;
    let mut offset = 0;
    report.thickness.min_wall_mm = opts.min_wall_mm;
    for p in &parts {
        let s = repair::analyze(&p.mesh);
        let wall = thickness::check(&p.mesh, opts.min_wall_mm);
        let total = &mut report.thickness;
        if wall.thinnest_mm > 0.0
            && (total.thinnest_mm == 0.0 || wall.thinnest_mm < total.thinnest_mm)
        {
            total.thinnest_mm = wall.thinnest_mm;
        }
        total
            .thin_triangles
            .extend(wall.thin_triangles.into_iter().map(|t| t + offset));
        offset += s.triangles as u32;
        if parts.len() == 1 {
            total.thin_area_percent = wall.thin_area_percent;
        } else {
            total.thin_area_percent += wall.thin_area_percent * s.area_mm2;
            area += s.area_mm2;
        }
        report.parts.push(PartInfo {
            name: p.name.clone(),
            size_mm: s.size_mm,
            triangles: s.triangles,
            watertight: s.watertight,
            volume_cm3: s.volume_mm3 / 1000.0,
        });
    }
    if area > 0.0 {
        report.thickness.thin_area_percent /= area;
    }
    if let Split::FitBed(bed) = opts.split {
        let oversized = report
            .parts
            .iter()
            .filter(|p| Vec3::from(p.size_mm).cmpgt(Vec3::from(bed)).any())
            .count();
        if oversized > 0 {
            report.warnings.push(format!("{oversized} part(s) still exceed the printer bed. Print smaller or cut them again."));
        }
    }
    advise(&mut report, opts);
    Ok((
        PrintJob {
            name: model.name.clone(),
            parts,
            materials: model.materials,
        },
        report,
    ))
}

/// Stand every part on the plate and line them up along X with a gap.
fn layout(meshes: Vec<Mesh>, name: &str) -> Vec<Part> {
    let single = meshes.len() == 1;
    let mut x = 0.0f32;
    let mut parts = Vec::new();
    for (i, mut m) in meshes.into_iter().enumerate() {
        let Some((lo, hi)) = m.bounds() else { continue };
        let shift = if single {
            Vec3::new(0.0, 0.0, -lo.z)
        } else {
            let s = Vec3::new(x - lo.x, -(lo.y + hi.y) * 0.5, -lo.z);
            x += hi.x - lo.x + 5.0;
            s
        };
        m.transform(|p| p + shift);
        parts.push(Part {
            name: if single {
                name.to_string()
            } else {
                format!("{name} part {}", i + 1)
            },
            mesh: m,
        });
    }
    parts
}

fn advise(r: &mut PrintReport, opts: &PrintOptions) {
    let tips = &mut r.tips;
    if r.before.open_edges > 0 && r.repaired.open_edges == 0 {
        tips.push(format!(
            "Closed {} hole(s) in the game mesh.",
            r.holes_filled
        ));
    }
    if r.solidified {
        tips.push(format!(
            "Remeshed into one watertight solid ({:.2} mm detail). Overlapping pieces (armour plates, hair, straps) are merged and small gaps sealed.",
            r.voxel_mm.unwrap_or(0.0)
        ));
    } else if r.overlapping_pieces > 0 {
        tips.push(format!(
            "{} pieces overlap each other. Slicers merge them automatically; use solid mode if your tool complains.",
            r.overlapping_pieces
        ));
    }
    if !r.result.watertight {
        r.warnings.push(format!(
            "The result is not fully watertight ({} open edges, {} non-manifold edges). Use solid mode to fix it.",
            r.result.open_edges, r.result.non_manifold_edges
        ));
    }
    if !r.thickness.ok() {
        let mut msg = format!(
            "{:.1}% of the surface is thinner than {:.1} mm (thinnest {:.2} mm) and may break or not print.",
            r.thickness.thin_area_percent, r.thickness.min_wall_mm, r.thickness.thinnest_mm
        );
        if !r.solidified || opts.solid_options.thicken_mm == 0.0 {
            msg.push_str(" Print it larger, or thicken walls (solid mode with thicken).");
        }
        r.warnings.push(msg);
    }
    if r.parts.len() > 1 {
        tips.push(format!(
            "Split into {} parts laid out side by side; glue them after printing.",
            r.parts.len()
        ));
    }
    tips.push("Characters with outstretched arms or weapons usually need supports.".into());
}

/// Everything from an input file: stage → pose → prepare → write.
pub fn export(
    source: &Source,
    pose: &Pose,
    opts: &PrintOptions,
    output: &Path,
) -> anyhow::Result<PrintReport> {
    with_work_dir(|work| {
        let gltf = stage::to_gltf(source, work)?;
        let model = pose::load_posed(&gltf, pose)?;
        let (job, mut report) = prepare(model, opts)?;
        let mut guard = OutputGuard::new(std::iter::once(&source.path).chain(&source.skins));
        report.files = write::write_guarded(&job, output, opts.color, &mut guard)?;
        Ok(report)
    })
}

fn with_work_dir<T>(run: impl FnOnce(&Path) -> anyhow::Result<T>) -> anyhow::Result<T> {
    let work = work_dir()?;
    let result = run(&work);
    let _ = std::fs::remove_dir_all(&work);
    result
}

/// A fresh scratch folder for converted inputs.
pub fn work_dir() -> anyhow::Result<PathBuf> {
    use std::sync::atomic::{AtomicU32, Ordering};
    static N: AtomicU32 = AtomicU32::new(0);
    fresh_dir(&std::env::temp_dir(), || N.fetch_add(1, Ordering::Relaxed))
}

fn fresh_dir(parent: &Path, mut next: impl FnMut() -> u32) -> anyhow::Result<PathBuf> {
    loop {
        let dir = parent.join(format!(
            "unrealizer-print-{}-{}",
            std::process::id(),
            next()
        ));
        match std::fs::create_dir(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repair::tests::split_cube;

    fn model_with_hole() -> Model {
        let mut mesh = split_cube(true);
        mesh.transform(|p| p * Vec3::new(1.0, 1.0, 2.0));
        Model {
            name: "Box".into(),
            mesh,
            materials: vec![Material::solid("m", [1.0, 0.5, 0.0, 1.0])],
        }
    }

    #[test]
    fn scratch_directory_skips_existing_names() {
        let root = work_dir().unwrap();
        let old = fresh_dir(&root, || 0).unwrap();
        let mut ids = 0..;
        let new = fresh_dir(&root, || ids.next().unwrap()).unwrap();
        assert_ne!(old, new);
        assert!(old.is_dir());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn failed_staging_removes_scratch_directory() {
        let mut scratch = PathBuf::new();
        let result = with_work_dir(|dir| {
            scratch = dir.to_owned();
            std::fs::write(dir.join("partial.bin"), b"partial")?;
            stage::to_gltf(
                &Source {
                    path: dir.join("missing.json"),
                    ..Default::default()
                },
                dir,
            )
        });
        assert!(result.is_err());
        assert!(!scratch.as_os_str().is_empty() && !scratch.exists());
    }

    #[test]
    fn flat_height_suggests_longest_side() {
        let mut model = model_with_hole();
        model.mesh = model.mesh.retain(|t| t == 0);
        model.mesh.transform(|p| p.with_z(0.0));
        let err = prepare(model, &PrintOptions::default())
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("no height") && err.contains("--longest"),
            "{err}"
        );
    }

    #[test]
    fn empty_repair_fails_even_with_a_base() {
        let mut model = model_with_hole();
        model.mesh = model.mesh.retain(|t| t == 0);
        let [a, b, c] = model.mesh.triangles[0];
        model.mesh.triangles.push([a, c, b]);
        let opts = PrintOptions {
            size: Size::Factor(1.0),
            base: Some(BaseOptions::default()),
            ..Default::default()
        };
        assert!(prepare(model, &opts)
            .unwrap_err()
            .to_string()
            .contains("surface repair"));
    }

    #[test]
    fn paper_thin_surface_needs_solid_mode() {
        let mut model = model_with_hole();
        model.mesh = model.mesh.retain(|t| t == 0);
        let mut opts = PrintOptions {
            size: Size::LongestMm(3.0),
            ..Default::default()
        };
        assert!(prepare(model.clone(), &opts).unwrap().1.solidified);
        opts.solid = SolidMode::Never;
        let (_, r) = prepare(model, &opts).unwrap();
        assert!(r
            .warnings
            .iter()
            .any(|w| w.contains("nothing with thickness")));
    }

    #[test]
    fn fit_warns_when_parts_still_exceed_the_bed() {
        let opts = PrintOptions {
            split: Split::FitBed([200.0, 200.0, 1.0]),
            ..Default::default()
        };
        let (_, r) = prepare(model_with_hole(), &opts).unwrap();
        assert!(r.parts.iter().any(|p| p.size_mm[2] > 1.0));
        assert!(r
            .warnings
            .iter()
            .any(|w| w.contains("exceed the printer bed")));
    }

    #[test]
    fn thickness_includes_cut_walls() {
        let opts = PrintOptions {
            split: Split::Planes(vec![(2, 0.5)]),
            ..Default::default()
        };
        let (_, r) = prepare(model_with_hole(), &opts).unwrap();
        assert!((r.thickness.thinnest_mm - 0.5).abs() < 1e-5);
        assert!(!r.thickness.thin_triangles.is_empty());
    }

    #[test]
    fn thickening_requires_remeshing() {
        let opts = PrintOptions {
            solid: SolidMode::Never,
            solid_options: SolidOptions {
                thicken_mm: 1.0,
                ..Default::default()
            },
            ..Default::default()
        };
        assert!(prepare(model_with_hole(), &opts)
            .unwrap_err()
            .to_string()
            .contains("--thicken"));
    }

    #[test]
    fn pipeline_scales_repairs_and_bases() {
        let opts = PrintOptions {
            size: Size::HeightMm(50.0),
            base: Some(BaseOptions::default()),
            solid: SolidMode::Never,
            ..Default::default()
        };
        let (job, r) = prepare(model_with_hole(), &opts).unwrap();
        assert_eq!(r.holes_filled, 1);
        assert!(r.repaired.watertight);
        assert!(!r.solidified);
        assert_eq!(job.parts.len(), 1);
        let (lo, hi) = job.parts[0].mesh.bounds().unwrap();
        assert!(lo.z.abs() < 1e-4);
        assert!((hi.z - (50.0 + 3.0 - base::EMBED_MM)).abs() < 1e-3, "{hi}");
    }

    #[test]
    fn report_and_source_are_protected() {
        let dir = work_dir().unwrap();
        let (job, _) = prepare(model_with_hole(), &PrintOptions::default()).unwrap();
        let input = dir.join("recipe.stl");
        std::fs::write(&input, b"source").unwrap();
        let write = |out: &Path, report: &Path| {
            let mut guard = OutputGuard::new([&input]);
            guard.export(report)?;
            write::write_guarded(&job, out, ColorMode::None, &mut guard)
        };
        let report = dir.join("r.json");
        assert!(write(&input, &report).is_err());
        assert!(write(&dir.join("box.stl"), &input).is_err());
        assert!(write(&dir.join("box.stl"), &dir.join("box.stl")).is_err());
        assert_eq!(std::fs::read(&input).unwrap(), b"source");
        assert!(!dir.join("box.stl").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn multipart_stl_checks_all_names_first() {
        let dir = work_dir().unwrap();
        let opts = PrintOptions {
            split: Split::Planes(vec![(2, 50.0)]),
            ..Default::default()
        };
        let (job, _) = prepare(model_with_hole(), &opts).unwrap();
        let second = dir.join("kit_02_Box_part_2.stl");
        std::fs::write(&second, b"source").unwrap();
        let kit = dir.join("kit.stl");
        let mut guard = OutputGuard::new([&second]);
        assert!(write::write_guarded(&job, &kit, ColorMode::None, &mut guard).is_err());
        assert_eq!(std::fs::read(&second).unwrap(), b"source");
        assert!(!dir.join("kit_01_Box_part_1.stl").exists());
        // Running again replaces the parts.
        write::write(&job, &kit, ColorMode::None).unwrap();
        write::write(&job, &kit, ColorMode::None).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn empty_stl_job_is_an_error() {
        let dir = work_dir().unwrap();
        let (mut job, _) = prepare(model_with_hole(), &PrintOptions::default()).unwrap();
        job.parts.clear();
        assert!(write::write(&job, &dir.join("empty.stl"), ColorMode::None).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn failed_obj_write_keeps_previous_obj() {
        let dir = work_dir().unwrap();
        let (job, _) = prepare(model_with_hole(), &PrintOptions::default()).unwrap();
        let obj = dir.join("figure.obj");
        std::fs::write(&obj, b"previous").unwrap();
        std::fs::create_dir(dir.join("figure.mtl")).unwrap();
        std::fs::create_dir(dir.join("figure_print.mtl")).unwrap();
        assert!(write::write(&job, &obj, ColorMode::Palette(2)).is_err());
        assert_eq!(std::fs::read(&obj).unwrap(), b"previous");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn obj_preserves_unowned_sidecars() {
        let dir = work_dir().unwrap();
        let (mut job, _) = prepare(model_with_hole(), &PrintOptions::default()).unwrap();
        job.materials[0].texture = Some(std::sync::Arc::new(model::Image {
            width: 1,
            height: 1,
            rgba: vec![255; 4],
        }));
        let obj = dir.join("figure.obj");
        let textures = dir.join("figure_textures");
        std::fs::create_dir(&textures).unwrap();
        std::fs::write(textures.join("mat_0.png"), b"mine").unwrap();
        let mtllib = |name: &str| {
            std::fs::read_to_string(&obj)
                .unwrap()
                .contains(&format!("mtllib {name}\n"))
        };
        for _ in 0..2 {
            write::write(&job, &obj, ColorMode::Texture).unwrap();
            assert!(mtllib("figure_print.mtl"));
            let mtl = std::fs::read_to_string(dir.join("figure_print.mtl")).unwrap();
            assert!(mtl.contains("map_Kd figure_print_textures/mat_0.png"));
        }
        assert_eq!(std::fs::read(textures.join("mat_0.png")).unwrap(), b"mine");
        // With no files in the way, the export keeps the OBJ's name, twice.
        std::fs::remove_dir_all(&textures).unwrap();
        for _ in 0..2 {
            write::write(&job, &obj, ColorMode::Texture).unwrap();
            assert!(mtllib("figure.mtl"));
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn writes_all_formats() {
        let dir = work_dir().unwrap();
        let opts = PrintOptions {
            size: Size::HeightMm(40.0),
            split: Split::FitBed([100.0, 100.0, 25.0]),
            solid: SolidMode::Never,
            ..Default::default()
        };
        let (job, r) = prepare(model_with_hole(), &opts).unwrap();
        assert_eq!(r.parts.len(), 2);
        assert!(r.parts.iter().all(|p| p.watertight), "{:?}", r.parts);
        for (ext, color) in [
            ("3mf", ColorMode::Texture),
            ("3mf", ColorMode::Palette(2)),
            ("stl", ColorMode::None),
            ("obj", ColorMode::Texture),
        ] {
            let files = write::write(&job, &dir.join(format!("out.{ext}")), color).unwrap();
            assert!(!files.is_empty());
            for f in files {
                assert!(std::fs::metadata(&f).unwrap().len() > 0);
            }
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn textured_3mf_has_texture_group() {
        let mut m = model_with_hole();
        m.materials[0].texture = Some(std::sync::Arc::new(model::Image {
            width: 2,
            height: 2,
            rgba: vec![
                255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255,
            ],
        }));
        m.mesh.uvs = vec![[[0.1, 0.1], [0.9, 0.1], [0.9, 0.9]]; m.mesh.triangles.len()];
        let opts = PrintOptions {
            solid: SolidMode::Never,
            ..Default::default()
        };
        let (job, _) = prepare(m, &opts).unwrap();
        let dir = work_dir().unwrap();
        let out = std::env::var_os("UNREALIZER_KEEP_3MF")
            .map(PathBuf::from)
            .unwrap_or_else(|| dir.join("tex.3mf"));
        write::write(&job, &out, ColorMode::Texture).unwrap();
        let bytes = std::fs::read(&out).unwrap();
        let name = b"3D/Textures/tex0.png";
        assert!(bytes.windows(name.len()).any(|w| w == name));
        let _ = std::fs::remove_dir_all(dir);
    }
}
