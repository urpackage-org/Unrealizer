use std::path::Path;

use anyhow::{bail, Context};
use unrealizer_core::assets::ue1;
use unrealizer_core::export::png;
use unrealizer_core::package::{EngineGeneration, Package};

/// Export the first texture in a package to PNG.
pub fn run(package_path: &Path, output: &Path) -> anyhow::Result<()> {
    let (package, raw) = Package::open(package_path)
        .with_context(|| format!("failed to open {}", package_path.display()))?;

    let texture = match package.header.generation {
        EngineGeneration::Ue1 => ue1::read_texture(&package, &raw)
            .with_context(|| format!("failed to read texture from {}", package_path.display()))?,
        other => bail!("texture export for {other} is not implemented yet (UE1 P8 first)"),
    };

    let bytes = png::encode_texture_png(&texture).context("failed to encode PNG")?;
    std::fs::write(output, &bytes)
        .with_context(|| format!("failed to write {}", output.display()))?;

    println!(
        "Exported {}: {}x{} ({} mip level(s))",
        output.display(),
        texture.width,
        texture.height,
        texture.mips.len()
    );
    Ok(())
}
