// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Pre-release Unreal 1 `Mesh` exports: 0.88 (Nov 1997, `v35`) and the
//! March 1998 dev build (`v45`). Reads the owner's NAS archive in place and
//! skips cleanly when it is not mounted (or `UNREALIZER_TEST_ASSETS` is set
//! empty, as in a clean checkout).

use std::path::PathBuf;

use unrealizer_core::assets::common::export_class_name;
use unrealizer_core::assets::ue1;
use unrealizer_core::package::Package;

const ROOT: &str = "UNREAL/unpacked-installers/01-unreal-1995-1998";
const U088: &str =
    "ia-unreal-1997-11-18-88/Unreal_1997_11_18_88/Unreal_1997_11_18_88_nested/app/System";
const MARCH98: &str = "datadungeon-unreal_1998/distributions/unsorted/u1/U1/Unreal Dev files/Unreal_Dev_Misc_nested/March1998/UnrealI.u";

fn nas(rel: &str) -> Option<(Package, Vec<u8>)> {
    if std::env::var_os("UNREALIZER_TEST_ASSETS").is_some_and(|v| v.is_empty()) {
        return None;
    }
    let path = unrealizer_core::test_support::archive_path(ROOT)?.join(rel);
    let data = std::fs::read(&path).ok()?;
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
fn unreal_088_v35_meshes_read() {
    let Some((pkg, data)) = nas(&format!("{U088}/UnrealI.u")) else {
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

    let Some((engine, edata)) = nas(&format!("{U088}/Engine.u")) else {
        return;
    };
    assert_eq!(read_every_mesh(&engine, &edata), 19);
}

#[test]
fn unreal_march_1998_v45_meshes_read() {
    let Some((pkg, data)) = nas(MARCH98) else {
        return;
    };
    assert_eq!(pkg.header.version, 45);
    assert_eq!(read_every_mesh(&pkg, &data), 329);
}
