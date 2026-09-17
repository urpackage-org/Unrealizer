//! Real UT3 Texture2D package. Tables parse; cooked payload decode is still
//! open (`table index 32 out of range` on BlueDefense).

use unrealizer_core::package::{EngineGeneration, Package};

#[test]
fn lists_real_ut3_texture2d_exports() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../test-assets/ue3/EnvyEditorResources.upk");
    let bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    let pkg = Package::parse(&bytes).expect("parse EnvyEditorResources.upk");
    assert_eq!(pkg.header.generation, EngineGeneration::Ue3);
    assert_eq!(pkg.header.version, 512);
    let names: Vec<_> = pkg.exports.iter().map(|e| e.object_name.as_str()).collect();
    assert_eq!(
        names,
        [
            "BlueDefense",
            "DefensePoint",
            "RedDefense",
            "S_Player_Blue",
            "S_Player_Red"
        ]
    );
}
