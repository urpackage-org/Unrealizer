// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! `build-map`: turn a map project (brushes, meshes and pieces from any
//! game, player starts, pickups, lights) into an UnrealEd `.t3d` for UT99 or
//! UT2004 plus a glTF scene.

use std::path::Path;

use anyhow::{bail, Context};
use unrealizer_core::mapbuild::pieces::export_gltf;
use unrealizer_core::mapbuild::{t3d, ItemKind, MapProject, PieceCache, TargetGame};

pub fn run(
    project_path: Option<&Path>,
    starter: Option<&str>,
    game: Option<&str>,
    output: &Path,
    json: bool,
) -> anyhow::Result<()> {
    let game = match game.map(str::to_ascii_lowercase).as_deref() {
        None => None,
        Some("ut99" | "ut" | "ue1") => Some(TargetGame::Ut99),
        Some("ut2004" | "ut2k4" | "ue2") => Some(TargetGame::Ut2004),
        Some(other) => bail!(
            "--game {other} is not a map target yet; use ut99 or ut2004 (UT3/UT4/UE5 get the glTF scene)"
        ),
    };
    let mut project = match (project_path, starter) {
        (Some(path), _) => {
            let text = super::read_json_text(
                path,
                "map project",
                "Pass a <Map>.map.json, or start a new map with `--starter DM-X`; to convert an existing map, use `unrealizer convert <Map> --to gltf`.",
            )?;
            let mut p = MapProject::from_json(&text)?;
            // Package paths are relative to the project file.
            let dir = path.parent().unwrap_or(Path::new("."));
            for item in &mut p.items {
                if let ItemKind::Mesh { package, .. } = &mut item.kind {
                    if package.is_relative() {
                        *package = dir.join(&*package);
                    }
                }
            }
            p
        }
        (None, Some(name)) => MapProject::starter(name, game.unwrap_or_default()),
        (None, None) => bail!("give a map project JSON, or --starter <MapName>"),
    };
    if let Some(g) = game {
        project.game = g;
    }
    std::fs::create_dir_all(output)
        .with_context(|| format!("failed to create {}", output.display()))?;

    let safe_name = unrealizer_core::export::gltf::sanitize_file_stem(&project.name, "Map");
    let project_file = output.join(format!("{safe_name}.map.json"));
    if starter.is_some() && project_file.exists() {
        let old = std::fs::read(&project_file)?;
        if old != project.to_json().as_bytes() {
            bail!(
                "{} has changes; build it with `build-map {}`, or choose another output folder",
                project_file.display(),
                project_file.display()
            );
        }
    }
    let mut cache = PieceCache::default();
    let t3d_out = t3d::write(&project, &mut cache);
    let t3d_name = format!("{safe_name}.t3d");
    unrealizer_core::files::write_atomic(&output.join(&t3d_name), t3d_out.text.as_bytes())?;
    if starter.is_some() {
        unrealizer_core::files::write_atomic(&project_file, project.to_json().as_bytes())?;
    }
    let gltf_dir = output.join("gltf");
    // Both writers load the same pieces, so the T3D warnings cover the glTF's.
    let (gltf_path, _) =
        export_gltf(&project, &mut cache, &gltf_dir).context("failed to write the glTF scene")?;
    let warnings = t3d_out.warnings.clone();
    let steps = t3d::how_to_play(&project, &t3d_name);

    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "map": project.name,
                "game": project.game.label(),
                "t3d": output.join(&t3d_name).display().to_string(),
                "gltf": gltf_path.display().to_string(),
                "brushes": t3d_out.brushes,
                "actors": t3d_out.actors,
                "warnings": warnings,
                "next_steps": steps.lines().collect::<Vec<_>>(),
            }))?
        );
    } else {
        println!(
            "unrealizer build-map: {} for {}",
            project.name,
            project.game.label()
        );
        println!(
            "  {}: {} brushes, {} actors",
            t3d_name, t3d_out.brushes, t3d_out.actors
        );
        println!("  glTF scene: {}", gltf_path.display());
        for w in &warnings {
            println!("  ! {w}");
        }
        println!("\nTo play it:\n{steps}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_map_sanitizes_malicious_starter_names() {
        let root =
            std::env::temp_dir().join(format!("unrealizer-build-map-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for (idx, bad) in ["../../pwn", r"C:\pwn", "DM:Test?"].iter().enumerate() {
            let out = root.join(format!("case-{idx}"));
            run(None, Some(bad), Some("ut2004"), &out, true).expect("build-map succeeds");
            let entries: Vec<String> = std::fs::read_dir(&out)
                .unwrap()
                .flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect();
            assert!(entries.iter().any(|n| n.ends_with(".t3d")));
            assert!(entries.iter().any(|n| n.ends_with(".map.json")));
        }
        assert!(!root.join("pwn.t3d").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn starter_keeps_an_edited_project_file() {
        let out = std::env::temp_dir().join(format!("unrealizer-starter-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&out);
        let build = || run(None, Some("DM-Mine"), None, &out, true);
        build().unwrap();
        build().expect("the same starter again is fine");
        let file = out.join("DM-Mine.map.json");
        std::fs::write(&file, "{\"edited\": true}").unwrap();
        assert!(build().is_err());
        assert_eq!(std::fs::read(&file).unwrap(), b"{\"edited\": true}");
        let _ = std::fs::remove_dir_all(&out);
    }
}
