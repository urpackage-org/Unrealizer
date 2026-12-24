// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
pub mod batch;
pub mod browse;
pub mod build_map;
pub mod convert;
pub mod convert_map;
pub mod export;
pub mod export_mesh;
pub mod export_mesh3d;
pub mod export_sound;
pub mod export_texture;
pub mod games;
pub mod golem_agent;
pub mod info;
pub mod list;
pub mod mcp;
pub mod mix;
pub mod mix_weapon;
pub mod movie;
pub mod pack_sound;
pub mod port_ut2004;
pub mod print;
pub mod ragdoll;
pub mod recipe;
pub mod render;
pub mod scan;
pub mod script;
pub mod support;
pub mod transfer_weights;
pub mod ue45;
pub mod unpack;
pub mod verify_ut2004;

/// Open a package for a command, explaining in plain words why it can't be
/// read (community packages fail in many ways; see `diagnose`). When `--game`
/// is set, reads the package from the mounted UE4/UE5 archives instead.
pub fn open_package(
    path: &std::path::Path,
) -> anyhow::Result<(unrealizer_core::package::Package, Vec<u8>)> {
    if ue45::using_game() {
        let loaded = ue45::load(path)?;
        return Ok((loaded.package, loaded.data));
    }
    unrealizer_core::diagnose::open_package(path)
        .map_err(|problem| anyhow::anyhow!("can't open {}: {problem}", path.display()))
}

/// The table of a 1995 "Unreal Resource" file, or `None` when `path` is
/// anything else (a package, or unreadable: the package path reports that).
pub fn open_unreal_resource(
    path: &std::path::Path,
) -> anyhow::Result<Option<unrealizer_core::assets::ue1::unreal_resource::ResourceFile>> {
    use unrealizer_core::assets::ue1::unreal_resource;
    if !unreal_resource::is_unreal_resource_path(path) {
        return Ok(None);
    }
    let data = std::fs::read(path)?;
    unreal_resource::ResourceFile::parse(&data)
        .map(Some)
        .map_err(|e| anyhow::anyhow!("can't open {}: {e}", path.display()))
}

/// Text of a recipe or map project. A package handed to `mix` or `build-map`
/// is not text at all: say what was expected in place of "stream did not
/// contain valid UTF-8".
pub fn read_json_text(path: &std::path::Path, what: &str, hint: &str) -> anyhow::Result<String> {
    use anyhow::Context;
    match std::fs::read_to_string(path) {
        Err(e) if e.kind() == std::io::ErrorKind::InvalidData => anyhow::bail!(
            "{} is not a {what} (a .json text file).\n  What to do: {hint}",
            path.display()
        ),
        text => text.with_context(|| format!("failed to read {}", path.display())),
    }
}

/// A command found none of the asset it works on, which usually means it is
/// the wrong command for this file. Swap the parser's wording ("invalid data
/// at offset 0: no SkeletalMesh export...") for what the package does hold
/// and where to find the command that fits. Other errors pass through.
pub fn explain_missing_asset(err: anyhow::Error, source: &std::path::Path) -> anyhow::Error {
    use unrealizer_core::error::ParseError;
    let missing = err.chain().find_map(|cause| match cause.downcast_ref() {
        Some(ParseError::InvalidData { offset: 0, message }) if message.starts_with("no ") => {
            Some(message.clone())
        }
        Some(e @ ParseError::MissingExport { .. }) => Some(e.to_string()),
        _ => None,
    });
    let Some(missing) = missing else {
        return err;
    };
    let file = source
        .file_name()
        .unwrap_or(source.as_os_str())
        .to_string_lossy();
    let holds = match open_package(source) {
        Ok((pkg, _)) => format!(
            " (it holds {})",
            unrealizer_core::diagnose::PackageContents::of(&pkg).describe()
        ),
        Err(_) => String::new(),
    };
    anyhow::anyhow!(
        "{file}: {missing}{holds}.\n  What to do: Run `unrealizer scan {}` to see what it \
         holds and the command for each asset.",
        source.display()
    )
}

pub(super) fn claim_gltf(
    guard: &mut unrealizer_core::files::OutputGuard,
    output: &std::path::Path,
) -> std::io::Result<()> {
    guard.export(output)?;
    guard.export(&output.with_extension("bin"))
}

pub(super) fn write_json_atomic(
    path: &std::path::Path,
    value: &impl serde::Serialize,
) -> anyhow::Result<()> {
    use anyhow::Context;
    unrealizer_core::files::write_atomic(path, &serde_json::to_vec_pretty(value)?)
        .with_context(|| format!("failed to write {}", path.display()))
}

/// Write `value` as pretty JSON through a buffer: straight to a `File`,
/// every small token became its own write call.
pub(crate) fn write_json(file: std::fs::File, value: &impl serde::Serialize) -> anyhow::Result<()> {
    use std::io::Write;
    let mut out = std::io::BufWriter::new(file);
    serde_json::to_writer_pretty(&mut out, value)?;
    out.flush()?;
    Ok(())
}

static ONE_THREAD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Keep this process's own work on one thread: a batch worker runs beside
/// one worker per core already.
pub(crate) fn use_one_thread() {
    ONE_THREAD.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// Encode `textures` as PNGs and write each to its path, on all cores. The
/// first failure in list order is the error.
pub(crate) fn write_texture_pngs(
    textures: &[(std::path::PathBuf, &unrealizer_core::ir::IrTexture)],
) -> anyhow::Result<()> {
    use anyhow::Context;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let write = |(path, texture): &(std::path::PathBuf, &unrealizer_core::ir::IrTexture)| {
        let png = unrealizer_core::export::encode_texture_png(texture)
            .context("failed to encode texture PNG")?;
        unrealizer_core::files::write_atomic(path, &png)
            .with_context(|| format!("failed to write {}", path.display()))
    };
    let threads = if ONE_THREAD.load(Ordering::Relaxed) {
        1
    } else {
        std::thread::available_parallelism().map_or(1, |n| n.get())
    }
    .min(textures.len());
    if threads < 2 {
        return textures.iter().try_for_each(write);
    }
    let next = AtomicUsize::new(0);
    let results: Vec<std::sync::Mutex<Option<anyhow::Error>>> = textures
        .iter()
        .map(|_| std::sync::Mutex::new(None))
        .collect();
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                let Some(item) = textures.get(i) else { break };
                if let Err(e) = write(item) {
                    *results[i].lock().unwrap() = Some(e);
                }
            });
        }
    });
    match results.into_iter().find_map(|r| r.into_inner().unwrap()) {
        Some(e) => Err(e),
        None => Ok(()),
    }
}
