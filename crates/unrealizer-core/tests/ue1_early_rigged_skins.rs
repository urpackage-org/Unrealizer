// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Skins of rigged meshes in early UE2-era packages (package versions 69, 83
//! and 94) and of loose ActorX models beside their class scripts. Samples
//! come from a private archive (`UNREALIZER_ARCHIVE` +
//! `UNREALIZER_ARCHIVE_MAP`); the tests skip cleanly without it.

use unrealizer_core::convert::character::load_ue1_skeletal_closure;
use unrealizer_core::ir::closure::CharacterSource;
use unrealizer_core::ir::CharacterClosure;
use unrealizer_core::package::Package;

/// The closure of the mesh the map names for `key`, searched the way the CLI
/// does (folders next to the package).
fn closure(key: &str) -> Option<CharacterClosure> {
    let s = unrealizer_core::test_support::archive_sample(key)?;
    let name = s.asset.as_deref().expect("map names the mesh");
    let (pkg, data) = Package::open(&s.path).expect("parse package");
    let dirs = unrealizer_core::convert::map::default_search_dirs(&s.path, &[]);
    let src = CharacterSource::Ue1Package {
        path: s.path.display().to_string(),
        package_name: "Sample".into(),
        object_name: Some(name.into()),
    };
    Some(
        load_ue1_skeletal_closure(src, &pkg, &data, Some(name), &[], &dirs)
            .unwrap_or_else(|e| panic!("{key}: {e}")),
    )
}

/// True when some pixel of the slot's base mip is not black.
fn has_pixels(c: &CharacterClosure, slot: usize) -> bool {
    let mip = &c.textures[slot].as_ref().expect("skin").mips[0];
    mip.pixels
        .as_chunks::<4>()
        .0
        .iter()
        .any(|p| p[..3] != [0, 0, 0])
}

#[test]
fn v83_skins_stored_only_as_compressed_mips_have_pixels() {
    // The plain mip of these skins is a zero-filled placeholder; the pixels
    // are in the compressed copy.
    for (key, slots) in [
        ("ue1-v83/rigged-1", 3),
        ("ue1-v83/rigged-2", 4),
        ("ue1-v83/rigged-3", 5),
    ] {
        let Some(c) = closure(key) else {
            return;
        };
        assert_eq!(c.textures.len(), slots, "{key}");
        for slot in 0..slots {
            assert!(has_pixels(&c, slot), "{key} slot {slot} is black");
        }
    }
}

#[test]
fn v83_mesh_skin_imported_from_the_script_package_resolves() {
    let Some(c) = closure("ue1-v83/shared-skin") else {
        return;
    };
    // The one slot points at an import: a texture of the game's script package.
    assert_eq!(c.textures.len(), 1);
    assert!(c.character.mesh.materials[0].texture_ref < 0);
    assert!(has_pixels(&c, 0));
}

#[test]
fn v94_critters_take_the_skin_their_class_script_assigns() {
    for key in ["ue2-v94/critter-1", "ue2-v94/critter-2"] {
        let Some(c) = closure(key) else {
            return;
        };
        // The class sets `Skins[0]` in code; the mesh keeps no texture list.
        let mesh = &c.character.mesh;
        assert!(mesh.materials.iter().all(|m| m.texture_ref == 0), "{key}");
        let slot0 = mesh.materials.iter().position(|m| m.skin_index == 0);
        let slot0 = slot0.expect("a slot drawing texture 0");
        assert!(has_pixels(&c, slot0), "{key}");
    }
}

#[test]
fn loose_psk_takes_the_skins_of_its_class_script() {
    let Some(s) = unrealizer_core::test_support::archive_sample("ue1-v69/loose-psk") else {
        return;
    };
    let ch = unrealizer_core::assets::psk::load_psk_character(&s.path, None, &[]).expect("psk");
    let found = unrealizer_core::assets::ue1::psk_script_skins(&s.path, &ch.mesh);
    // Seven material slots share four skins, by the script's slot numbers:
    // 0 and 5, 1 and 2, 3 and 4 are pairs; 6 has its own.
    assert_eq!(found.len(), 7);
    let name_of = |slot: i32| {
        let i = ch.mesh.materials.iter().position(|m| m.skin_index == slot);
        found[i.expect("slot")].as_ref().expect("skin").name.clone()
    };
    for (a, b) in [(0, 5), (1, 2), (3, 4)] {
        assert_eq!(name_of(a), name_of(b), "slots {a} and {b}");
    }
    let mut distinct: Vec<String> = (0..7).map(name_of).collect();
    distinct.sort();
    distinct.dedup();
    assert_eq!(distinct.len(), 4);
}
