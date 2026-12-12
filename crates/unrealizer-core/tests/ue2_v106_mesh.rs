// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! UE2 package version 106 skeletal meshes in the legacy mesh `Version` 1
//! layout, with their animation sets. Samples come from a private archive
//! (`UNREALIZER_ARCHIVE` + `UNREALIZER_ARCHIVE_MAP`); the tests skip cleanly
//! without it.

use unrealizer_core::assets::ue2;
use unrealizer_core::package::Package;

/// Load the package behind `key`, plus the mesh name the map attaches to it.
fn sample(key: &str) -> Option<(Package, Vec<u8>, Option<String>)> {
    let s = unrealizer_core::test_support::archive_sample(key)?;
    let data = std::fs::read(s.path).ok()?;
    let pkg = Package::parse(&data).expect("parse package");
    Some((pkg, data, s.asset))
}

/// (key, render vertices, triangles, animations)
const V106: [(&str, usize, usize, usize); 5] = [
    ("ue2-v106/mesh-1", 2561, 2686, 52),
    ("ue2-v106/mesh-2", 2561, 2686, 52),
    ("ue2-v106/mesh-3", 2036, 2502, 40),
    ("ue2-v106/mesh-4", 2038, 2502, 40),
    ("ue2-v106/mesh-5", 2038, 2502, 40),
];

#[test]
fn package_v106_legacy_skeletal_meshes_read() {
    for (file, vertices, triangles, animations) in V106 {
        let Some((pkg, data, name)) = sample(file) else {
            return;
        };
        let name = name.as_deref().expect("map names the mesh");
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
        ("ue2-v117/mesh-1", 1usize),
        ("ue2-v117/mesh-2", 1),
        ("ue2-v117/mesh-3", 1),
        ("ue2-v117/mesh-4", 1),
    ] {
        let Some((pkg, data, _)) = sample(file) else {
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
