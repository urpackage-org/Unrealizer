// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Uncooked (editor) UE4.12 assets from Epic's Infiltrator demo, as shipped in
//! its UE4.26 project: SkeletalMesh LOD0 with editor-only data, and texture
//! sources (ZLIB bulk holding a PNG). Read from `UNREALIZER_INFILTRATOR` (the
//! project's `Content/Character`) or from a private archive
//! (`UNREALIZER_ARCHIVE` + `UNREALIZER_ARCHIVE_MAP`, key `ue4-editor/character`);
//! skipped when neither is present.

use std::path::PathBuf;
use unrealizer_core::assets::common::export_class_name;
use unrealizer_core::assets::ue45::{skeletal_mesh::read_skeletal_mesh, texture::read_texture};
use unrealizer_core::package::Package;

fn sample(rel: &str) -> Option<PathBuf> {
    let root = std::env::var_os("UNREALIZER_INFILTRATOR")
        .map(PathBuf::from)
        .or_else(|| {
            unrealizer_core::test_support::archive_sample("ue4-editor/character").map(|s| s.path)
        })?;
    let p = root.join(rel);
    p.is_file().then_some(p)
}

fn open(rel: &str, class: &str) -> Option<(Package, Vec<u8>, usize)> {
    let p = sample(rel)?;
    let (pkg, data) = Package::open(&p).unwrap();
    let i = pkg
        .exports
        .iter()
        .position(|e| export_class_name(&pkg, e) == class)
        .unwrap();
    Some((pkg, data, i))
}

#[test]
fn infiltrator_skeletal_meshes_read_lod0() {
    // (package, vertices, triangles, bones)
    let cases = [
        (
            "Infil1/Infil1_Proto/Mesh/SK_Infil1_Proto.uasset",
            35185,
            62550,
            61,
        ),
        (
            "Infil1/Infil1_Redshirt/Mesh/Infil1_Redshirt_SK.uasset",
            29675,
            52044,
            129,
        ),
        (
            "Infil1/Infil1_Redshirt/Mesh/Infil1_Redshirt_Gun_SK.uasset",
            42861,
            70055,
            129,
        ),
        (
            "Infil1/DPW_Robot/Mesh/DPW_Robot_Export.uasset",
            36788,
            56518,
            74,
        ),
        ("CAR/Mesh/CAR_Export.uasset", 61231, 91948, 234),
    ];
    for (rel, verts, tris, bones) in cases {
        let Some((pkg, data, i)) = open(rel, "SkeletalMesh") else {
            eprintln!("skip: {rel} not found");
            continue;
        };
        let m = read_skeletal_mesh(&pkg, &pkg.exports[i], &data, None).unwrap();
        assert_eq!(
            (
                m.vertices.len(),
                m.indices.len() / 3,
                m.skeleton.bones.len()
            ),
            (verts, tris, bones),
            "{rel}"
        );
        assert!(m.indices.iter().all(|&x| (x as usize) < m.vertices.len()));
        for v in &m.vertices {
            let s: f32 = v.influences.iter().map(|i| i.weight).sum();
            assert!((s - 1.0).abs() < 0.01, "{rel}: weights sum {s}");
        }
        // Upright: Z-up character taller than it is deep.
        let z = m.vertices.iter().map(|v| v.position[2]);
        let (lo, hi) = z.fold((f32::MAX, f32::MIN), |(a, b), z| (a.min(z), b.max(z)));
        assert!(hi - lo > 50.0, "{rel}: height {}", hi - lo);
    }
}

#[test]
fn infiltrator_texture_source_png_decodes_with_natural_colour() {
    let Some((pkg, data, i)) = open("CAR/Textures/Head_Diffuse.uasset", "Texture2D") else {
        eprintln!("skip: Head_Diffuse not found");
        return;
    };
    let t = read_texture(&pkg, &pkg.exports[i], &data, None).unwrap();
    assert_eq!((t.width, t.height), (2048, 2048));
    // Skin: red outweighs blue once the BGRA PNG is swapped back.
    let px = &t.mips[0].pixels;
    let (r, b) = px
        .as_chunks::<4>()
        .0
        .iter()
        .fold((0u64, 0u64), |(r, b), p| (r + p[0] as u64, b + p[2] as u64));
    assert!(r > b, "red {r} <= blue {b}");
}

#[test]
fn infiltrator_morph_targets_read_for_the_mesh_that_has_them() {
    let Some((pkg, data, i)) = open("CAR/Mesh/CAR_Export.uasset", "SkeletalMesh") else {
        eprintln!("skip: CAR_Export not found");
        return;
    };
    let m = read_skeletal_mesh(&pkg, &pkg.exports[i], &data, None).unwrap();
    let names: Vec<&str> = m.morph_targets.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(
        names,
        [
            "Eybrows_Geo_Furrow_L",
            "Eybrows_Geo_Furrow_R",
            "Head_Geo_Furrow_L",
            "Head_Geo_Furrow_R"
        ]
    );
    for t in &m.morph_targets {
        assert_eq!(t.position_deltas.len(), m.vertices.len());
        let moved = t
            .position_deltas
            .iter()
            .filter(|d| d.iter().any(|c| c.abs() > 1e-4))
            .count();
        // A brow furrow: a few hundred face vertices, each by under 2 units.
        assert!((50..5000).contains(&moved), "{}: {moved} moved", t.name);
        let far = t
            .position_deltas
            .iter()
            .flatten()
            .fold(0f32, |a, c| a.max(c.abs()));
        assert!(far < 2.0, "{}: {far}", t.name);
    }
    // A mesh package without MorphTarget exports has none.
    let (pkg, data, i) = open(
        "Infil1/DPW_Robot/Mesh/DPW_Robot_Export.uasset",
        "SkeletalMesh",
    )
    .unwrap();
    let m = read_skeletal_mesh(&pkg, &pkg.exports[i], &data, None).unwrap();
    assert!(m.morph_targets.is_empty());
}

#[test]
fn infiltrator_mesh_finds_the_animations_of_its_skeleton() {
    use unrealizer_core::convert::character::{load_ue45_closure, UE45_AUTO_ANIMATIONS};
    use unrealizer_core::ir::closure::CharacterSource;
    let Some(path) = sample("Infil1/DPW_Robot/Mesh/DPW_Robot_Export.uasset") else {
        eprintln!("skip: DPW_Robot_Export not found");
        return;
    };
    let src = CharacterSource::Ue45Package {
        path: "mesh".into(),
        package_name: "mesh".into(),
        object_name: None,
    };
    let c = load_ue45_closure(src, &path, None).unwrap();
    let anims = &c.character.animations;
    assert_eq!(anims.len(), UE45_AUTO_ANIMATIONS);
    for a in anims {
        assert!(a.num_frames > 1 && !a.tracks.is_empty(), "{}", a.name);
        let bones = c.character.skeleton.bones.len();
        assert!(a.tracks.iter().all(|t| t.bone < bones));
    }
    assert!(anims.iter().any(|a| a.tracks.len() > 10));
}
