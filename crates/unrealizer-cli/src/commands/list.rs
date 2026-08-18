use std::path::Path;

use anyhow::Context;
use unrealizer_core::package::{ObjectRef, Package};

pub fn run(package_path: &Path) -> anyhow::Result<()> {
    let (package, _raw) = Package::open(package_path)
        .with_context(|| format!("failed to open {}", package_path.display()))?;

    println!("{:<6} {:<32} Object Name", "Index", "Class");
    for (i, export) in package.exports.iter().enumerate() {
        let class_name = resolve_class_name(&package, export.class);
        println!("{:<6} {:<32} {}", i, class_name, export.object_name);
    }

    Ok(())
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
