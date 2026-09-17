use std::path::Path;

use anyhow::Context;
use unrealizer_core::assets::sound;
use unrealizer_core::package::Package;

pub fn run(package_path: &Path, output: &Path) -> anyhow::Result<()> {
    let (pkg, raw) = Package::open(package_path)
        .with_context(|| format!("failed to open {}", package_path.display()))?;
    let sound = sound::read_first_sound(&pkg, &raw).context("failed to extract WAV")?;
    std::fs::write(output, &sound.wav)
        .with_context(|| format!("failed to write {}", output.display()))?;
    println!(
        "Exported {}: {} ({} bytes)",
        output.display(),
        sound.name,
        sound.wav.len()
    );
    Ok(())
}
