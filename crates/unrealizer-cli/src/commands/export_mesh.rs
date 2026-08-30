use std::path::Path;

use anyhow::{bail, Context};
use unrealizer_core::assets::ue2;
use unrealizer_core::export::fbx;
use unrealizer_core::package::{EngineGeneration, Package};

/// Export a standalone mesh (UE2 static mesh for now) to FBX 7.4.
pub fn run(package_path: &Path, output: &Path) -> anyhow::Result<()> {
    let (package, raw) = Package::open(package_path)
        .with_context(|| format!("failed to open {}", package_path.display()))?;

    let mesh = match package.header.generation {
        EngineGeneration::Ue2 => ue2::read_static_mesh(&package, &raw)
            .with_context(|| format!("failed to read static mesh from {}", package_path.display()))?,
        other => bail!(
            "mesh export for {other} via this command is not implemented yet (UE2 static meshes are the first path; use `export` for UE1-3 characters)"
        ),
    };

    let fbx = fbx::export_mesh(&mesh).context("failed to build FBX document")?;

    std::fs::write(output, &fbx)
        .with_context(|| format!("failed to write {}", output.display()))?;

    println!(
        "Exported {}: {} vertices, {} indices, {} section(s)",
        output.display(),
        mesh.vertices.len(),
        mesh.indices.len(),
        mesh.sections.len()
    );
    Ok(())
}