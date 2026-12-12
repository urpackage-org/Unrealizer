// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Shared helpers for optional real-game sample tests.
//!
//! Public clones exclude `test-assets/` so no copyrighted game files ship in
//! the repository. Set `UNREALIZER_TEST_ASSETS` to a local sample directory to
//! run the real-package tests, or leave it unset when `test-assets/` is absent
//! to skip them cleanly.

use std::path::{Path, PathBuf};

/// Locate the real-game test-assets root, if present.
///
/// If `UNREALIZER_TEST_ASSETS` is set, only that directory is checked (so an
/// empty or nonexistent value simulates a clean checkout without `test-assets/`).
pub fn test_assets_dir(manifest_dir: &str) -> Option<PathBuf> {
    if let Some(raw) = std::env::var_os("UNREALIZER_TEST_ASSETS") {
        if raw.is_empty() {
            return None;
        }
        let path = PathBuf::from(raw);
        return path.exists().then_some(path);
    }
    let fallback = Path::new(manifest_dir).join("../../test-assets");
    fallback.exists().then_some(fallback)
}

/// Locate a single file or subdirectory under the test-assets root.
pub fn test_asset(manifest_dir: &str, rel: &str) -> Option<PathBuf> {
    let candidate = test_assets_dir(manifest_dir)?.join(rel);
    candidate.exists().then_some(candidate)
}

/// Locate a file or folder in a local archive of original game builds.
///
/// Prototype and pre-release builds are too large (and not ours) to copy into
/// `test-assets/`, so their tests read an archive in place. Set
/// `UNREALIZER_ARCHIVE` to the archive root, or link it at
/// `test-assets/archive`; the tests skip cleanly when neither exists.
pub fn archive_path(rel: &str) -> Option<PathBuf> {
    let root = match std::env::var_os("UNREALIZER_ARCHIVE") {
        Some(raw) if raw.is_empty() => return None,
        Some(raw) => PathBuf::from(raw),
        None => Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-assets/archive"),
    };
    let candidate = root.join(rel);
    candidate.exists().then_some(candidate)
}

/// A sample resolved through the private archive map.
#[derive(Debug, Clone)]
pub struct ArchiveSample {
    /// Existing file or folder inside the archive root.
    pub path: PathBuf,
    /// Optional export/asset name the map attaches to the sample.
    pub asset: Option<String>,
}

type ArchiveMap = std::collections::HashMap<String, (String, Option<String>)>;

/// Parse the archive map: `{ "key": "rel/path" }` or
/// `{ "key": { "path": "rel/path", "asset": "Name" } }`.
fn parse_archive_map(text: &str) -> ArchiveMap {
    let Ok(serde_json::Value::Object(obj)) = serde_json::from_str::<serde_json::Value>(text) else {
        return ArchiveMap::new();
    };
    let mut map = ArchiveMap::new();
    for (key, value) in obj {
        match value {
            serde_json::Value::String(path) => {
                map.insert(key, (path, None));
            }
            serde_json::Value::Object(o) => {
                if let Some(path) = o.get("path").and_then(|p| p.as_str()) {
                    let asset = o.get("asset").and_then(|a| a.as_str()).map(str::to_owned);
                    map.insert(key, (path.to_owned(), asset));
                }
            }
            _ => {}
        }
    }
    map
}

fn archive_map() -> &'static ArchiveMap {
    static MAP: std::sync::OnceLock<ArchiveMap> = std::sync::OnceLock::new();
    MAP.get_or_init(|| {
        let path = match std::env::var_os("UNREALIZER_ARCHIVE_MAP") {
            Some(raw) if raw.is_empty() => return ArchiveMap::new(),
            Some(raw) => PathBuf::from(raw),
            None => {
                Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-assets/archive-map.json")
            }
        };
        std::fs::read_to_string(path)
            .map(|text| parse_archive_map(&text))
            .unwrap_or_default()
    })
}

/// Resolve a neutral sample key (such as `ue2-v106/mesh-1`) through the
/// private archive map.
///
/// The map is a local JSON file that is never part of the public repository:
/// it names the real files in the archive. Set `UNREALIZER_ARCHIVE_MAP` to
/// its path, or place it at `test-assets/archive-map.json`. Returns `None`
/// (so the test skips) when the map, the key or the file is missing, or when
/// `UNREALIZER_TEST_ASSETS` or `UNREALIZER_ARCHIVE` is set empty.
pub fn archive_sample(key: &str) -> Option<ArchiveSample> {
    if std::env::var_os("UNREALIZER_TEST_ASSETS").is_some_and(|v| v.is_empty()) {
        return None;
    }
    let (rel, asset) = archive_map().get(key)?;
    Some(ArchiveSample {
        path: archive_path(rel)?,
        asset: asset.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::parse_archive_map;

    #[test]
    fn archive_map_accepts_both_entry_forms() {
        let map = parse_archive_map(r#"{"a":"x/y","b":{"path":"z","asset":"N"},"c":3}"#);
        assert_eq!(map["a"], ("x/y".to_owned(), None));
        assert_eq!(map["b"], ("z".to_owned(), Some("N".to_owned())));
        assert!(!map.contains_key("c"));
        assert!(parse_archive_map("not json").is_empty());
    }
}

/// Fuzzing entry points, shared by the cargo-fuzz targets in `fuzz/` and the
/// stable `fuzz_smoke` test. Each one feeds arbitrary bytes through the same
/// readers the CLI uses. The contract: any input returns, none panics.
pub mod fuzz {
    use crate::assets::{level, sound, texture, ue1, ue2, ue3};
    use crate::package::{EngineGeneration, Package};

    /// Parse a package, then run every asset reader that applies to its
    /// engine generation: textures, sounds, meshes and the level.
    pub fn package(data: &[u8]) {
        let Ok(pkg) = Package::parse(data) else {
            return;
        };
        let _ = crate::diagnose::export_kinds(&pkg);
        let _ = crate::diagnose::dependencies(&pkg);
        let _ = texture::read_all_textures(&pkg, data);
        for i in sound::sound_exports(&pkg) {
            let _ = sound::read_sound_export(&pkg, i, data, None);
        }
        match pkg.header.generation {
            EngineGeneration::Ue1 => {
                let _ = ue1::read_skeletal_mesh(&pkg, data);
                let _ = level::read_level(&pkg, data);
            }
            EngineGeneration::Ue2 => {
                let _ = ue2::read_skeletal_mesh(&pkg, data);
                let _ = ue2::read_static_mesh(&pkg, data);
                let _ = level::read_level(&pkg, data);
            }
            EngineGeneration::Ue3 => {
                let _ = ue3::read_skeletal_mesh(&pkg, data);
                let _ = ue3::level::read_level(&pkg, data);
            }
            EngineGeneration::Ue4 | EngineGeneration::Ue5 => {}
        }
    }

    /// Containers and loose console files: UMOD, Golem, linear-load
    /// streams, PVR textures, ADX/AICA/WAV sounds and `.uz2`.
    pub fn containers(data: &[u8]) {
        let _ = crate::archive::umod::read_umod(data);
        let _ = crate::assets::golem::GolemFile::parse(data);
        let _ = crate::assets::linear::inspect_linear(data);
        let _ = crate::assets::linear::decompress_linear(data);
        let _ = crate::codecs::texture::pvr::decode_pvr(data);
        let _ = crate::codecs::audio::adx_to_wav(data);
        let _ = crate::codecs::audio::decode_aica_wav(data);
        let _ = crate::codecs::audio::parse_wav(data);
        let _ = crate::compression::uz2::decompress(data);
    }
}
