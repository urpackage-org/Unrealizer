use std::path::Path;

use anyhow::{anyhow, bail, Context};
use unrealizer_core::assets;
use unrealizer_core::assets::common::export_class_name;
use unrealizer_core::assets::ue45;
use unrealizer_core::export::texture as texture_export;
use unrealizer_core::ir::IrTexture;
use unrealizer_core::package::{EngineGeneration, Package};

/// Export a texture from a package to PNG/TGA/EXR.
///
/// Without `object`, the first texture export is exported (UE1/UE2/UE4/UE5;
/// UE3 requires an explicit export name or index). UE4/UE5 mips stored in a
/// sibling `.ubulk` are read from it. With `--all`, every
/// texture export is written as `<name>.png` into the `output` directory
/// (UE1/UE2 only). `--mip` selects which mip level to write (0 = base).
pub fn run(
    package_path: &Path,
    object: Option<&str>,
    output: &Path,
    all: bool,
    mip: usize,
) -> anyhow::Result<()> {
    let (package, raw) = Package::open(package_path)
        .with_context(|| format!("failed to open {}", package_path.display()))?;

    if all {
        return match package.header.generation {
            // UE1 and UE2 share the `UTexture` reader.
            EngineGeneration::Ue1 | EngineGeneration::Ue2 => export_all(&package, &raw, output),
            other => {
                bail!("batch texture export for {other} is not implemented yet (UE1/UE2 first)")
            }
        };
    }

    let texture = match (object, package.header.generation) {
        (name, EngineGeneration::Ue4 | EngineGeneration::Ue5) => {
            let export = match name {
                Some(n) => &package.exports[resolve_export(&package, n)?],
                None => package
                    .exports
                    .iter()
                    .find(|e| export_class_name(&package, e) == "Texture2D")
                    .context("no Texture2D export in this package")?,
            };
            let ubulk = std::fs::read(package_path.with_extension("ubulk")).ok();
            ue45::texture::read_texture(&package, export, &raw, ubulk.as_deref())
                .with_context(|| format!("failed to decode texture {:?}", export.object_name))?
        }
        (Some(name), _) => {
            let index = resolve_export(&package, name)?;
            assets::read_texture(&raw, &package, index)
                .with_context(|| format!("failed to decode texture {name:?}"))?
        }
        (None, EngineGeneration::Ue1 | EngineGeneration::Ue2) => {
            assets::texture::read_texture(&package, &raw).context("failed to read texture")?
        }
        (None, other) => bail!(
            "texture export for {other} needs an export name or index (see `unrealizer list`)"
        ),
    };

    let level = texture.mips.get(mip).ok_or_else(|| {
        anyhow!(
            "mip level {mip} out of range: texture has {} level(s)",
            texture.mips.len()
        )
    })?;

    match output
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("png") | None => texture_export::save_png(level, output),
        Some("tga") => texture_export::save_tga(level, output),
        Some("exr") => texture_export::save_exr(level, output),
        Some(other) => bail!("unsupported output extension .{other} (use .png, .tga, or .exr)"),
    }
    .with_context(|| format!("failed to write {}", output.display()))?;

    println!(
        "Exported {}: {}x{} ({} mip level(s))",
        output.display(),
        level.width,
        level.height,
        texture.mips.len()
    );
    Ok(())
}

fn export_all(package: &Package, raw: &[u8], dir: &Path) -> anyhow::Result<()> {
    let textures =
        assets::texture::read_all_textures(package, raw).context("failed to read textures")?;
    if textures.is_empty() {
        bail!("no Texture exports found in package");
    }

    std::fs::create_dir_all(dir).with_context(|| format!("failed to create {}", dir.display()))?;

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
    let bytes = unrealizer_core::export::png::encode_texture_png(texture)
        .context("failed to encode PNG")?;
    std::fs::write(path, &bytes).with_context(|| format!("failed to write {}", path.display()))?;

    println!(
        "Exported {}: {}x{} ({} mip level(s))",
        path.display(),
        texture.width,
        texture.height,
        texture.mips.len()
    );
    Ok(())
}

fn resolve_export(package: &Package, object: &str) -> anyhow::Result<usize> {
    if let Ok(index) = object.parse::<usize>() {
        if index < package.exports.len() {
            return Ok(index);
        }
    }
    package
        .exports
        .iter()
        .position(|e| e.object_name == object)
        .ok_or_else(|| {
            anyhow!("no export named {object:?} in this package (try `unrealizer list`)")
        })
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
