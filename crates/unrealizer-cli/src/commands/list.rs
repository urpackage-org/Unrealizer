// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
use std::path::Path;

use std::io::Write;
use unrealizer_core::assets::ue1::unreal_resource;
use unrealizer_core::package::{ObjectRef, Package};

pub fn run(package_path: &Path, json: bool) -> anyhow::Result<()> {
    let exports: Vec<ListEntry> = if let Some(file) = super::open_unreal_resource(package_path)? {
        // 1995 "Unreal Resource" file: its resource table.
        file.resources
            .iter()
            .enumerate()
            .map(|(index, r)| ListEntry {
                index,
                class: unreal_resource::type_name(r.type_id).to_string(),
                object: r.name.clone(),
            })
            .collect()
    } else {
        let (package, _raw) = super::open_package(package_path)?;
        package
            .exports
            .iter()
            .enumerate()
            .map(|(i, export)| ListEntry {
                index: i,
                class: resolve_class_name(&package, export.class),
                object: export.object_name.clone(),
            })
            .collect()
    };

    if json {
        let out = ListJson {
            package: package_path.display().to_string(),
            exports,
        };
        let mut out_handle = std::io::stdout();
        serde_json::to_writer_pretty(&mut out_handle, &out)?;
        out_handle.write_all(b"\n")?;
        return Ok(());
    }

    println!("{:<6} {:<32} Object Name", "Index", "Class");
    for e in &exports {
        println!("{:<6} {:<32} {}", e.index, e.class, e.object);
    }

    Ok(())
}

#[derive(serde::Serialize)]
struct ListJson {
    package: String,
    exports: Vec<ListEntry>,
}

#[derive(serde::Serialize)]
struct ListEntry {
    index: usize,
    class: String,
    object: String,
}

fn resolve_class_name(package: &Package, class: ObjectRef) -> String {
    match class {
        // An export with a null class is itself a class definition.
        ObjectRef::Null => "Class".to_string(),
        ObjectRef::Export(i) => package
            .exports
            .get(i as usize)
            .map(|e| e.object_name.clone())
            .unwrap_or_else(|| "<invalid export ref>".to_string()),
        ObjectRef::Import(i) => package
            .imports
            .get(i as usize)
            .map(|imp| imp.object_name.clone())
            .unwrap_or_else(|| "<invalid import ref>".to_string()),
    }
}
