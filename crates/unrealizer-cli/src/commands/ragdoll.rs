// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! `ragdoll`: a UT2004 Karma ragdoll (`.ka`) for a `.psk` skeleton, fitted
//! from a source game's own ragdoll (UT2004 / UC2 `.ka`, UE3 PhysicsAsset,
//! Unreal II GemRagdoll).

use std::path::{Path, PathBuf};

use unrealizer_core::ut2004_port::ka;
use unrealizer_core::ut2004_port::port::fit_ragdoll;
use unrealizer_core::ut2004_port::voice::RagdollSource;

#[allow(clippy::too_many_arguments)]
pub fn run(
    source: &Path,
    asset: &str,
    psk: &Path,
    name: &str,
    mesh_scale: f64,
    skeleton: Option<&Path>,
    chains: &[String],
    output: &Path,
    json: bool,
) -> anyhow::Result<()> {
    let src = RagdollSource {
        ka: source.to_path_buf(),
        asset: asset.to_string(),
        chains: chains.to_vec(),
        skeleton: skeleton.map(PathBuf::from),
    };
    let fitted = fit_ragdoll(&src, &std::fs::read(psk)?, mesh_scale, name, None)?;
    // Add to (or replace in) an existing file: one `.ka` can hold a pack.
    let mut assets: Vec<ka::Elem> = match std::fs::read(output) {
        Ok(b) => ka::parse(&String::from_utf8_lossy(&b))
            .into_iter()
            .find(|e| e.tag == "KARMA")
            .map(|k| k.children)
            .unwrap_or_default(),
        Err(_) => Vec::new(),
    };
    assets.retain(|a| !a.attr("id").is_some_and(|i| i.eq_ignore_ascii_case(name)));
    assets.push(fitted.asset);
    if let Some(dir) = output.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(output, ka::write_file(&assets))?;
    if json {
        println!(
            "{}",
            serde_json::json!({"output": output, "name": name, "parts": fitted.parts, "notes": fitted.notes})
        );
    } else {
        for n in &fitted.notes {
            println!("{n}");
        }
        println!("{name}: {} parts -> {}", fitted.parts, output.display());
    }
    Ok(())
}
