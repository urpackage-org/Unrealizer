use std::path::Path;

use anyhow::Context;
use unrealizer_core::package::Package;

pub fn run(package_path: &Path) -> anyhow::Result<()> {
    let (package, _raw) = Package::open(package_path)
        .with_context(|| format!("failed to open {}", package_path.display()))?;
    let h = &package.header;

    println!("Package: {}", package_path.display());
    println!("  Tag: 0x{:08X}", h.tag);
    println!("  Generation: {}", h.generation);
    println!("  Version: {} (licensee {})", h.version, h.licensee_version);
    println!("  Folder: {}", h.folder_name);
    println!("  Package flags: 0x{:08X}", h.package_flags);
    println!("  Names: {} (offset {})", h.name_count, h.name_offset);
    println!("  Exports: {} (offset {})", h.export_count, h.export_offset);
    println!("  Imports: {} (offset {})", h.import_count, h.import_offset);

    if let Some(guid) = h.guid {
        println!("  GUID: {guid}");
    }
    if !h.generations.is_empty() {
        println!("  Generations: {}", h.generations.len());
    }
    if let (Some(flags), false) = (h.compression_flags, h.compressed_chunks.is_empty()) {
        println!(
            "  Compression: flags 0x{:X}, {} chunk(s)",
            flags,
            h.compressed_chunks.len()
        );
    }

    Ok(())
}
