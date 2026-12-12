// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! 1995 "Unreal Resource" files: the September 1995 monster tech demo (the
//! only one with models) and the November / December 1995 level builds.
//! Reads the owner's NAS archive in place and skips cleanly when it is not
//! mounted (or `UNREALIZER_TEST_ASSETS` is set empty, as in a clean checkout).

use std::path::PathBuf;

use unrealizer_core::assets::ue1::unreal_resource::{
    type_name, ResourceFile, RES_MESH, RES_TEXTURE,
};
use unrealizer_core::assets::ue1::{is_loose_model_path, load_loose_asset};

const ROOT: &str = "UNREAL/prototype-unpack-2026-12-11";
const MONSTER: &str = "u1-1995-monster-tech-demo/ROR-UNRM.RAR_x";

fn nas(rel: &str) -> Option<PathBuf> {
    if std::env::var_os("UNREALIZER_TEST_ASSETS").is_some_and(|v| v.is_empty()) {
        return None;
    }
    let path = unrealizer_core::test_support::archive_path(ROOT)?.join(rel);
    path.is_file().then_some(path)
}

fn count(file: &ResourceFile, kind: &str) -> usize {
    file.resources
        .iter()
        .filter(|r| type_name(r.type_id) == kind)
        .count()
}

#[test]
fn monster_demo_models_read_with_skins() {
    let Some(path) = nas(&format!("{MONSTER}/UNREAL.UNR")) else {
        eprintln!("skip: 1995 monster tech demo not mounted");
        return;
    };
    assert!(is_loose_model_path(&path));
    let data = std::fs::read(&path).unwrap();
    let file = ResourceFile::parse(&data).unwrap();
    assert_eq!(file.resources.len(), 102);
    assert_eq!(count(&file, "Unknown"), 0);
    let meshes: Vec<&str> = file.of_type(RES_MESH).map(|m| m.name.as_str()).collect();
    assert_eq!(meshes, ["Dragon", "Woman", "Gargoyle", "Wizard"]);

    // (mesh, triangles, frames, skins, numbered sequences)
    let want = [
        ("Dragon", 420, 135, ["JDragon1", "JDragon2"], 2),
        ("Woman", 394, 108, ["JWoman1", "JWoman2"], 2),
        ("Gargoyle", 462, 58, ["DGargoyle", "JDragon2"], 2),
        ("Wizard", 374, 1, ["JWizard1", "JWizard2"], 0),
    ];
    for (name, tris, frames, skins, seqs) in want {
        let model = load_loose_asset(&path, Some(name)).unwrap();
        let mesh = &model.mesh;
        assert_eq!(mesh.name, name);
        assert_eq!(mesh.indices.len(), tris * 3, "{name}");
        assert_eq!(mesh.morph_targets.len() + 1, frames, "{name}");
        assert!(mesh
            .indices
            .iter()
            .all(|&i| (i as usize) < mesh.vertices.len()));
        let numbered = mesh
            .morph_sequences
            .iter()
            .filter(|s| s.name.starts_with("Seq"))
            .count();
        assert_eq!(numbered, seqs, "{name}");
        for seq in &mesh.morph_sequences {
            assert!(seq.start_frame + seq.num_frames <= frames as u32, "{name}");
        }
        let got: Vec<&str> = model
            .slot_textures
            .iter()
            .flatten()
            .map(|t| t.name.trim_end_matches("_Masked"))
            .collect();
        let mut got = got;
        got.sort_unstable(); // a masked slot repeats its skin
        got.dedup();
        assert_eq!(got, skins, "{name}");
        for t in model.slot_textures.iter().flatten() {
            assert_eq!((t.width, t.height), (256, 256));
            // Coloured by GRAPHICS.UNR's palette, not the grey fallback.
            let (pixels, _) = t.mips[0].pixels.as_chunks::<4>();
            assert!(pixels.iter().any(|p| p[0] != p[1] || p[1] != p[2]));
        }
        // Mesh-map scale applied: a creature a few hundred units across.
        let (lo, hi) = mesh
            .vertices
            .iter()
            .fold((f32::MAX, f32::MIN), |(lo, hi), v| {
                (lo.min(v.position[2]), hi.max(v.position[2]))
            });
        assert!(
            (20.0..400.0).contains(&(hi - lo)),
            "{name} height {}",
            hi - lo
        );
    }
    // The mesh map's name works too.
    assert_eq!(
        load_loose_asset(&path, Some("RedDragon"))
            .unwrap()
            .mesh
            .name,
        "Dragon"
    );
}

#[test]
fn every_1995_resource_file_lists_and_only_the_monster_demo_has_meshes() {
    // (file, resources, textures, meshes)
    let cases = [
        (format!("{MONSTER}/GRAPHICS.UNR"), 19, 9, 0),
        (format!("{MONSTER}/UNREAL.UNR"), 102, 15, 4),
        ("u1-1995-11-23/expanded/UNREAL.UNR".into(), 196, 8, 0),
        ("u1-1995-11-23/expanded/BIGLEVEL.UNR".into(), 196, 8, 0),
        ("u1-1995-11-23/expanded/GRAPHICS.UNR".into(), 21, 10, 0),
        ("u1-1995-12-05/carved/0012_0011f15a.bin".into(), 21, 10, 0),
        ("u1-1995-12-05/carved/0017_00188323.bin".into(), 255, 29, 0),
        ("u1-1995-12-05/carved/0023_00238dc6.bin".into(), 314, 24, 0),
        ("u1-1995-12-05/carved/0025_002ab70a.bin".into(), 150, 20, 0),
        ("u1-1995-12-05/carved/0027_0033704b.bin".into(), 378, 26, 0),
    ];
    for (rel, resources, textures, meshes) in cases {
        let Some(path) = nas(&rel) else {
            eprintln!("skip: {rel} not mounted");
            continue;
        };
        let data = std::fs::read(&path).unwrap();
        let file = ResourceFile::parse(&data).unwrap_or_else(|e| panic!("{rel}: {e}"));
        assert_eq!(file.resources.len(), resources, "{rel}");
        assert_eq!(count(&file, "Mesh"), meshes, "{rel}");
        assert_eq!(count(&file, "Unknown"), 0, "{rel}");
        let mut decoded = 0;
        for tex in file.of_type(RES_TEXTURE) {
            let t = file
                .texture(&data, tex, None)
                .unwrap_or_else(|e| panic!("{rel} {}: {e}", tex.name));
            assert_eq!(t.mips[0].pixels.len() as u32, t.width * t.height * 4);
            decoded += 1;
        }
        assert_eq!(decoded, textures, "{rel}");
    }
}
