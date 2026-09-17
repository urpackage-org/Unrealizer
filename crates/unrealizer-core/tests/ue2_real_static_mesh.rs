//! Real UT2004 StaticMesh packages copied from ~/Projects/Unreal.

use unrealizer_core::assets::ue2;
use unrealizer_core::export::{fbx, gltf};
use unrealizer_core::package::Package;

fn asset(name: &str) -> Vec<u8> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../test-assets/ue2")
        .join(name);
    std::fs::read(&path).unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()))
}

#[test]
fn exports_real_ut2004_effect_meshes_to_gltf() {
    let bytes = asset("EffectMeshes.usx");
    let pkg = Package::parse(&bytes).expect("parse EffectMeshes.usx");
    assert_eq!(pkg.header.version, 126);
    let mesh = ue2::read_static_mesh(&pkg, &bytes).expect("read static mesh");
    assert!(
        mesh.vertices.len() >= 4,
        "got {} verts",
        mesh.vertices.len()
    );
    assert!(!mesh.indices.is_empty());
    let doc = gltf::export_mesh(&mesh, "EffectMeshes.bin").expect("gltf");
    assert_eq!(doc.stats.vertex_count, mesh.vertices.len());
    assert!(!doc.json.contains("\"skins\""));
}

#[test]
fn exports_real_ut2004_general_static_to_fbx() {
    let bytes = asset("GeneralStatic.usx");
    let pkg = Package::parse(&bytes).expect("parse GeneralStatic.usx");
    let mesh = ue2::read_static_mesh(&pkg, &bytes).expect("read static mesh");
    let fbx = fbx::export_mesh(&mesh).expect("fbx");
    assert!(fbx.starts_with("; FBX 7.4.0 project file"));
    assert!(fbx.contains("Vertices"));
}
