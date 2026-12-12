// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Pre-release Unreal 1 `Mesh` exports at package versions 35 and 45. Samples
//! come from a private archive (`UNREALIZER_ARCHIVE` + `UNREALIZER_ARCHIVE_MAP`);
//! the tests skip cleanly without it.

use unrealizer_core::assets::common::export_class_name;
use unrealizer_core::assets::ue1;
use unrealizer_core::package::Package;

fn sample(key: &str) -> Option<(Package, Vec<u8>)> {
    let path = unrealizer_core::test_support::archive_sample(key)?.path;
    let data = std::fs::read(path).ok()?;
    let pkg = Package::parse(&data).expect("parse pre-release package");
    Some((pkg, data))
}

/// Every `Mesh` export reads into a well-formed IR mesh; returns how many.
fn read_every_mesh(pkg: &Package, data: &[u8]) -> usize {
    let mut n = 0;
    for export in pkg
        .exports
        .iter()
        .filter(|e| export_class_name(pkg, e) == "Mesh")
    {
        let mesh = ue1::read_vertex_mesh_export(pkg, export, data)
            .unwrap_or_else(|e| panic!("{}: {e}", export.object_name));
        assert!(!mesh.vertices.is_empty(), "{}", export.object_name);
        assert_eq!(mesh.indices.len() % 3, 0);
        assert!(mesh
            .indices
            .iter()
            .all(|&i| (i as usize) < mesh.vertices.len()));
        for seq in &mesh.morph_sequences {
            assert!(
                seq.start_frame + seq.num_frames <= mesh.morph_targets.len() as u32 + 1,
                "{} {}",
                export.object_name,
                seq.name
            );
        }
        n += 1;
    }
    n
}

#[test]
fn ue1_v35_meshes_read() {
    let Some((pkg, data)) = sample("ue1-v35/a") else {
        return;
    };
    assert_eq!(pkg.header.version, 35);
    assert_eq!(read_every_mesh(&pkg, &data), 257);

    let female = ue1::find_vertex_mesh(&pkg, Some("Female")).unwrap();
    let mesh = ue1::read_vertex_mesh_export(&pkg, female, &data).unwrap();
    assert_eq!(mesh.morph_targets.len(), 497); // 498 frames
    assert_eq!(mesh.morph_sequences.len(), 22);
    assert!(mesh.morph_sequences.iter().any(|s| s.name == "Walk"));
    // Upright after RotOrigin: taller (Z) than wide.
    let (mut lo, mut hi) = ([f32::MAX; 3], [f32::MIN; 3]);
    for v in &mesh.vertices {
        for k in 0..3 {
            lo[k] = lo[k].min(v.position[k]);
            hi[k] = hi[k].max(v.position[k]);
        }
    }
    assert!(hi[2] - lo[2] > hi[0] - lo[0] && hi[2] - lo[2] > hi[1] - lo[1]);

    let Some((engine, edata)) = sample("ue1-v35/engine") else {
        return;
    };
    assert_eq!(read_every_mesh(&engine, &edata), 19);
}

#[test]
fn ue1_v45_meshes_read() {
    let Some((pkg, data)) = sample("ue1-v45/a") else {
        return;
    };
    assert_eq!(pkg.header.version, 45);
    assert_eq!(read_every_mesh(&pkg, &data), 329);
}
