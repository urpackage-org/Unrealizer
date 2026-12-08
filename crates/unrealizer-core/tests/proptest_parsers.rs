// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Property-based invariants for filename sanitizers, package headers, and texture decoders.

use std::path::Path;

use proptest::prelude::*;
use unrealizer_core::archive::sanitize_archive_path;
use unrealizer_core::codecs::texture::{decode, TextureFormat};
use unrealizer_core::export::gltf::sanitize_file_stem;
use unrealizer_core::test_support::fuzz;

const FORBIDDEN_STEM_CHARS: &[char] =
    &['/', '\\', '\0', ':', '#', '?', '%', '<', '>', '"', '|', '*'];
const DOS_RESERVED: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

proptest! {
    #![proptest_config(ProptestConfig {
        failure_persistence: None,
        cases: 128,
        ..ProptestConfig::default()
    })]

    #[test]
    fn sanitize_file_stem_never_emits_unsafe_components(raw in ".*") {
        let stem = sanitize_file_stem(&raw, "fallback");
        prop_assert!(!stem.is_empty());
        prop_assert!(!stem.contains(".."));
        prop_assert!(!stem.chars().any(|c| FORBIDDEN_STEM_CHARS.contains(&c) || c.is_control() || c.is_whitespace()));
        let head = stem.split('.').next().unwrap_or("").to_ascii_uppercase();
        prop_assert!(!DOS_RESERVED.contains(&head.as_str()), "reserved head {head} in {stem}");
    }

    #[test]
    fn sanitize_archive_path_never_escapes_root(raw in ".*") {
        if let Some(clean) = sanitize_archive_path(&raw) {
            prop_assert!(!clean.is_empty());
            prop_assert!(!clean.starts_with('/'));
            prop_assert!(!clean.contains('\\'));
            prop_assert!(!Path::new(&clean).is_absolute());
            for seg in clean.split('/') {
                prop_assert!(!seg.is_empty() && seg != "." && seg != "..");
                prop_assert!(!seg.contains(':'));
            }
        }
    }

    #[test]
    fn arbitrary_bytes_never_panic_package_and_container_readers(
        bytes in proptest::collection::vec(any::<u8>(), 0..=4096)
    ) {
        fuzz::package(&bytes);
        fuzz::containers(&bytes);
    }

    #[test]
    fn arbitrary_texture_payloads_never_panic(
        fmt_idx in 0usize..15,
        w in 0u32..=64,
        h in 0u32..=64,
        bytes in proptest::collection::vec(any::<u8>(), 0..=2048),
    ) {
        let formats = [
            TextureFormat::G8,
            TextureFormat::Rgb8,
            TextureFormat::Rgba8,
            TextureFormat::Bgra8,
            TextureFormat::V8U8,
            TextureFormat::FloatRgba,
            TextureFormat::Dxt1,
            TextureFormat::Dxt3,
            TextureFormat::Dxt5,
            TextureFormat::Bc4,
            TextureFormat::Bc5,
            TextureFormat::Bc6h { signed: false },
            TextureFormat::Bc7,
            TextureFormat::Etc2Rgba8,
            TextureFormat::Astc { block_width: 4, block_height: 4 },
        ];
        let _ = decode(formats[fmt_idx], &bytes, w, h);
    }
}
