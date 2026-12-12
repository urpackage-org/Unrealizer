// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
use std::path::Path;

use std::io::Write;

pub fn run(package_path: &Path, json: bool) -> anyhow::Result<()> {
    if let Some(file) = super::open_unreal_resource(package_path)? {
        return unreal_resource_info(package_path, &file, json);
    }
    let (package, _raw) = super::open_package(package_path)?;
    let h = &package.header;

    if json {
        let out = InfoJson {
            package: package_path.display().to_string(),
            tag: format!("0x{:08X}", h.tag),
            generation: format!("{}", h.generation),
            version: h.version,
            licensee_version: h.licensee_version,
            folder: h.folder_name.clone(),
            package_flags: format!("0x{:08X}", h.package_flags),
            names: h.name_count,
            name_offset: h.name_offset,
            exports: h.export_count,
            export_offset: h.export_offset,
            imports: h.import_count,
            import_offset: h.import_offset,
            guid: h.guid.map(|g| format!("{}", g)),
        };
        let mut out_handle = std::io::stdout();
        serde_json::to_writer_pretty(&mut out_handle, &out)?;
        out_handle.write_all(b"\n")?;
        return Ok(());
    }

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

/// A 1995 "Unreal Resource" file: version and how many of each resource type.
fn unreal_resource_info(
    path: &Path,
    file: &unrealizer_core::assets::ue1::unreal_resource::ResourceFile,
    json: bool,
) -> anyhow::Result<()> {
    use unrealizer_core::assets::ue1::unreal_resource::type_name;
    let mut types: Vec<(&str, usize)> = Vec::new();
    for r in &file.resources {
        let name = type_name(r.type_id);
        match types.iter_mut().find(|(n, _)| *n == name) {
            Some((_, n)) => *n += 1,
            None => types.push((name, 1)),
        }
    }
    if json {
        let out = serde_json::json!({
            "package": path.display().to_string(),
            "format": "Unreal Resource",
            "version": file.version,
            "resources": file.resources.len(),
            "types": types.iter().map(|(n, c)| serde_json::json!({"type": n, "count": c})).collect::<Vec<_>>(),
        });
        let mut out_handle = std::io::stdout();
        serde_json::to_writer_pretty(&mut out_handle, &out)?;
        out_handle.write_all(b"\n")?;
        return Ok(());
    }
    println!("Package: {}", path.display());
    println!("  Format: Unreal Resource (1995 tech-demo container)");
    println!("  Version: {}", file.version);
    println!("  Resources: {}", file.resources.len());
    for (name, n) in types {
        println!("    {name}: {n}");
    }
    Ok(())
}

#[derive(serde::Serialize)]
struct InfoJson {
    package: String,
    tag: String,
    generation: String,
    version: i32,
    licensee_version: i32,
    folder: String,
    package_flags: String,
    names: i32,
    name_offset: i32,
    exports: i32,
    export_offset: i32,
    imports: i32,
    import_offset: i32,
    guid: Option<String>,
}
