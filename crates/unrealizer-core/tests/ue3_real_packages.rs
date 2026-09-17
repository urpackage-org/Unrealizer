//! Stage 02: parse a real UT3 package so the UE3 texture path can be
//! reached. `CH_Krall_Cine.upk` is a cinematic character package: it has
//! no inline `Texture2D` exports (skins are `Texture2DComposite` plus
//! imported textures from other packages).

use unrealizer_core::package::{EngineGeneration, Package};

fn krall_cine() -> Vec<u8> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../test-assets/CH_Krall_Cine.upk");
    std::fs::read(&path).unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()))
}

#[test]
fn parses_real_ut3_package_tables() {
    let bytes = krall_cine();
    let pkg = Package::parse(&bytes).expect("parse CH_Krall_Cine.upk");
    assert_eq!(pkg.header.generation, EngineGeneration::Ue3);
    assert_eq!(pkg.header.version, 512);
    assert_eq!(pkg.names.len(), 261);
    assert_eq!(pkg.imports.len(), 27);
    assert_eq!(pkg.exports.len(), 59);
    assert!(pkg.names.iter().any(|n| n.name == "AnimSequence"));
    assert!(pkg
        .exports
        .iter()
        .any(|e| e.object_name == "SK_CH_Krall_Cine_Male01"));
    assert!(pkg.imports.iter().any(|i| i.class_name == "Texture2D"));
}
