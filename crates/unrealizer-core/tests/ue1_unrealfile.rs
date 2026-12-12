// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! 1997 Unreal alpha "Unrealfile" packages (0.864v - 0.874d, file versions
//! 23 - 30): every `Mesh` and `Texture` object reads. Reads the owner's NAS
//! archive in place and skips cleanly when it is not mounted (or
//! `UNREALIZER_TEST_ASSETS` is set empty, as in a clean checkout).

use std::path::PathBuf;

use unrealizer_core::assets::common::{export_class_name, object_name};
use unrealizer_core::assets::ue1;
use unrealizer_core::package::unrealfile::UNREALFILE_TAG;
use unrealizer_core::package::{ObjectRef, Package};

const ROOT: &str =
    "UNREAL/unpacked-installers/01-unreal-1995-1998/datadungeon-unreal_1998/distributions";
const V0864: &str = "1997-05-24_microsoft_windows_v0.864v_prototype/unreal0864v/app";
const V0866: &str =
    "1997-06-17_microsoft_windows_v0.866q_prototype/repacks/0.866q_17-6-1997/Unreal0866q_nested/app";
const V0871: &str =
    "1997-08-03_microsoft_windows_v0.871d_prototype/0.871d_3-8-1997/Unreal0871d_nested/app";
const V0874: &str =
    "1997-09-08_microsoft_windows_v0.874d_prototype/0.874d_8-9-1997/Unreal0874d_nested/app";
const MAY16: &str = "unsorted/u1/U1/Unreal 1997.05.16. Alpha Build";
const MAY22: &str = "unsorted/u1/U1/Unreal 1997.05.22. Alpha Build/maps/TestMaps864n_nested";
const JUNE26: &str =
    "unsorted/u1/U1/Unreal 1997.06.26. Alpha Build/MileStone5Customl_nested/Unreal";

fn nas(rel: &str) -> Option<(Package, Vec<u8>)> {
    if std::env::var_os("UNREALIZER_TEST_ASSETS").is_some_and(|v| v.is_empty()) {
        return None;
    }
    let path = unrealizer_core::test_support::archive_path(ROOT)?.join(rel);
    let data = std::fs::read(&path).ok()?;
    let pkg = Package::parse(&data).expect("parse Unrealfile package");
    assert_eq!(pkg.header.tag, UNREALFILE_TAG);
    Some((pkg, data))
}

/// Every `Mesh` and `Texture` object reads into well-formed IR; returns
/// `(file version, meshes, textures)`.
fn read_everything(rel: &str) -> Option<(i32, usize, usize)> {
    let (pkg, data) = nas(rel)?;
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
        // 0.874d also uses procedural `FireTexture`s.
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
fn read_tree(dir: &str) -> Option<(usize, usize, usize)> {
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
    let root = unrealizer_core::test_support::archive_path(ROOT)?;
    let mut files = Vec::new();
    walk(&root.join(dir), &mut files);
    let mut totals = (0, 0, 0);
    for path in files {
        let mut magic = [0u8; 11];
        let is_unrealfile = std::fs::File::open(&path)
            .and_then(|mut f| std::io::Read::read_exact(&mut f, &mut magic))
            .is_ok_and(|()| &magic == b"Unrealfile\x1a");
        if !is_unrealfile {
            continue;
        }
        let rel = path.strip_prefix(&root).unwrap().to_str().unwrap();
        let (_, meshes, textures) = read_everything(rel)?;
        totals = (totals.0 + 1, totals.1 + meshes, totals.2 + textures);
    }
    (totals.0 > 0).then_some(totals)
}

#[test]
fn unreal_0864v_v23_reads() {
    let Some(counts) = read_everything(&format!("{V0864}/System/Unreal.ucx")) else {
        return;
    };
    assert_eq!(counts, (23, 60, 71));

    let (pkg, data) = nas(&format!("{V0864}/System/Unreal.ucx")).unwrap();
    let krall = ue1::find_vertex_mesh(&pkg, Some("Krall")).unwrap();
    let mesh = ue1::read_vertex_mesh_export(&pkg, krall, &data).unwrap();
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
    // Texture slot 1 is the Texture named Krall, 256x256 with 9 mips; slot 0
    // is empty (the engine draws it with the actor's `Skin`).
    let slot = |index| mesh.materials.iter().find(|m| m.skin_index == index);
    let skin = ObjectRef::from_raw(slot(1).unwrap().texture_ref);
    assert_eq!(object_name(&pkg, skin), "Krall");
    assert_eq!(slot(0).unwrap().texture_ref, 0);
    let texture = pkg.texture_by_name("Krall", &data).unwrap();
    assert_eq!((texture.width, texture.height), (256, 256));
    assert_eq!(texture.mips.len(), 9);

    // Maps and the texture packages embed their own copies of the meshes.
    assert_eq!(read_tree(V0864), Some((6, 91, 160)));
}

#[test]
fn unreal_0866q_and_alpha_builds_v23_read() {
    for (dir, expected) in [
        (V0866, (4, 120, 162)),
        (MAY16, (40, 518, 1037)),
        (MAY22, (4, 32, 81)),
        (JUNE26, (4, 65, 108)),
    ] {
        let Some(counts) = read_tree(dir) else {
            return;
        };
        assert_eq!(counts, expected, "{dir}");
    }
}

#[test]
fn unreal_0871d_v25_reads() {
    let file = format!("{V0871}/System/Unreal.ucx");
    let Some(counts) = read_everything(&file) else {
        return;
    };
    assert_eq!(counts, (25, 133, 135));
    assert_eq!(read_tree(V0871), Some((8, 387, 587)));
}

#[test]
fn unreal_0874d_v25_v27_v30_read() {
    for (file, expected) in [
        ("System/Unreal.ucx", (30, 217, 173)),
        ("Textures/SBase.utx", (25, 0, 17)), // v25 with the v27 headers
        ("Maps/Break.unr", (27, 120, 88)),
    ] {
        let Some(counts) = read_everything(&format!("{V0874}/{file}")) else {
            return;
        };
        assert_eq!(counts, expected, "{file}");
    }
    assert_eq!(read_tree(V0874), Some((9, 751, 593)));

    let (pkg, data) = nas(&format!("{V0874}/System/Unreal.ucx")).unwrap();
    let nali = ue1::find_vertex_mesh(&pkg, Some("Nali")).unwrap();
    let mesh = ue1::read_vertex_mesh_export(&pkg, nali, &data).unwrap();
    assert_eq!(mesh.morph_targets.len(), 410); // 411 frames
    assert_eq!(mesh.morph_sequences.len(), 14);
    let skin = mesh.materials.iter().find(|m| m.skin_index == 1).unwrap();
    let skin = ObjectRef::from_raw(skin.texture_ref);
    assert_eq!(object_name(&pkg, skin), "JNali1");
    assert!(pkg.texture_by_name("JNali1", &data).is_ok());
}
