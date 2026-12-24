// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! `unpack`: extract a UMOD container (`.umod`, `.ut4mod`, console `.umd`)
//! or UE4/UE5 archives (`.pak`, `.utoc`/`.ucas`, or a whole `Paks` folder).

use std::path::{Component, Path, PathBuf};

use anyhow::Context;
use unrealizer_core::archive::umod::{extract_all, read_umod};
use unrealizer_core::archive::{AesKey, GameFiles};

/// Parses `--aes-key`, falling back to `UNREALIZER_AES_KEY`.
pub fn aes_key(arg: Option<&str>) -> anyhow::Result<Option<AesKey>> {
    match arg {
        Some(k) => Ok(Some(AesKey::parse(k)?)),
        None => AesKey::from_env().transpose().map_err(Into::into),
    }
}

pub fn run_archives(
    inputs: &[PathBuf],
    output: &Path,
    list_only: bool,
    filter: Option<&str>,
    key: Option<AesKey>,
) -> anyhow::Result<()> {
    let vfs = GameFiles::open(inputs, key)?;
    for (p, why) in &vfs.skipped {
        eprintln!("skipped {}: {why}", p.display());
    }
    let filter = filter.map(str::to_ascii_lowercase);
    let wanted: Vec<_> = vfs
        .entries()
        .filter(|e| {
            filter
                .as_deref()
                .is_none_or(|f| e.path.to_ascii_lowercase().contains(f))
        })
        .collect();
    if list_only {
        for e in &wanted {
            println!("{:>10}  {}", e.size, e.path);
        }
        println!(
            "{} files in {} archive(s){}",
            wanted.len(),
            vfs.archive_count(),
            if vfs.script_objects.is_some() {
                ", engine class table loaded"
            } else {
                ""
            }
        );
        return Ok(());
    }
    let mut written = 0;
    let mut skipped = 0;
    let mut failed = 0;
    for e in wanted {
        let Some(safe) = unrealizer_core::archive::sanitize_archive_path(&e.path) else {
            eprintln!("skipped unsafe path {}", e.path);
            continue;
        };
        let rel = Path::new(&safe);
        if rel.components().any(|c| !matches!(c, Component::Normal(_))) {
            eprintln!("skipped unsafe path {}", e.path);
            continue;
        }
        let dest = output.join(rel);
        match dest.symlink_metadata() {
            Ok(meta) if meta.is_file() && meta.len() == e.size => {
                skipped += 1;
                continue;
            }
            Ok(_) => {
                eprintln!(
                    "{} already exists but is not a file of {} bytes, leaving it untouched (delete it or unpack into another folder)",
                    dest.display(),
                    e.size
                );
                failed += 1;
                continue;
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
        }
        match vfs.read(&e.path) {
            Ok(bytes) => {
                if let Some(d) = dest.parent() {
                    std::fs::create_dir_all(d)?;
                }
                use std::io::Write;
                std::fs::File::create_new(&dest)?.write_all(&bytes)?;
                written += 1;
            }
            Err(err) => {
                eprintln!("could not read {}: {err}", e.path);
                failed += 1;
            }
        }
    }
    println!("Unpacked {written} files into {}", output.display());
    if skipped > 0 {
        println!("Skipped {skipped} existing files of the expected size.");
    }
    if failed > 0 {
        anyhow::bail!("{failed} files could not be unpacked (see above)");
    }
    println!("Next: unrealizer scan {}", output.display());
    Ok(())
}

pub fn run(container: &Path, output: &Path, list_only: bool) -> anyhow::Result<()> {
    let data =
        std::fs::read(container).with_context(|| format!("cannot read {}", container.display()))?;
    let umod = read_umod(&data).with_context(|| {
        format!(
            "{} is not a UMOD container (.umod, .ut4mod or .umd). Run `unrealizer scan` on it to see what it is.",
            container.display()
        )
    })?;
    if list_only {
        for e in &umod.entries {
            println!("{:>10}  {}", e.size, e.name);
        }
        println!("{} files", umod.entries.len());
        return Ok(());
    }
    let written = extract_all(&data, &umod, output).with_context(|| {
        format!(
            "could not unpack into {} (files that already exist are never overwritten)",
            output.display()
        )
    })?;
    println!("Unpacked {} files into {}", written.len(), output.display());
    println!("Next: unrealizer scan {}", output.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::batch::test_pak;
    use super::*;

    #[test]
    fn unpack_preserves_and_reports_wrong_size() {
        let (dir, pak) = test_pak(&[("a.txt", Some(b"long"))]);
        let dest = dir.path().join("a.txt");
        std::fs::write(&dest, b"x").unwrap();
        assert!(run_archives(&[pak], dir.path(), false, None, None).is_err());
        assert_eq!(std::fs::read(dest).unwrap(), b"x");
    }

    #[test]
    fn unpack_fails_on_unreadable_entry() {
        let (dir, pak) = test_pak(&[("bad.txt", None)]);
        assert!(run_archives(&[pak], dir.path(), false, None, None).is_err());
        assert!(!dir.path().join("bad.txt").exists());
    }
}
