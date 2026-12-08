// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! `script`: UnrealScript source out of `.u` packages, class outlines, and
//! compiler-error explanations. The GUI editor is in unrealizer-viewer.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use unrealizer_core::export::gltf::sanitize_file_stem;
use unrealizer_core::script::help::explain_error;
use unrealizer_core::script::outline::outline;
use unrealizer_core::script::source::{read_package_scripts, read_uc_file, PackageScripts};
use unrealizer_core::script::Dialect;

/// Write every class's source to `<out>/<Package>/Classes/<Class>.uc`
/// (the layout `ucc batchexport` and `ucc make` use), sanitizing untrusted
/// package/class names so malformed `.u` files cannot escape `out`.
fn write_package_scripts(scripts: &PackageScripts, out: &Path) -> anyhow::Result<PathBuf> {
    let pkg_stem = sanitize_file_stem(&scripts.package, "Package");
    let dir = out.join(&pkg_stem).join("Classes");
    std::fs::create_dir_all(&dir)?;
    let mut used: HashSet<String> = HashSet::new();
    for s in &scripts.sources {
        let base = sanitize_file_stem(&s.class, "Class");
        let stem = allocate_unique_stem(&base, &mut used);
        // Write back as Latin-1 + CRLF, like the game's own files.
        let bytes: Vec<u8> = s
            .text
            .replace('\n', "\r\n")
            .chars()
            .map(|c| if (c as u32) < 256 { c as u8 } else { b'?' })
            .collect();
        std::fs::write(dir.join(format!("{stem}.uc")), bytes)?;
    }
    Ok(dir)
}

fn allocate_unique_stem(base: &str, used: &mut HashSet<String>) -> String {
    if used.insert(base.to_ascii_lowercase()) {
        return base.to_string();
    }
    let mut n = 2usize;
    loop {
        let candidate = format!("{base}_{n}");
        if used.insert(candidate.to_ascii_lowercase()) {
            return candidate;
        }
        n += 1;
    }
}

/// Write every class's source to `<out>/<Package>/Classes/<Class>.uc`
/// (the layout `ucc batchexport` and `ucc make` use).
pub fn extract(package: &Path, out: &Path) -> anyhow::Result<()> {
    let scripts = read_package_scripts(package)?;
    if let Some(reason) = scripts.empty_reason() {
        anyhow::bail!(reason);
    }
    let dir = write_package_scripts(&scripts, out)?;
    println!(
        "{}: {} classes with source -> {}",
        scripts.package,
        scripts.sources.len(),
        dir.display()
    );
    if !scripts.stripped_classes.is_empty() {
        println!(
            "{} classes have no source in the package (stripped when cooked): {}",
            scripts.stripped_classes.len(),
            scripts
                .stripped_classes
                .iter()
                .take(12)
                .cloned()
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    Ok(())
}

/// Print a class outline from a `.uc` file, or one class of a `.u` package.
pub fn outline_cmd(path: &Path, class: Option<&str>) -> anyhow::Result<()> {
    let is_uc = path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("uc"));
    let sources = if is_uc {
        let text = std::fs::read(path)?;
        let dialect = Dialect::guess(&String::from_utf8_lossy(&text));
        vec![read_uc_file(path, dialect)?]
    } else {
        read_package_scripts(path)?.sources
    };
    let mut shown = 0;
    for s in sources
        .iter()
        .filter(|s| class.is_none_or(|c| s.class.eq_ignore_ascii_case(c)))
    {
        shown += 1;
        let o = outline(&s.text, s.dialect);
        println!(
            "{}.{} extends {} [{}]",
            s.package,
            o.name.as_deref().unwrap_or(&s.class),
            o.parent.as_deref().unwrap_or("-"),
            s.dialect.label()
        );
        for m in &o.members {
            let state = m
                .state
                .as_deref()
                .map(|s| format!(" (state {s})"))
                .unwrap_or_default();
            println!("  {:>5}  {} {}{state}", m.line, m.kind.icon(), m.signature);
        }
    }
    if shown == 0 {
        anyhow::bail!("no matching class with source in {}", path.display());
    }
    Ok(())
}

/// Explain a compiler message in plain language.
pub fn explain(message: &str) -> anyhow::Result<()> {
    match explain_error(message) {
        Some(h) => println!("What it means: {}\nHow to fix it: {}", h.meaning, h.fix),
        None => println!("No explanation for that message yet."),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use unrealizer_core::script::source::ClassSource;

    #[test]
    fn write_package_scripts_blocks_traversal_and_deduplicates_stems() {
        let root =
            std::env::temp_dir().join(format!("unrealizer-script-extract-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let out = root.join("out");
        std::fs::create_dir_all(&out).unwrap();

        let scripts = PackageScripts {
            package: "../../escape".into(),
            dialect: Dialect::Ue2,
            sources: vec![
                ClassSource {
                    class: "../../evil".into(),
                    package: "p".into(),
                    dialect: Dialect::Ue2,
                    text: "class Evil;\n".into(),
                    origin: PathBuf::from("p.u"),
                    from_package: true,
                },
                ClassSource {
                    class: r"C:\evil".into(),
                    package: "p".into(),
                    dialect: Dialect::Ue2,
                    text: "class Second;\n".into(),
                    origin: PathBuf::from("p.u"),
                    from_package: true,
                },
                ClassSource {
                    class: "CON".into(),
                    package: "p".into(),
                    dialect: Dialect::Ue2,
                    text: "class Con;\n".into(),
                    origin: PathBuf::from("p.u"),
                    from_package: true,
                },
            ],
            stripped_classes: Vec::new(),
        };

        let classes_dir = write_package_scripts(&scripts, &out).unwrap();
        assert!(
            classes_dir.starts_with(&out),
            "escaped output root: {}",
            classes_dir.display()
        );
        assert!(classes_dir.join("____evil.uc").is_file());
        assert!(classes_dir.join("C__evil.uc").is_file());
        assert!(classes_dir.join("_CON.uc").is_file());

        // Colliding sanitized names must not overwrite one another.
        let mut dupe = scripts.clone();
        dupe.sources = vec![
            ClassSource {
                class: "a/b".into(),
                package: "p".into(),
                dialect: Dialect::Ue2,
                text: "one".into(),
                origin: PathBuf::from("p.u"),
                from_package: true,
            },
            ClassSource {
                class: "a:b".into(),
                package: "p".into(),
                dialect: Dialect::Ue2,
                text: "two".into(),
                origin: PathBuf::from("p.u"),
                from_package: true,
            },
        ];
        let dir2 = write_package_scripts(&dupe, &root.join("dupe")).unwrap();
        assert_eq!(std::fs::read_to_string(dir2.join("a_b.uc")).unwrap(), "one");
        assert_eq!(
            std::fs::read_to_string(dir2.join("a_b_2.uc")).unwrap(),
            "two"
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
