use std::path::Path;

use anyhow::{bail, Context};
use unrealizer_core::assets::common::export_class_name;
use unrealizer_core::assets::{ue2, ue45};
use unrealizer_core::export::{fbx, gltf};
use unrealizer_core::ir::IrCharacter;
use unrealizer_core::package::{EngineGeneration, Package};

/// Export a standalone mesh (UE2 static mesh; cooked UE4/UE5 static or skeletal mesh) to FBX 7.4 or glTF 2.0.
/// Format follows the output extension (`.gltf` / `.fbx`, default FBX).
pub fn run(package_path: &Path, output: &Path) -> anyhow::Result<()> {
    let (package, raw) = Package::open(package_path)
        .with_context(|| format!("failed to open {}", package_path.display()))?;

    let mesh = match package.header.generation {
        EngineGeneration::Ue2 => ue2::read_static_mesh(&package, &raw)
            .with_context(|| format!("failed to read static mesh from {}", package_path.display()))?,
        EngineGeneration::Ue4 | EngineGeneration::Ue5 => {
            let ubulk = std::fs::read(package_path.with_extension("ubulk")).ok();
            let found = package.exports.iter().find_map(|e| {
                let class = export_class_name(&package, e);
                matches!(class.as_str(), "StaticMesh" | "SkeletalMesh").then_some((e, class))
            });
            let (export, class) = found.context("no StaticMesh or SkeletalMesh export in this package")?;
            if class == "SkeletalMesh" {
                ue45::skeletal_mesh::read_skeletal_mesh(&package, export, &raw, ubulk.as_deref())
            } else {
                ue45::static_mesh::read_static_mesh(&package, export, &raw, ubulk.as_deref())
            }
            .with_context(|| format!("failed to read {class} from {}", package_path.display()))?
        }
        other => bail!(
            "mesh export for {other} via this command is not implemented yet (UE2 and UE4/UE5 static meshes; use `export` for UE1-3 characters)"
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
            let doc = if mesh.skeleton.bones.is_empty() {
                gltf::export_mesh(&mesh, &bin_uri)
            } else {
                // Skinned: write the skeleton and skin too.
                let mut character = IrCharacter::new(mesh.name.clone());
                character.skeleton = mesh.skeleton.clone();
                character.mesh = mesh.clone();
                gltf::export_character(&character, &bin_uri)
            }
            .context("failed to build glTF document")?;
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
