// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Earliest UE3 (Nov 2004 v469 source drop content, package v180..=183).
//! Samples live on the NAS archive or under `test-assets/ue3-v469/`;
//! the tests skip when neither is present.

use unrealizer_core::convert::character::load_ue3_closure;
use unrealizer_core::ir::closure::CharacterSource;
use unrealizer_core::package::Package;

const NAS: &str = "UNREAL/prototype-unpack-2026-12-11/ue3-v469/UnrealEngine3v469";

fn sample(rel: &str) -> Option<Vec<u8>> {
    let local = unrealizer_core::test_support::test_asset(
        env!("CARGO_MANIFEST_DIR"),
        &format!("ue3-v469/{rel}"),
    );
    let path =
        local.or_else(|| unrealizer_core::test_support::archive_path(NAS).map(|r| r.join(rel)))?;
    std::fs::read(path).ok()
}

fn closure(rel: &str, mesh: &str) -> Option<unrealizer_core::ir::closure::CharacterClosure> {
    let bytes = sample(rel)?;
    let pkg = Package::parse(&bytes).unwrap();
    assert!(pkg.header.is_early_ue3_proto(), "{rel}");
    let src = CharacterSource::Ue3Package {
        path: rel.into(),
        package_name: rel.into(),
        object_name: Some(mesh.into()),
    };
    Some(load_ue3_closure(src, &pkg, &bytes, Some(mesh)).unwrap())
}

#[test]
fn v469_skeletal_meshes_read_with_textures() {
    #[rustfmt::skip]
    let cases = [
        ("DemoGame/Content/Packages/Geist_Wretch.upk", "Wretch", 2055, 93, 0),
        ("DemoGame/Content/Packages/COG_Grunt.upk", "COG_Grunt_AMesh", 2938, 96, 84),
        ("UTGame/Content/Characters/Sobek.upk", "S_Characters_Sobek_Model_Body", 2199, 55, 160),
        ("UTGame/Content/Characters/Sobek.upk", "S_Characters_Sobek_Model_Head", 229, 55, 160),
        ("UTGame/Content/TempPackages/COG_Grunt_Jetpack.upk", "COG_Grunt_Jetpack_AMesh", 1041, 3, 0),
    ];
    for (rel, mesh, verts, bones, anims) in cases {
        let Some(c) = closure(rel, mesh) else { return };
        let m = &c.character.mesh;
        eprintln!(
            "{mesh}: {} verts, {} tris, {} bones, {} anims, textures {:?}",
            m.vertices.len(),
            m.indices.len() / 3,
            c.character.skeleton.bones.len(),
            c.character.animations.len(),
            c.textures
                .iter()
                .map(|t| t.as_ref().map(|t| (t.name.clone(), t.width)))
                .collect::<Vec<_>>()
        );
        assert_eq!(m.vertices.len(), verts, "{mesh}");
        assert_eq!(c.character.skeleton.bones.len(), bones, "{mesh}");
        assert_eq!(c.character.animations.len(), anims, "{mesh}");
        assert!(c.character.animations.iter().all(|a| !a.tracks.is_empty()));
        assert!(c.textures.iter().all(Option::is_some), "{mesh} textures");
        assert!(
            m.vertices.iter().all(|v| !v.influences.is_empty()),
            "{mesh} weights"
        );
    }
}
