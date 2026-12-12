// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Unreal Warfare v2227 characters saved at package version 106: skeletal
//! meshes in the legacy layout (mesh `Version` 1) and their animation sets.
//! Reads the owner's NAS archive in place and skips cleanly when it is not
//! mounted (or `UNREALIZER_TEST_ASSETS` is set empty, as in a clean checkout).

use std::path::PathBuf;

use unrealizer_core::assets::ue2;
use unrealizer_core::package::Package;

const ROOT: &str = "UNREAL/prototype-unpack-2026-12-11/uw-v2227/Animations";

fn nas(file: &str) -> Option<(Package, Vec<u8>)> {
    if std::env::var_os("UNREALIZER_TEST_ASSETS").is_some_and(|v| v.is_empty()) {
        return None;
    }
    let data = std::fs::read(unrealizer_core::test_support::archive_path(ROOT)?.join(file)).ok()?;
    let pkg = Package::parse(&data).expect("parse Unreal Warfare package");
    Some((pkg, data))
}

/// (package, mesh, render vertices, triangles, animations)
const V106: [(&str, &str, usize, usize, usize); 5] = [
    ("COGSniper.ukx", "CogSniperMesh", 2561, 2686, 52),
    ("COGSpecOps.ukx", "COGSpecOpsMesh", 2561, 2686, 52),
    (
        "GeistLankySoldiers.ukx",
        "GeistReanimatorMesh",
        2036,
        2502,
        40,
    ),
    ("GeistLankySoldiers.ukx", "GeistSpecOpsMesh", 2038, 2502, 40),
    ("GeistDeadeye.ukx", "GeistDeadeyeMesh", 2038, 2502, 40),
];

#[test]
fn package_v106_legacy_skeletal_meshes_read() {
    for (file, name, vertices, triangles, animations) in V106 {
        let Some((pkg, data)) = nas(file) else {
            return;
        };
        assert_eq!(pkg.header.version, 106, "{file}");
        let ch = ue2::read_character_named(&pkg, &data, Some(name))
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        let mesh = &ch.mesh;
        assert_eq!(mesh.vertices.len(), vertices, "{name}");
        assert_eq!(mesh.indices.len(), triangles * 3, "{name}");
        assert!(mesh
            .indices
            .iter()
            .all(|&i| (i as usize) < mesh.vertices.len()));
        assert_eq!(ch.skeleton.bones.len(), 68, "{name}");
        assert_eq!(ch.skeleton.bones[0].name, "pelvis");
        // Every vertex is skinned, to known bones, with weights summing to 1.
        for v in &mesh.vertices {
            assert!(!v.influences.is_empty(), "{name}");
            assert!(v.influences.iter().all(|i| (i.bone as usize) < 68));
            let sum: f32 = v.influences.iter().map(|i| i.weight).sum();
            assert!((sum - 1.0).abs() < 0.01, "{name}: weight sum {sum}");
        }
        // Material slots point at the imported skins.
        assert!(!mesh.materials.is_empty(), "{name}");
        assert!(mesh.materials.iter().all(|m| m.texture_ref < 0), "{name}");
        // A standing body: about 25 units tall by 24 across in mesh space.
        let (mut lo, mut hi) = ([f32::MAX; 3], [f32::MIN; 3]);
        for v in &mesh.vertices {
            for k in 0..3 {
                lo[k] = lo[k].min(v.position[k]);
                hi[k] = hi[k].max(v.position[k]);
            }
        }
        let mut size = [hi[0] - lo[0], hi[1] - lo[1], hi[2] - lo[2]];
        size.sort_by(|a, b| a.partial_cmp(b).unwrap());
        assert!(size[2] > 15.0 && size[2] < 40.0, "{name}: {size:?}");
        // The animation set in the same package loads and moves the bones.
        assert_eq!(ch.animations.len(), animations, "{name}");
        assert!(ch.animations.iter().any(|a| a.name == "Run"), "{name}");
        assert!(ch.animations.iter().all(|a| !a.tracks.is_empty()), "{name}");
    }
}

/// The package version 117 characters next to them keep reading as before.
#[test]
fn package_v117_neighbours_still_read() {
    for (file, meshes) in [
        ("COGStandardSoldiers.ukx", 1usize),
        ("COGHeavySoldiers.ukx", 1),
        ("GeistStandardSoldiers.ukx", 1),
        ("GeistHeavySoldiers.ukx", 1),
    ] {
        let Some((pkg, data)) = nas(file) else {
            return;
        };
        assert_eq!(pkg.header.version, 117, "{file}");
        let mut n = 0;
        for export in pkg.exports.iter().filter(|e| {
            unrealizer_core::assets::common::export_class_name(&pkg, e) == "SkeletalMesh"
        }) {
            let mesh = ue2::read_skeletal_mesh_export(&pkg, export, &data)
                .unwrap_or_else(|e| panic!("{file} {}: {e}", export.object_name));
            assert!(!mesh.vertices.is_empty(), "{}", export.object_name);
            assert!(!mesh.skeleton.bones.is_empty(), "{}", export.object_name);
            n += 1;
        }
        assert!(n >= meshes, "{file}");
    }
}
