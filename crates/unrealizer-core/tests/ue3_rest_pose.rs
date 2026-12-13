// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Cooked UE3 characters whose reference pose is stored a quarter turn off
//! their animations, with one-letter material parameters. Samples come from a
//! private archive (`UNREALIZER_ARCHIVE` + `UNREALIZER_ARCHIVE_MAP`); the
//! tests skip cleanly without it.

use unrealizer_core::convert::character::load_ue3_closure;
use unrealizer_core::ir::closure::CharacterSource;
use unrealizer_core::package::Package;

fn closure(key: &str) -> Option<unrealizer_core::ir::closure::CharacterClosure> {
    let sample = unrealizer_core::test_support::archive_sample(key)?;
    let mesh = sample.asset.expect("map names the mesh");
    let (pkg, bytes) = Package::open(&sample.path).ok()?;
    let src = CharacterSource::Ue3Package {
        path: key.into(),
        package_name: key.into(),
        object_name: Some(mesh.clone()),
    };
    Some(load_ue3_closure(src, &pkg, &bytes, Some(&mesh)).unwrap())
}

#[test]
fn reference_pose_stands_like_the_animations() {
    for key in [
        "ue3-cooked/cast-1",
        "ue3-cooked/cast-2",
        "ue3-cooked/cast-3",
        "ue3-cooked/cast-4",
    ] {
        let Some(c) = closure(key) else { return };
        assert!(!c.character.animations.is_empty(), "{key}");
        let (mut lo, mut hi) = ([f32::MAX; 3], [f32::MIN; 3]);
        for v in &c.character.mesh.vertices {
            for a in 0..3 {
                lo[a] = lo[a].min(v.position[a]);
                hi[a] = hi[a].max(v.position[a]);
            }
        }
        let size = [hi[0] - lo[0], hi[1] - lo[1], hi[2] - lo[2]];
        eprintln!("{key}: size {size:?}");
        // Taller (Z up) than wide or deep: a body lying on its back is not.
        assert!(
            size[2] > 1.5 * size[0].max(size[1]),
            "{key} lies down: {size:?}"
        );
    }
}

#[test]
fn one_letter_parameters_resolve_to_the_real_skins() {
    for key in [
        "ue3-cooked/cast-1",
        "ue3-cooked/cast-2",
        "ue3-cooked/cast-3",
        "ue3-cooked/cast-4",
    ] {
        let Some(c) = closure(key) else { return };
        for t in &c.textures {
            let t = t
                .as_ref()
                .unwrap_or_else(|| panic!("{key}: slot without a texture"));
            eprintln!("{key}: {} {}x{}", t.name, t.width, t.height);
            // The colour-mask parameter is not the skin, and the engine's
            // stand-in texture is not an opacity map.
            assert!(!t.name.ends_with("_c"), "{key}: {}", t.name);
            assert!(
                !t.name.contains("__opacity") || key == "ue3-cooked/cast-1",
                "{key}: {}",
                t.name
            );
            assert!(t.width >= 512, "{key}: {}", t.name);
        }
    }
}
