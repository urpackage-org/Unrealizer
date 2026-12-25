// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
use std::path::Path;

use anyhow::Context;
use unrealizer_core::assets::{ue1, ue2, ue3};
use unrealizer_core::export::gltf;
use unrealizer_core::files::write_atomic;
use unrealizer_core::ir::IrCharacter;
use unrealizer_core::package::{EngineGeneration, Package};

/// Export a character (skeletal mesh + skeleton + animation) to glTF 2.0.
pub fn run(package_path: &Path, output: &Path) -> anyhow::Result<()> {
    let bin_path = output.with_extension("bin");
    super::claim_gltf(&mut super::ue45::output_guard(package_path)?, output)?;

    let character = if super::ue45::using_game()
        || package_path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("uasset"))
    {
        read_ue45_character(package_path)?
    } else {
        read_character(package_path)?
    };

    let bin_name = output
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("character.bin");
    let bin_uri = Path::new(bin_name)
        .with_extension("bin")
        .to_string_lossy()
        .into_owned();

    let doc =
        gltf::export_character(&character, &bin_uri).context("failed to build glTF document")?;

    write_atomic(output, doc.json.as_bytes())
        .with_context(|| format!("failed to write {}", output.display()))?;
    write_atomic(&bin_path, &doc.bin)
        .with_context(|| format!("failed to write {}", bin_path.display()))?;

    println!(
        "Exported {}: {} vertices, {} indices, {} bones, {} animation(s)",
        output.display(),
        doc.stats.vertex_count,
        doc.stats.index_count,
        doc.stats.bone_count,
        doc.stats.animation_count
    );
    println!("  buffer: {}", bin_path.display());
    Ok(())
}

fn read_ue45_character(package_path: &Path) -> anyhow::Result<IrCharacter> {
    let loaded = super::ue45::load(package_path)?;
    let mesh = super::ue45::read_skeletal_mesh(&loaded)?;
    let mut character = IrCharacter::new(mesh.name.clone());
    character.skeleton = mesh.skeleton.clone();
    character.mesh = mesh;
    Ok(character)
}

fn read_character(package_path: &Path) -> anyhow::Result<IrCharacter> {
    let (package, raw) = Package::open(package_path)
        .with_context(|| format!("failed to open {}", package_path.display()))?;

    match package.header.generation {
        EngineGeneration::Ue1 => ue1::read_character(&package, &raw),
        EngineGeneration::Ue2 => ue2::read_character(&package, &raw),
        EngineGeneration::Ue3 => ue3::read_character(&package, &raw),
        EngineGeneration::Ue4 | EngineGeneration::Ue5 => return read_ue45_character(package_path),
    }
    .with_context(|| format!("failed to read character from {}", package_path.display()))
    .map_err(|e| super::explain_missing_asset(e, package_path))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn export_refuses_source_alias_before_reading_package() {
        let dir = std::env::temp_dir().join(format!("unrealizer-export-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let source = dir.join("Src.ukx");
        std::fs::write(&source, b"original").unwrap();
        std::fs::create_dir(dir.join("sub")).unwrap();
        for output in [&source, &dir.join("sub/../Src.ukx")] {
            let err = run(&source, output).unwrap_err();
            assert!(err.to_string().contains("refusing to overwrite"));
        }
        assert_eq!(std::fs::read(&source).unwrap(), b"original");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn export_refuses_hard_linked_buffer() {
        let dir =
            std::env::temp_dir().join(format!("unrealizer-export-link-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let source = dir.join("Src.ukx");
        std::fs::write(&source, b"original").unwrap();
        let buffer = dir.join("Hero.bin");
        std::fs::hard_link(&source, &buffer).unwrap();
        let err = run(&source, &dir.join("Hero.gltf")).unwrap_err();
        assert!(err.to_string().contains("refusing to overwrite"));
        for path in [source, buffer] {
            assert_eq!(std::fs::read(path).unwrap(), b"original");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn export_refuses_backing_files_and_duplicate_outputs() {
        let dir =
            std::env::temp_dir().join(format!("unrealizer-export-parts-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let source = dir.join("Hero.uasset");
        for path in [dir.join("Hero.uexp"), dir.join("Game.pak")] {
            std::fs::write(&path, b"original").unwrap();
            assert!(run(&source, &path)
                .unwrap_err()
                .to_string()
                .contains("refusing to overwrite"));
            assert_eq!(std::fs::read(path).unwrap(), b"original");
        }
        let output = dir.join("out.bin");
        assert!(run(&source, &output)
            .unwrap_err()
            .to_string()
            .contains("two outputs"));
        assert!(!output.exists());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
