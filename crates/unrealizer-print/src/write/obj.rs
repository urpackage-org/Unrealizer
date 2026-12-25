// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Wavefront OBJ + MTL (+ PNG textures). Millimetres, Z up, as slicers
//! expect.

use std::fmt::Write as _;
use std::io::Cursor;
use std::path::{Path, PathBuf};

use unrealizer_core::files::OutputGuard;

use crate::color::{palette, ColorMode};
use crate::PrintJob;

use super::{file_stem, save};

/// First line of our `.mtl`: only files with it are replaced.
const HEADER: &str = "# Unrealizer 3D print export";

/// Name for the `.mtl` and the texture folder: the OBJ's own, unless files
/// under that name are not from an earlier export.
fn sidecar_stem(path: &Path, textures: &[String]) -> anyhow::Result<String> {
    let stem = file_stem(path);
    for name in [stem.clone(), format!("{stem}_print")] {
        let free = match std::fs::read(path.with_file_name(format!("{name}.mtl"))) {
            Ok(old) => old.starts_with(HEADER.as_bytes()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => textures
                .iter()
                .all(|t| !path.with_file_name(format!("{name}_textures/{t}")).exists()),
            Err(_) => false,
        };
        if free {
            return Ok(name);
        }
    }
    anyhow::bail!("refusing to overwrite {stem}_print.mtl and its textures; choose another name")
}

pub fn write(
    job: &PrintJob,
    path: &Path,
    color: ColorMode,
    guard: &mut OutputGuard,
) -> anyhow::Result<Vec<PathBuf>> {
    // Remeshed solids carry baked colours, not UVs: keep 16 shades.
    let use_palette = match color {
        ColorMode::Palette(n) => Some(n),
        ColorMode::Texture if job.parts.iter().any(|p| p.mesh.has_colors()) => Some(16),
        _ => None,
    };
    let textured_materials = job
        .materials
        .iter()
        .enumerate()
        .filter(|(_, m)| m.texture.is_some())
        .map(|(i, _)| format!("mat_{i}.png"));
    let textures: Vec<String> = match (color, use_palette) {
        (ColorMode::Texture, None) => textured_materials.collect(),
        _ => Vec::new(),
    };
    let stem = if color == ColorMode::None {
        file_stem(path)
    } else {
        sidecar_stem(path, &textures)?
    };
    let mtl_name = format!("{stem}.mtl");
    let mut files: Vec<(PathBuf, Vec<u8>)> = Vec::new();
    let mut obj = String::new();
    let mut mtl = format!("{HEADER}\n");
    let _ = writeln!(obj, "# Unrealizer 3D print export (mm, Z up)");
    if color != ColorMode::None {
        let _ = writeln!(obj, "mtllib {mtl_name}");
    }

    // Decide each triangle's material name.
    let mut pal_idx: Vec<Vec<u8>> = Vec::new();
    if let Some(n) = use_palette {
        let mut all = crate::model::Mesh::default();
        for p in &job.parts {
            all.append(&p.mesh, 0);
        }
        let (pal, idx) = palette(&all, &job.materials, n);
        for (k, c) in pal.iter().enumerate() {
            let f = c.map(|v| v as f32 / 255.0);
            let _ = writeln!(
                mtl,
                "newmtl color_{}\nKd {} {} {}\n",
                k + 1,
                f[0],
                f[1],
                f[2]
            );
        }
        let mut off = 0;
        for p in &job.parts {
            pal_idx.push(idx[off..off + p.mesh.triangles.len()].to_vec());
            off += p.mesh.triangles.len();
        }
    } else if color == ColorMode::Texture {
        let tex_dir = format!("{stem}_textures");
        for (i, m) in job.materials.iter().enumerate() {
            let c = m.color;
            let _ = writeln!(mtl, "newmtl mat_{i}\nKd {} {} {}", c[0], c[1], c[2]);
            if let Some(img) = &m.texture {
                let rel = format!("{tex_dir}/mat_{i}.png");
                let mut png = Vec::new();
                image::RgbaImage::from_raw(img.width, img.height, img.rgba.clone())
                    .ok_or_else(|| anyhow::anyhow!("bad texture size for {}", m.name))?
                    .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)?;
                files.push((path.with_file_name(&rel), png));
                let _ = writeln!(mtl, "map_Kd {rel}");
            }
            mtl.push('\n');
        }
    }

    let mut v_base = 1usize;
    let mut vt_base = 1usize;
    for (pi, part) in job.parts.iter().enumerate() {
        let mesh = &part.mesh;
        let _ = writeln!(obj, "o {}", part.name.replace(char::is_whitespace, "_"));
        for p in &mesh.positions {
            let _ = writeln!(obj, "v {} {} {}", p.x, p.y, p.z);
        }
        let textured = color == ColorMode::Texture && use_palette.is_none() && mesh.has_uvs();
        if textured {
            for uv in &mesh.uvs {
                for c in uv {
                    let _ = writeln!(obj, "vt {} {}", c[0], 1.0 - c[1]);
                }
            }
        }
        // Group faces by material to keep `usemtl` switches few.
        let key = |t: usize| -> String {
            if let Some(idx) = pal_idx.get(pi) {
                format!("color_{}", idx[t] as usize + 1)
            } else {
                format!("mat_{}", mesh.material.get(t).copied().unwrap_or(0))
            }
        };
        let mut order: Vec<usize> = (0..mesh.triangles.len()).collect();
        order.sort_by_key(|&t| key(t));
        let mut current = String::new();
        for t in order {
            if color != ColorMode::None {
                let k = key(t);
                if k != current {
                    let _ = writeln!(obj, "usemtl {k}");
                    current = k;
                }
            }
            let tri = mesh.triangles[t];
            if textured {
                let vt = vt_base + t * 3;
                let _ = writeln!(
                    obj,
                    "f {}/{} {}/{} {}/{}",
                    tri[0] as usize + v_base,
                    vt,
                    tri[1] as usize + v_base,
                    vt + 1,
                    tri[2] as usize + v_base,
                    vt + 2
                );
            } else {
                let _ = writeln!(
                    obj,
                    "f {} {} {}",
                    tri[0] as usize + v_base,
                    tri[1] as usize + v_base,
                    tri[2] as usize + v_base
                );
            }
        }
        v_base += mesh.positions.len();
        if textured {
            vt_base += mesh.uvs.len() * 3;
        }
    }
    if color != ColorMode::None {
        files.push((path.with_file_name(&mtl_name), mtl.into_bytes()));
    }
    files.push((path.to_path_buf(), obj.into_bytes()));
    for (file, _) in &files {
        guard.export(file)?;
    }
    // The OBJ goes last, so a failure leaves the old one.
    for (file, bytes) in &files {
        if let Some(dir) = file.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir)?;
        }
        save(file, bytes)?;
    }
    // Report the OBJ first, then its materials, then the textures.
    let mut written: Vec<PathBuf> = files.into_iter().map(|(file, _)| file).collect();
    let tail = if color == ColorMode::None { 1 } else { 2 };
    written.rotate_right(tail);
    written[..tail].reverse();
    Ok(written)
}
