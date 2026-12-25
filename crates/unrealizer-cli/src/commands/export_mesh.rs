// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
use std::path::Path;

use anyhow::Context;
use unrealizer_core::assets::{common::export_class_name, ue1, ue2, ue3};
use unrealizer_core::export::{fbx, gltf};
use unrealizer_core::files::write_atomic;
use unrealizer_core::ir::closure::{CharacterClosure, CharacterSource};
use unrealizer_core::ir::material::IrMaterial;
use unrealizer_core::ir::{IrCharacter, IrSkeletalMesh};
use unrealizer_core::package::{EngineGeneration, Package};

/// Export a standalone mesh to FBX 7.4 or glTF 2.0.
/// Format follows the output extension (`.gltf` / `.fbx`, default FBX).
pub fn run(package_path: &Path, output: &Path, asset: Option<&str>) -> anyhow::Result<()> {
    let ext = output
        .extension()
        .map_or("fbx", |e| e.to_str().unwrap_or(""))
        .to_ascii_lowercase();

    let mut guard = super::ue45::output_guard(package_path)?;
    match ext.as_str() {
        "gltf" => super::claim_gltf(&mut guard, output)?,
        "fbx" => guard.export(output)?,
        _ => anyhow::bail!(
            "unsupported mesh extension .{ext} (use .gltf, .fbx or no extension for FBX)"
        ),
    }

    let (mesh, ue45_pkg) = if super::ue45::using_game() {
        let loaded = super::ue45::load(package_path)?;
        let (mesh, _) = super::ue45::read_mesh_named(&loaded, asset)?;
        (mesh, Some(loaded))
    } else {
        let (package, raw) = Package::open(package_path)
            .with_context(|| format!("failed to open {}", package_path.display()))?;
        match package.header.generation {
            EngineGeneration::Ue1 => {
                let export = ue1::find_vertex_mesh(&package, asset)
                    .with_context(|| format!("failed to find mesh in {}", package_path.display()))
                    .map_err(|e| super::explain_missing_asset(e, package_path))?;
                let mesh = ue1::read_vertex_mesh_export(&package, export, &raw)
                    .with_context(|| format!("failed to read mesh from {}", package_path.display()))
                    .map_err(|e| super::explain_missing_asset(e, package_path))?;
                (mesh, None)
            }
            EngineGeneration::Ue2 | EngineGeneration::Ue3 => (
                read_legacy_static_mesh(&package, &raw, asset, package_path)?,
                None,
            ),
            EngineGeneration::Ue4 | EngineGeneration::Ue5 => {
                let loaded = super::ue45::load(package_path)?;
                let (mesh, _) = super::ue45::read_mesh_named(&loaded, asset)?;
                (mesh, Some(loaded))
            }
        }
    };

    match ext.as_str() {
        "gltf" => {
            if let Some(loaded) = ue45_pkg {
                let content_root = super::ue45::content_root_for(package_path);
                let resolved = super::ue45::resolve_materials_for(
                    &loaded,
                    &mesh,
                    content_root.as_deref(),
                    &[],
                );
                for w in &resolved.warnings {
                    eprintln!("  warning: {w}");
                }
                let any_materials = !resolved.materials.is_empty();
                if any_materials {
                    let bin_path =
                        write_textured_gltf(&mesh, &loaded.path, resolved, output, &mut guard)?;
                    println!(
                        "Exported {}: {} vertices, {} indices, {} section(s)",
                        output.display(),
                        mesh.vertices.len(),
                        mesh.indices.len(),
                        mesh.sections.len()
                    );
                    println!("  buffer: {}", bin_path.display());
                    return Ok(());
                }
            }
            let bin_path = write_gltf(&mesh, output)?;
            println!(
                "Exported {}: {} vertices, {} indices, {} section(s)",
                output.display(),
                mesh.vertices.len(),
                mesh.indices.len(),
                mesh.sections.len()
            );
            println!("  buffer: {}", bin_path.display());
        }
        _ => {
            write_fbx(&mesh, output)?;
            println!(
                "Exported {}: {} vertices, {} indices, {} section(s)",
                output.display(),
                mesh.vertices.len(),
                mesh.indices.len(),
                mesh.sections.len()
            );
        }
    }
    Ok(())
}

/// Read a UE2/UE3 StaticMesh without resolving external textures or materials.
pub(super) fn read_legacy_static_mesh(
    package: &Package,
    data: &[u8],
    name: Option<&str>,
    source: &Path,
) -> anyhow::Result<IrSkeletalMesh> {
    let export = package
        .exports
        .iter()
        .find(|e| {
            name.is_none_or(|n| e.object_name.eq_ignore_ascii_case(n))
                && export_class_name(package, e).eq_ignore_ascii_case("StaticMesh")
        })
        .ok_or_else(|| unrealizer_core::ParseError::InvalidData {
            offset: 0,
            message: match name {
                Some(n) => format!("no StaticMesh export named {n}"),
                None => "no StaticMesh export found in package".to_string(),
            },
        });
    export
        .and_then(|export| {
            if package.header.generation == EngineGeneration::Ue3 {
                ue3::static_mesh::parse_static_mesh(package, export, data).map(|mesh| mesh.mesh)
            } else {
                ue2::read_static_mesh_export(package, export, data)
            }
        })
        .with_context(|| format!("failed to read static mesh from {}", source.display()))
        .map_err(|e| super::explain_missing_asset(e, source))
}

