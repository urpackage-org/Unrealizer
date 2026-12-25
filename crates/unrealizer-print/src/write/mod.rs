// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Printable file writers: STL (geometry), 3MF (geometry + colour/texture,
//! one file for all parts) and OBJ (+ MTL + PNG textures).

mod obj;
mod stl;
mod threemf;
mod zip;

use std::path::{Path, PathBuf};

use anyhow::{bail, Context};
use unrealizer_core::files::{write_atomic, OutputGuard};

use crate::color::ColorMode;
use crate::{Part, PrintJob};

/// Output formats.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Stl,
    ThreeMf,
    Obj,
}

impl Format {
    pub const ALL: [Format; 3] = [Format::ThreeMf, Format::Stl, Format::Obj];

    pub fn from_path(path: &Path) -> Option<Format> {
        match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
            "stl" => Some(Format::Stl),
            "3mf" => Some(Format::ThreeMf),
            "obj" => Some(Format::Obj),
            _ => None,
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Format::Stl => "stl",
            Format::ThreeMf => "3mf",
            Format::Obj => "obj",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Format::ThreeMf => "3MF (colour, all parts in one file)",
            Format::Stl => "STL (any slicer, no colour)",
            Format::Obj => "OBJ + textures",
        }
    }
}

/// Write `job` to `path` (format from the extension). Returns every file
/// written. Multi-part STL output gets one file per part.
pub fn write(job: &PrintJob, path: &Path, color: ColorMode) -> anyhow::Result<Vec<PathBuf>> {
    write_guarded(job, path, color, &mut OutputGuard::default())
}

/// [`write`], refusing any file that `guard` protects. Running again replaces
/// the files of the earlier run.
pub fn write_guarded(
    job: &PrintJob,
    path: &Path,
    color: ColorMode,
    guard: &mut OutputGuard,
) -> anyhow::Result<Vec<PathBuf>> {
    if job.parts.is_empty() {
        bail!("no printable parts to write");
    }
    let Some(format) = Format::from_path(path) else {
        bail!(
            "unknown print format for {}; use .3mf, .stl or .obj",
            path.display()
        );
    };
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)
            .with_context(|| format!("failed to create {}", dir.display()))?;
    }
    let mut written = Vec::new();
    match format {
        Format::Stl => {
            if job.parts.len() == 1 {
                guard.export(path)?;
                save(path, &stl::encode(&job.parts[0].mesh))?;
                written.push(path.to_path_buf());
            } else {
                let stem = file_stem(path);
                for (i, part) in job.parts.iter().enumerate() {
                    let p = path.with_file_name(format!("{stem}_{:02}_{}.stl", i + 1, slug(part)));
                    // Check every name before writing the first part.
                    guard.export(&p)?;
                    written.push(p);
                }
                for (part, p) in job.parts.iter().zip(&written) {
                    save(p, &stl::encode(&part.mesh))?;
                }
            }
        }
        Format::ThreeMf => {
            guard.export(path)?;
            save(path, &threemf::encode(job, color)?)?;
            written.push(path.to_path_buf());
        }
        Format::Obj => {
            written.extend(obj::write(job, path, color, guard)?);
        }
    }
    Ok(written)
}

fn save(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    write_atomic(path, bytes).with_context(|| format!("failed to write {}", path.display()))
}

fn file_stem(path: &Path) -> String {
    path.file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "print".into())
}

fn slug(part: &Part) -> String {
    part.name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect()
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}
