use std::path::Path;

use anyhow::Context;
use unrealizer_core::package::Package;

/// Convert every `.utx` in a directory to PNG via `export-texture --all`.
pub fn run(dir: &Path, output: &Path) -> anyhow::Result<()> {
    std::fs::create_dir_all(output)?;
    let mut n = 0usize;
    for entry in std::fs::read_dir(dir).with_context(|| format!("read {}", dir.display()))? {
        let path = entry?.path();
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if ext != "utx" {
            continue;
        }
        let (pkg, raw) =
            Package::open(&path).with_context(|| format!("open {}", path.display()))?;
        let _ = (pkg, raw);
        let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("tex");
        let dest = output.join(stem);
        crate::commands::export_texture::run(&path, None, &dest, true, 0)?;
        n += 1;
    }
    println!(
        "Batch-exported {n} texture package(s) from {} to {}",
        dir.display(),
        output.display()
    );
    Ok(())
}
