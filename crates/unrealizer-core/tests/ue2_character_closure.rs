//! Phase A: load a named UT2004 character closure from HumanFemaleA.ukx.

use unrealizer_core::convert::character::load_ue2_closure;
use unrealizer_core::ir::closure::CharacterSource;
use unrealizer_core::package::Package;

fn human_female() -> Vec<u8> {
    let path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-assets/HumanFemaleA.ukx");
    std::fs::read(&path).unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()))
}

#[test]
fn loads_named_merc_female_a_closure() {
    let bytes = human_female();
    let pkg = Package::parse(&bytes).expect("parse HumanFemaleA.ukx");
    let closure = load_ue2_closure(
        CharacterSource::Ue2Package {
            path: "HumanFemaleA.ukx".into(),
            package_name: "HumanFemaleA".into(),
            object_name: Some("MercFemaleA".into()),
        },
        &pkg,
        &bytes,
        Some("MercFemaleA"),
        &[],
    )
    .expect("load closure");

    assert_eq!(closure.character.name, "MercFemaleA");
    assert!(
        closure.character.skeleton.bone_count() >= 20,
        "bones {}",
        closure.character.skeleton.bone_count()
    );
    assert!(
        closure.character.animations.len() >= 80,
        "anims {}",
        closure.character.animations.len()
    );
    assert!(
        !closure.character.mesh.materials.is_empty(),
        "expected material slots"
    );
    assert_eq!(
        closure.textures.len(),
        closure.character.mesh.materials.len()
    );
    assert_eq!(
        closure.materials.len(),
        closure.character.mesh.materials.len()
    );
    assert!(
        closure
            .manifest
            .entries
            .iter()
            .any(|e| e.source_name == "MercFemaleA"),
        "manifest missing mesh"
    );
    assert!(
        closure
            .manifest
            .entries
            .iter()
            .any(|e| e.source_class.eq_ignore_ascii_case("MeshAnimation")),
        "manifest missing animation"
    );
    let slot_tex: Vec<&str> = closure
        .materials
        .iter()
        .flatten()
        .flat_map(|m| m.texture_refs.iter().map(String::as_str))
        .collect();
    assert!(
        slot_tex.iter().any(|n| *n == "MercFemaleABodyA"),
        "slot texture names: {slot_tex:?}"
    );
    assert!(
        slot_tex.iter().any(|n| *n == "MercFemaleAHeadA"),
        "slot texture names: {slot_tex:?}"
    );
    assert!(
        closure.textures.iter().all(|t| t.is_none()),
        "skins live in PlayerSkins.utx, not the .ukx"
    );
}

#[test]
fn resolves_skin_textures_when_player_skins_is_present() {
    let skins_path = std::path::Path::new(env!("HOME"))
        .join("Projects/Unreal/Unreal Tournament 2004/Textures/PlayerSkins.utx");
    if !skins_path.is_file() {
        return;
    }
    let mesh_bytes = human_female();
    let mesh_pkg = Package::parse(&mesh_bytes).unwrap();
    let skin_bytes = std::fs::read(&skins_path).unwrap();
    let skin_pkg = Package::parse(&skin_bytes).expect("parse PlayerSkins.utx");
    let closure = load_ue2_closure(
        CharacterSource::Ue2Package {
            path: "HumanFemaleA.ukx".into(),
            package_name: "HumanFemaleA".into(),
            object_name: Some("MercFemaleA".into()),
        },
        &mesh_pkg,
        &mesh_bytes,
        Some("MercFemaleA"),
        &[(&skin_pkg, skin_bytes.as_slice())],
    )
    .unwrap();
    assert_eq!(
        closure.textures.len(),
        closure.character.mesh.materials.len()
    );
    let resolved: Vec<&str> = closure
        .textures
        .iter()
        .flatten()
        .map(|t| t.name.as_str())
        .collect();
    assert!(
        resolved.iter().any(|n| *n == "MercFemaleABodyA"),
        "resolved skins: {resolved:?}"
    );
    assert!(
        resolved.iter().any(|n| *n == "MercFemaleAHeadA"),
        "resolved skins: {resolved:?}"
    );
}