pub(super) fn write_fbx(mesh: &IrSkeletalMesh, output: &Path) -> anyhow::Result<()> {
    let bytes = fbx::export_mesh_as(mesh, fbx::FbxFormat::Binary)
        .context("failed to build FBX document")?;
    write_atomic(output, &bytes).with_context(|| format!("failed to write {}", output.display()))
}

fn write_textured_gltf(
    mesh: &IrSkeletalMesh,
    pkg_path: &str,
    resolved: unrealizer_core::assets::ue45::material::ResolvedMeshMaterials,
    output: &Path,
    guard: &mut unrealizer_core::files::OutputGuard,
) -> anyhow::Result<std::path::PathBuf> {
    let bin_name = output
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("mesh.bin");
    let bin_uri = Path::new(bin_name)
        .with_extension("bin")
        .to_string_lossy()
        .into_owned();
    let out_dir = output.parent().unwrap_or_else(|| Path::new("."));
    let slot_materials: Vec<Option<IrMaterial>> =
        resolved.materials.into_iter().map(Some).collect();
    super::ue45::write_slot_textures(
        guard,
        &out_dir.join("textures"),
        slot_materials.len(),
        &resolved.diffuse_textures,
        &resolved.normal_textures,
    )?;
    let doc = if mesh.skeleton.bones.is_empty() {
        gltf::export_level(
            &mesh.name,
            std::slice::from_ref(mesh),
            &[],
            &[],
            &slot_materials,
            &resolved.diffuse_textures,
            &resolved.normal_textures,
            &bin_uri,
            "textures",
        )
    } else {
        let mut character = IrCharacter::new(mesh.name.clone());
        character.skeleton = mesh.skeleton.clone();
        character.mesh = mesh.clone();
        let src = CharacterSource::Ue45Package {
            path: pkg_path.to_string(),
            package_name: mesh.name.clone(),
            object_name: Some(mesh.name.clone()),
        };
        let mut closure = CharacterClosure::new(src, character);
        closure.materials = slot_materials;
        closure.textures = resolved.diffuse_textures;
        closure.normal_textures = resolved.normal_textures;
        gltf::export_closure(&closure, &bin_uri, "textures")
    }
    .context("failed to build glTF document")?;
    write_atomic(output, doc.json.as_bytes())
        .with_context(|| format!("failed to write {}", output.display()))?;
    let bin_path = output.with_extension("bin");
    write_atomic(&bin_path, &doc.bin)
        .with_context(|| format!("failed to write {}", bin_path.display()))?;
    Ok(bin_path)
}

/// Writes `mesh` as `<output>.gltf` + `.bin`, with its skeleton and skin
/// when it has bones. Returns the `.bin` path.
pub fn write_gltf(mesh: &IrSkeletalMesh, output: &Path) -> anyhow::Result<std::path::PathBuf> {
    let bin_name = output
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("mesh.bin");
    let bin_uri = Path::new(bin_name)
        .with_extension("bin")
        .to_string_lossy()
        .into_owned();
    let doc = if mesh.skeleton.bones.is_empty() {
        gltf::export_mesh(mesh, &bin_uri)
    } else {
        let mut character = IrCharacter::new(mesh.name.clone());
        character.skeleton = mesh.skeleton.clone();
        character.mesh = mesh.clone();
        gltf::export_character(&character, &bin_uri)
    }
    .context("failed to build glTF document")?;
    write_atomic(output, doc.json.as_bytes())
        .with_context(|| format!("failed to write {}", output.display()))?;
    let bin_path = output.with_extension("bin");
    write_atomic(&bin_path, &doc.bin)
        .with_context(|| format!("failed to write {}", bin_path.display()))?;
    Ok(bin_path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mesh_rejects_unknown_extensions_and_source_aliases() {
        let dir = std::env::temp_dir().join(format!("unrealizer-mesh-ext-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let source = dir.join("Props.fbx");
        std::fs::write(&source, b"original").unwrap();
        for ext in ["glb", "usx"] {
            let err = run(&source, &source.with_extension(ext), None).unwrap_err();
            assert!(err.to_string().contains(".gltf, .fbx"));
        }
        assert!(run(&source, &source, None)
            .unwrap_err()
            .to_string()
            .contains("refusing to overwrite"));
        for name in ["out", "out.fbx", "out.GLTF"] {
            assert!(run(&source, &dir.join(name), None)
                .unwrap_err()
                .to_string()
                .contains("failed to open"));
        }
        assert_eq!(std::fs::read(source).unwrap(), b"original");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
