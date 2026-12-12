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
