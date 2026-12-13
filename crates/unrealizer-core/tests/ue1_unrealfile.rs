// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Early "Unrealfile" packages (file versions 23 - 30): every `Mesh` and
//! `Texture` object reads. Samples come from a private archive
//! (`UNREALIZER_ARCHIVE` + `UNREALIZER_ARCHIVE_MAP`); the tests skip cleanly
//! without it.

use std::path::PathBuf;

use unrealizer_core::assets::common::{export_class_name, object_name};
use unrealizer_core::assets::ue1;
use unrealizer_core::package::unrealfile::UNREALFILE_TAG;
use unrealizer_core::package::{ObjectRef, Package};

fn load(path: &std::path::Path) -> Option<(Package, Vec<u8>)> {
    let data = std::fs::read(path).ok()?;
    let pkg = Package::parse(&data).expect("parse Unrealfile package");
    assert_eq!(pkg.header.tag, UNREALFILE_TAG);
    Some((pkg, data))
}

fn sample(key: &str) -> Option<(Package, Vec<u8>)> {
    load(&unrealizer_core::test_support::archive_sample(key)?.path)
}

/// Every `Mesh` and `Texture` object reads into well-formed IR; returns
/// `(file version, meshes, textures)`.
fn read_everything(path: &std::path::Path) -> Option<(i32, usize, usize)> {
    let rel = path.file_name()?.to_str()?;
    let (pkg, data) = load(path)?;
    let of_class = |class: &'static str| {
        let pkg = &pkg;
        pkg.exports
            .iter()
            .filter(move |e| export_class_name(pkg, e) == class)
    };
    let mut meshes = 0;
    for export in of_class("Mesh") {
        let mesh = ue1::read_vertex_mesh_export(&pkg, export, &data)
            .unwrap_or_else(|e| panic!("{rel} {}: {e}", export.object_name));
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
        // Every skin slot points at a texture of this file (or nothing);
        // later files also use procedural `FireTexture`s.
        for slot in &mesh.materials {
            if let ObjectRef::Export(i) = ObjectRef::from_raw(slot.texture_ref) {
                assert!(export_class_name(&pkg, &pkg.exports[i as usize]).ends_with("Texture"));
            }
        }
        meshes += 1;
    }
    let mut textures = 0;
    for export in of_class("Texture") {
        let texture = ue1::read_texture_export(&pkg, export, &data)
            .unwrap_or_else(|e| panic!("{rel} {}: {e}", export.object_name));
        assert!(texture.width > 0 && texture.height > 0);
        assert!(texture.mips[0].pixels.chunks(4).all(|p| p[3] == 255));
        textures += 1;
    }
    Some((pkg.header.version, meshes, textures))
}

/// Read every Unrealfile under `dir` (any extension); returns
/// `(files, meshes, textures)`.
fn read_tree(key: &str) -> Option<(usize, usize, usize)> {
    fn walk(dir: &std::path::Path, out: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, out);
            } else {
                out.push(path);
            }
        }
    }
    let root = unrealizer_core::test_support::archive_sample(key)?.path;
    let mut files = Vec::new();
    walk(&root, &mut files);
    let mut totals = (0, 0, 0);
    for path in files {
        let mut magic = [0u8; 11];
        let is_unrealfile = std::fs::File::open(&path)
            .and_then(|mut f| std::io::Read::read_exact(&mut f, &mut magic))
            .is_ok_and(|()| &magic == b"Unrealfile\x1a");
        if !is_unrealfile {
            continue;
        }
        let (_, meshes, textures) = read_everything(&path)?;
        totals = (totals.0 + 1, totals.1 + meshes, totals.2 + textures);
    }
    (totals.0 > 0).then_some(totals)
}

