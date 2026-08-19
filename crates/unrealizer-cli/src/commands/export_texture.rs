use std::path::Path;

use anyhow::{bail, Context};
use unrealizer_core::assets::texture;
use unrealizer_core::export::png;
use unrealizer_core::ir::IrTexture;
use unrealizer_core::package::{EngineGeneration, Package};

/// Export texture(s) from a UE1/UE2 package to PNG. With `all` set, every
/// texture export is written as `<name>.png` into the `output` directory;
/// otherwise the first texture is written to the `output` file.
pub fn run(package_path: &Path, output: &Path, all: bool) -> anyhow::Result<()> {
    let (package, raw) = Package::open(package_path)
        .with_context(|| format!("failed to open {}", package_path.display()))?;

    match package.header.generation {
        // UE1 and UE2 share the `UTexture` reader.
        EngineGeneration::Ue1 | EngineGeneration::Ue2 => {
            if all {
                export_all(&package, &raw, output)
            } else {
                export_first(&package, &raw, output)
            }
        }
        other => bail!("texture export for {other} is not implemented yet (UE1/UE2 first)"),
    }
}

fn export_first(package: &Package, raw: &[u8], output: &Path) -> anyhow::Result<()> {
    let texture = texture::read_texture(package, raw).context("failed to read texture")?;
    write_png(&texture, output)
}

fn export_all(package: &Package, raw: &[u8], dir: &Path) -> anyhow::Result<()> {
    let textures = texture::read_all_textures(package, raw).context("failed to read textures")?;
    if textures.is_empty() {
        bail!("no Texture exports found in package");
    }

    std::fs::create_dir_all(dir)
        .with_context(|| format!("failed to create {}", dir.display()))?;

    let mut count = 0;
    for (index, tex) in textures.iter().enumerate() {
        let file_name = sanitize_name(&tex.name, index);
        let path = dir.join(format!("{file_name}.png"));
        write_png(tex, &path)?;
        count += 1;
    }
    println!("Exported {count} texture(s) to {}", dir.display());
    Ok(())
}

fn write_png(texture: &IrTexture, path: &Path) -> anyhow::Result<()> {
    let bytes = png::encode_texture_png(texture).context("failed to encode PNG")?;
    std::fs::write(path, &bytes)
        .with_context(|| format!("failed to write {}", path.display()))?;

    println!(
        "Exported {}: {}x{} ({} mip level(s))",
        path.display(),
        texture.width,
        texture.height,
        texture.mips.len()
    );
    Ok(())
}

/// Make an export name filesystem-safe (texture object names are normally
/// already safe, e.g. `t_blue`; fall back to a positional name if empty).
fn sanitize_name(name: &str, index: usize) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '_' || c == '-' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() {
        format!("texture_{index}")
    } else {
        cleaned
    }
}
