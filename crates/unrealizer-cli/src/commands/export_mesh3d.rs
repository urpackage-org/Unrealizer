// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
use std::path::{Path, PathBuf};

use anyhow::Context;
use unrealizer_core::assets::ue1;
use unrealizer_core::export::gltf;
use unrealizer_core::ir::IrCharacter;

/// Derive the sibling `*_a.3d` (or `*a.3d`) animation file from a `*_d.3d` / `*d.3d`
/// data path, handling mixed casing and `*_d.3d_nested/` sibling directories.
fn animation_path(data_path: &Path) -> Option<PathBuf> {
    let stem = data_path.file_stem()?.to_str()?;
    let mut candidate_stems = Vec::new();
    let mut has_underscore_d = None;
    if stem.len() > 2 && stem.as_bytes()[stem.len() - 2..].eq_ignore_ascii_case(b"_d") {
        let base = &stem[..stem.len() - 2];
        has_underscore_d = Some(base);
        candidate_stems.push(format!("{base}_a"));
    } else if stem.len() > 1 && stem.as_bytes()[stem.len() - 1].eq_ignore_ascii_case(&b'd') {
        let base = &stem[..stem.len() - 1];
        candidate_stems.push(format!("{base}a"));
    } else {
        return None;
    }

    let find_in_dir = |dir: &Path, target_stem: &str| -> Option<PathBuf> {
        let entries = std::fs::read_dir(dir).ok()?;
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_file()
                && p.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("3d"))
                && p.file_stem()
                    .and_then(|s| s.to_str())
                    .is_some_and(|s| s.eq_ignore_ascii_case(target_stem))
            {
                return Some(p);
            }
        }
        None
    };

    if let Some(dir) = data_path.parent() {
        let search_dir = if dir.as_os_str().is_empty() {
            Path::new(".")
        } else {
            dir
        };
        for cand_stem in &candidate_stems {
            if let Some(found) = find_in_dir(search_dir, cand_stem) {
                return Some(found);
            }
        }
        // Check `<stem>_d.3d_nested/` -> sibling `<stem>_a.3d_nested/`
        if let Some(dir_name) = search_dir.file_name().and_then(|n| n.to_str()) {
            if let (Some(grandparent), Some(lower)) =
                (search_dir.parent(), Some(dir_name.to_ascii_lowercase()))
            {
                if lower.ends_with("_d.3d_nested") {
                    let prefix_len = dir_name.len() - "_d.3d_nested".len();
                    let target_dir = format!("{}_a.3d_nested", &dir_name[..prefix_len]);
                    if let Ok(entries) = std::fs::read_dir(grandparent) {
                        for entry in entries.flatten() {
                            let ep = entry.path();
                            if ep.is_dir()
                                && ep
                                    .file_name()
                                    .and_then(|n| n.to_str())
                                    .is_some_and(|n| n.eq_ignore_ascii_case(&target_dir))
                            {
                                for cand_stem in &candidate_stems {
                                    if let Some(found) = find_in_dir(&ep, cand_stem) {
                                        return Some(found);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    has_underscore_d.map(|base| data_path.with_file_name(format!("{base}_a.3d")))
}

/// Export a UE1 vertex mesh (`*_d.3d` + `*_a.3d`) to glTF 2.0.
pub fn run(data_path: &Path, output: &Path) -> anyhow::Result<()> {
    let data = std::fs::read(data_path)
        .with_context(|| format!("failed to read {}", data_path.display()))?;
    let anim_path = animation_path(data_path).ok_or_else(|| {
        anyhow::anyhow!("expected a *_d.3d data file, got {}", data_path.display())
    })?;
    let anim = std::fs::read(&anim_path)
        .with_context(|| format!("failed to read {}", anim_path.display()))?;

    let mesh = ue1::read_vertex_mesh(&data, &anim)
        .with_context(|| format!("failed to read vertex mesh from {}", data_path.display()))?;

    let mut character = IrCharacter::new(mesh.name.clone());
    character.skeleton = mesh.skeleton.clone();
    character.mesh = mesh;
    character.sync_mesh_skeleton();

    let bin_uri = output
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("vertex_mesh.bin");
    let bin_uri = Path::new(bin_uri)
        .with_extension("bin")
        .to_string_lossy()
        .into_owned();

    let doc =
        gltf::export_character(&character, &bin_uri).context("failed to build glTF document")?;

    std::fs::write(output, &doc.json)
        .with_context(|| format!("failed to write {}", output.display()))?;
    let bin_path = output.with_extension("bin");
    std::fs::write(&bin_path, &doc.bin)
        .with_context(|| format!("failed to write {}", bin_path.display()))?;

    println!(
        "Exported {}: {} vertices, {} indices, {} morph target(s)",
        output.display(),
        doc.stats.vertex_count,
        doc.stats.index_count,
        character.mesh.morph_targets.len()
    );
    println!("  buffer: {}", bin_path.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_3d_animation_siblings_case_and_nested() {
        let base =
            std::env::temp_dir().join(format!("unrealizer-mesh3d-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();

        // Mixed-case `_D.3D` / `_A.3D`
        let d_upper = base.join("B1EXP_D.3D");
        let a_upper = base.join("B1EXP_A.3D");
        std::fs::write(&d_upper, b"").unwrap();
        std::fs::write(&a_upper, b"").unwrap();
        assert_eq!(animation_path(&d_upper).as_deref(), Some(a_upper.as_path()));

        // No underscore: `Kralld.3d` -> `Kralla.3d`
        let krall_d = base.join("Kralld.3d");
        let krall_a = base.join("Kralla.3d");
        std::fs::write(&krall_d, b"").unwrap();
        std::fs::write(&krall_a, b"").unwrap();
        assert_eq!(animation_path(&krall_d).as_deref(), Some(krall_a.as_path()));

        // `_d.3d_nested/` -> sibling `_a.3d_nested/`
        let d_dir = base.join("Male1_d.3d_nested");
        let a_dir = base.join("Male1_a.3d_nested");
        std::fs::create_dir_all(&d_dir).unwrap();
        std::fs::create_dir_all(&a_dir).unwrap();
        let nested_d = d_dir.join("Male1_d.3d");
        let nested_a = a_dir.join("Male1_a.3d");
        std::fs::write(&nested_d, b"").unwrap();
        std::fs::write(&nested_a, b"").unwrap();
        assert_eq!(
            animation_path(&nested_d).as_deref(),
            Some(nested_a.as_path())
        );

        let _ = std::fs::remove_dir_all(&base);
    }
}