#[test]
fn unrealfile_v23_reads() {
    let Some(s) = unrealizer_core::test_support::archive_sample("unrealfile-v23/ucx") else {
        return;
    };
    let name = s.asset.expect("map names the mesh");
    let Some(counts) = read_everything(&s.path) else {
        return;
    };
    assert_eq!(counts, (23, 60, 71));

    let (pkg, data) = sample("unrealfile-v23/ucx").unwrap();
    let mesh_export = ue1::find_vertex_mesh(&pkg, Some(&name)).unwrap();
    let mesh = ue1::read_vertex_mesh_export(&pkg, mesh_export, &data).unwrap();
    assert_eq!(mesh.morph_targets.len(), 427); // 428 frames
    assert_eq!(mesh.morph_sequences.len(), 20);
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
    // Texture slot 1 is the Texture named like the mesh, 256x256 with 9 mips; slot 0
    // is empty in the file and takes the mesh's only skin.
    let slot = |index| mesh.materials.iter().find(|m| m.skin_index == index);
    let skin = ObjectRef::from_raw(slot(1).unwrap().texture_ref);
    assert_eq!(object_name(&pkg, skin), name);
    assert_eq!(slot(0).unwrap().texture_ref, slot(1).unwrap().texture_ref);
    let texture = pkg.texture_by_name(&name, &data).unwrap();
    assert_eq!((texture.width, texture.height), (256, 256));
    assert_eq!(texture.mips.len(), 9);

    // Maps and the texture packages embed their own copies of the meshes.
    assert_eq!(read_tree("unrealfile-v23/tree"), Some((6, 91, 160)));
}

#[test]
fn unrealfile_v23_trees_read() {
    for (key, expected) in [
        ("unrealfile-v23/tree-2", (4, 120, 162)),
        ("unrealfile-v23/tree-3", (40, 518, 1037)),
        ("unrealfile-v23/tree-4", (4, 32, 81)),
        ("unrealfile-v23/tree-5", (4, 65, 108)),
    ] {
        let Some(counts) = read_tree(key) else {
            return;
        };
        assert_eq!(counts, expected, "{key}");
    }
}

#[test]
fn unrealfile_v25_reads() {
    let Some(s) = unrealizer_core::test_support::archive_sample("unrealfile-v25/ucx") else {
        return;
    };
    let Some(counts) = read_everything(&s.path) else {
        return;
    };
    assert_eq!(counts, (25, 133, 135));
    assert_eq!(read_tree("unrealfile-v25/tree"), Some((8, 387, 587)));
}

#[test]
fn unrealfile_v25_v27_v30_read() {
    for (key, expected) in [
        ("unrealfile-v30/ucx", (30, 217, 173)),
        ("unrealfile-v25/utx", (25, 0, 17)), // v25 with the v27 headers
        ("unrealfile-v27/unr", (27, 120, 88)),
    ] {
        let Some(s) = unrealizer_core::test_support::archive_sample(key) else {
            return;
        };
        let Some(counts) = read_everything(&s.path) else {
            return;
        };
        assert_eq!(counts, expected, "{key}");
    }
    assert_eq!(read_tree("unrealfile-v30/tree"), Some((9, 751, 593)));

    let Some(s) = unrealizer_core::test_support::archive_sample("unrealfile-v30/ucx") else {
        return;
    };
    let name = s.asset.expect("map names the mesh");
    let (pkg, data) = sample("unrealfile-v30/ucx").unwrap();
    let mesh_export = ue1::find_vertex_mesh(&pkg, Some(&name)).unwrap();
    let mesh = ue1::read_vertex_mesh_export(&pkg, mesh_export, &data).unwrap();
    assert_eq!(mesh.morph_targets.len(), 410); // 411 frames
    assert_eq!(mesh.morph_sequences.len(), 14);
    let skin = mesh.materials.iter().find(|m| m.skin_index == 1).unwrap();
    let skin = ObjectRef::from_raw(skin.texture_ref);
    let skin_name = object_name(&pkg, skin);
    assert!(pkg.texture_by_name(&skin_name, &data).is_ok());
}
