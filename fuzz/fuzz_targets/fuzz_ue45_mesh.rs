#![no_main]

use libfuzzer_sys::fuzz_target;
use unrealizer_core::assets::ue45::{skeletal_mesh, static_mesh, texture};
use unrealizer_core::package::{EngineGeneration, Package};

fuzz_target!(|data: &[u8]| {
    let Ok(pkg) = Package::parse(data) else {
        return;
    };
    if !matches!(
        pkg.header.generation,
        EngineGeneration::Ue4 | EngineGeneration::Ue5
    ) {
        return;
    }
    for export in pkg.exports.iter().take(8) {
        let _ = skeletal_mesh::read_skeletal_mesh(&pkg, export, data, None);
        let _ = static_mesh::read_static_mesh(&pkg, export, data, None);
        let _ = texture::read_texture(&pkg, export, data, None);
    }
});
