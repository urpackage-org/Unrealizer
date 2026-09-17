use std::path::Path;

use anyhow::{bail, Context};
use unrealizer_core::assets::ue2;
use unrealizer_core::export::{fbx, gltf};
use unrealizer_core::package::{EngineGeneration, Package};

/// Export a standalone mesh (UE2 static mesh for now) to FBX 7.4 or glTF 2.0.
/// Format follows the output extension (`.gltf` / `.fbx`, default FBX).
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

    let ext = output
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("fbx")
        .to_ascii_lowercase();

    match ext.as_str() {
        "gltf" => {
            let bin_name = output
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("mesh.bin");
            let bin_uri = Path::new(bin_name)
                .with_extension("bin")
                .to_string_lossy()
                .into_owned();
            let doc =
                gltf::export_mesh(&mesh, &bin_uri).context("failed to build glTF document")?;
            std::fs::write(output, &doc.json)
                .with_context(|| format!("failed to write {}", output.display()))?;
            let bin_path = output.with_extension("bin");
            std::fs::write(&bin_path, &doc.bin)
                .with_context(|| format!("failed to write {}", bin_path.display()))?;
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
        }
    }
    Ok(())
}
