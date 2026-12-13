// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Earliest UE3 packages (versions 180..=183). Samples come from a private
//! archive (`UNREALIZER_ARCHIVE` + `UNREALIZER_ARCHIVE_MAP`); the tests skip
//! cleanly without it.

use unrealizer_core::convert::character::load_ue3_closure;
use unrealizer_core::ir::closure::CharacterSource;
use unrealizer_core::package::Package;

fn closure(key: &str) -> Option<unrealizer_core::ir::closure::CharacterClosure> {
    let sample = unrealizer_core::test_support::archive_sample(key)?;
    let mesh = sample.asset.expect("map names the mesh");
    let bytes = std::fs::read(&sample.path).ok()?;
    let pkg = Package::parse(&bytes).unwrap();
    assert!(pkg.header.is_early_ue3_proto(), "{key}");
    let src = CharacterSource::Ue3Package {
        path: key.into(),
        package_name: key.into(),
        object_name: Some(mesh.clone()),
    };
    Some(load_ue3_closure(src, &pkg, &bytes, Some(&mesh)).unwrap())
}

#[test]
fn early_ue3_skeletal_meshes_read_with_textures() {
    // (key, vertices, bones, animations)
    let cases = [
        ("ue3-v180/mesh-1", 2055, 93, 0),
        ("ue3-v180/mesh-2", 2938, 96, 84),
        ("ue3-v180/mesh-3", 2199, 55, 160),
        ("ue3-v180/mesh-4", 229, 55, 160),
        ("ue3-v180/mesh-5", 1041, 3, 0),
    ];
    for (key, verts, bones, anims) in cases {
        let Some(c) = closure(key) else { return };
        let m = &c.character.mesh;
        eprintln!(
            "{key}: {} verts, {} tris, {} bones, {} anims, textures {:?}",
            m.vertices.len(),
            m.indices.len() / 3,
            c.character.skeleton.bones.len(),
            c.character.animations.len(),
            c.textures
                .iter()
                .map(|t| t.as_ref().map(|t| (t.name.clone(), t.width)))
                .collect::<Vec<_>>()
        );
        assert_eq!(m.vertices.len(), verts, "{key}");
        assert_eq!(c.character.skeleton.bones.len(), bones, "{key}");
        assert_eq!(c.character.animations.len(), anims, "{key}");
        assert!(c.character.animations.iter().all(|a| !a.tracks.is_empty()));
        assert!(c.textures.iter().all(Option::is_some), "{key} textures");
        assert!(
            m.vertices.iter().all(|v| !v.influences.is_empty()),
            "{key} weights"
        );
    }
}

#[test]
fn early_ue3_head_stands_up_through_the_body_placement() {
    // The head shares the body's skeleton but stores no `RotOrigin`; the
    // engine draws it as a child of the body, so it takes the body's.
    let (Some(body), Some(head), Some(pack)) = (
        closure("ue3-v180/mesh-3"),
        closure("ue3-v180/mesh-4"),
        closure("ue3-v180/mesh-5"),
    ) else {
        return;
    };
    let body = body.character.mesh.legacy_placement.unwrap();
    assert!(body.upright_rotator().is_some());
    assert_eq!(head.character.mesh.legacy_placement, Some(body));
    // An attachment on its own skeleton, alone in its package, keeps its own.
    let pack = pack.character.mesh.legacy_placement.unwrap();
    assert_eq!(pack.upright_rotator(), None);
}
