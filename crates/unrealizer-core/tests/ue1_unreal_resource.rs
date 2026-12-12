// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! "Unreal Resource" files, the container used before packages: one set with
//! models and several level builds. Samples come from a private archive
//! (`UNREALIZER_ARCHIVE` + `UNREALIZER_ARCHIVE_MAP`); the tests skip cleanly
//! without it.

use std::path::PathBuf;

use unrealizer_core::assets::ue1::unreal_resource::{
    type_name, ResourceFile, RES_MESH, RES_TEXTURE,
};
use unrealizer_core::assets::ue1::{is_loose_model_path, load_loose_asset};

/// A sample file; `file` selects a member when the key maps to a folder.
fn sample(key: &str, file: Option<&str>) -> Option<PathBuf> {
    let path = unrealizer_core::test_support::archive_sample(key)?.path;
    let path = file.map_or(path.clone(), |f| path.join(f));
    path.is_file().then_some(path)
}

fn count(file: &ResourceFile, kind: &str) -> usize {
    file.resources
        .iter()
        .filter(|r| type_name(r.type_id) == kind)
        .count()
}

#[test]
fn models_read_with_skins() {
    let Some(path) = sample("unrealres-1/models", Some("UNREAL.UNR")) else {
        eprintln!("skip: unrealres-1/models not available");
        return;
    };
    assert!(is_loose_model_path(&path));
    let data = std::fs::read(&path).unwrap();
    let file = ResourceFile::parse(&data).unwrap();
    assert_eq!(file.resources.len(), 102);
    assert_eq!(count(&file, "Unknown"), 0);
    let meshes: Vec<String> = file.of_type(RES_MESH).map(|m| m.name.clone()).collect();
    assert_eq!(meshes.len(), 4);

    // (mesh index, triangles, frames, distinct skins, numbered sequences)
    let want = [
        (0, 420, 135, 2, 2),
        (1, 394, 108, 2, 2),
        (2, 462, 58, 2, 2),
        (3, 374, 1, 2, 0),
    ];
    for (index, tris, frames, skins, seqs) in want {
        let name = meshes[index].as_str();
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
        assert_eq!(got.len(), skins, "{name}");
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
    // The mesh map's alias (named by the archive map) works too.
    let alias =
        unrealizer_core::test_support::archive_sample("unrealres-1/models").and_then(|s| s.asset);
    if let Some(alias) = alias {
        assert_eq!(
            load_loose_asset(&path, Some(&alias)).unwrap().mesh.name,
            meshes[0]
        );
    }
}

#[test]
fn every_resource_file_lists_and_only_the_model_set_has_meshes() {
    // (key, member, resources, textures, meshes)
    let cases = [
        ("unrealres-1/models", Some("GRAPHICS.UNR"), 19, 9, 0),
        ("unrealres-1/models", Some("UNREAL.UNR"), 102, 15, 4),
        ("unrealres-1/level-1", None, 196, 8, 0),
        ("unrealres-1/level-2", None, 196, 8, 0),
        ("unrealres-1/level-3", None, 21, 10, 0),
        ("unrealres-1/carved-1", None, 21, 10, 0),
        ("unrealres-1/carved-2", None, 255, 29, 0),
        ("unrealres-1/carved-3", None, 314, 24, 0),
        ("unrealres-1/carved-4", None, 150, 20, 0),
        ("unrealres-1/carved-5", None, 378, 26, 0),
    ];
    for (key, member, resources, textures, meshes) in cases {
        let rel = format!("{key} {}", member.unwrap_or(""));
        let Some(path) = sample(key, member) else {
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
