// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
use std::path::Path;
#[cfg(test)]
use std::path::PathBuf;

use anyhow::Context;
use unrealizer_core::assets::ue1;
use unrealizer_core::export::gltf;
use unrealizer_core::files::write_atomic;
use unrealizer_core::ir::IrCharacter;

/// Derive the sibling `*_a.3d` (or `*a.3d`, `ANIVnn.3d`) animation file from a
/// `*_d.3d` / `*d.3d` / `DATAnn.3d` data path.
#[cfg(test)]
fn animation_path(data_path: &Path) -> Option<PathBuf> {
    ue1::loose_model::animation_path(data_path)
}

/// Export a UE1 vertex mesh (`*_d.3d` + `*_a.3d`, `DATAnn.3d` + `ANIVnn.3d`, or
/// the `.mac` import script naming them) to glTF 2.0.
pub fn run(data_path: &Path, output: &Path) -> anyhow::Result<()> {
    let model = ue1::load_loose_model(data_path)
        .with_context(|| format!("failed to read vertex mesh from {}", data_path.display()))?;
    let mut guard = unrealizer_core::files::OutputGuard::new([data_path, &model.data_path]);
    for path in model.anim_path.iter().chain(&model.script) {
        guard.protect(path);
    }
    super::claim_gltf(&mut guard, output)?;
    let mesh = model.mesh;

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

    write_atomic(output, doc.json.as_bytes())
        .with_context(|| format!("failed to write {}", output.display()))?;
    let bin_path = output.with_extension("bin");
    write_atomic(&bin_path, &doc.bin)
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
    fn mesh3d_protects_pair_and_buffer() {
        let dir = std::env::temp_dir().join(format!("unrealizer-3d-pair-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let d = dir.join("Hero_d.3d");
        let a = dir.join("Hero_a.3d");
        let mut data = vec![0u8; 48];
        data[0] = 1;
        data[2] = 3;
        data.extend_from_slice(&[0, 0, 1, 0, 2, 0, 0, 0, 0, 0, 255, 0, 0, 255, 0, 0]);
        let anim = [1, 0, 12, 0, 8, 0, 0, 0, 0, 8, 0, 0, 0, 0, 0x40, 0];
        std::fs::write(&d, &data).unwrap();
        std::fs::write(&a, anim).unwrap();
        for output in [&d, &a, &dir.join("out.bin")] {
            assert_eq!(
                run(&d, output)
                    .unwrap_err()
                    .downcast_ref::<std::io::Error>()
                    .unwrap()
                    .kind(),
                std::io::ErrorKind::AlreadyExists
            );
        }
        assert_eq!(std::fs::read(d).unwrap(), data);
        assert_eq!(std::fs::read(a).unwrap(), anim);
        std::fs::remove_dir_all(dir).unwrap();
    }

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
