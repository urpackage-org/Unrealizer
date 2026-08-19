//! End-to-end validation of the UE1 package parser against real shipped
//! game files in `test-assets/ue1/`: a code package (`.u`), a map (`.unr`),
//! a texture package (`.utx`), a sound package (`.uax`), and a music module
//! (`.umx`).
//!
//! Unlike the synthetic fixtures, these exercise the parser against bytes
//! written by the actual Unreal engine: version 60/61 (null-terminated names,
//! pre-68 heritage tail) and version 68 (compact-index FStrings, GUID +
//! generations).

use unrealizer_core::assets::ue1;
use unrealizer_core::export::png;
use unrealizer_core::package::{EngineGeneration, Package};

fn asset(name: &str) -> Vec<u8> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../test-assets/ue1")
        .join(name);
    std::fs::read(&path).unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()))
}

struct Expectation {
    file: &'static str,
    version: i32,
    names: usize,
    exports: usize,
    imports: usize,
    has_guid: bool,
    first_name: &'static str,
}

#[test]
fn parses_real_ue1_packages() {
    let cases = [
        Expectation {
            file: "UPak.u",
            version: 68,
            names: 2628,
            exports: 3339,
            imports: 1042,
            has_guid: true,
            first_name: "None",
        },
        Expectation {
            file: "Chizra.unr",
            version: 60,
            names: 18847,
            exports: 18739,
            imports: 332,
            has_guid: false,
            first_name: "None",
        },
        Expectation {
            file: "Male1Skins.utx",
            version: 61,
            names: 32,
            exports: 14,
            imports: 3,
            has_guid: false,
            first_name: "None",
        },
        Expectation {
            file: "AmbOutside.uax",
            version: 61,
            names: 95,
            exports: 87,
            imports: 4,
            has_guid: false,
            first_name: "None",
        },
        Expectation {
            file: "Chizra1.umx",
            version: 61,
            names: 8,
            exports: 1,
            imports: 2,
            has_guid: false,
            // Tracker-module packages don't use the usual "None" name 0.
            first_name: "s3m",
        },
    ];

    for case in cases {
        let bytes = asset(case.file);
        let pkg = Package::parse(&bytes)
            .unwrap_or_else(|e| panic!("{}: failed to parse: {e}", case.file));

        assert_eq!(pkg.header.generation, EngineGeneration::Ue1, "{}", case.file);
        assert_eq!(pkg.header.version, case.version, "{}", case.file);
        assert_eq!(pkg.names.len(), case.names, "{}", case.file);
        assert_eq!(pkg.exports.len(), case.exports, "{}", case.file);
        assert_eq!(pkg.imports.len(), case.imports, "{}", case.file);
        assert_eq!(pkg.header.guid.is_some(), case.has_guid, "{}", case.file);
        assert!(!pkg.reverse_bytes, "{}", case.file);

        assert_eq!(pkg.names[0].name, case.first_name, "{}", case.file);
    }
}

#[test]
fn real_ue1_package_exports_resolve_names() {
    // Male1Skins.utx is a texture package: its exports are UTexture/UPalette
    // objects whose names come from the (null-terminated) name table.
    let pkg = Package::parse(&asset("Male1Skins.utx")).unwrap();

    // Every export's object name must resolve to a non-empty name-table entry.
    for export in &pkg.exports {
        assert!(!export.object_name.is_empty());
    }

    // Every import references a class name and class package present in the
    // name table.
    for import in &pkg.imports {
        assert!(!import.class_name.is_empty());
        assert!(!import.class_package.is_empty());
        assert!(!import.object_name.is_empty());
    }
}

#[test]
fn reads_real_ue1_p8_texture_from_male1skins() {
    // Male1Skins.utx ships 7 UPalette + 7 UTexture exports; the first Texture
    // export is `t_blue`, a 256x256 P8 texture with a full mip chain.
    let bytes = asset("Male1Skins.utx");
    let pkg = Package::parse(&bytes).expect("parse Male1Skins.utx");
    let texture = ue1::read_texture(&pkg, &bytes).expect("read texture");

    assert_eq!(texture.name, "t_blue");
    assert_eq!(texture.width, 256);
    assert_eq!(texture.height, 256);
    // 256 -> 1 across 9 levels (256,128,64,32,16,8,4,2,1).
    assert_eq!(texture.mips.len(), 9);

    let mip = texture.base().unwrap();
    assert_eq!(mip.width, 256);
    assert_eq!(mip.height, 256);
    assert_eq!(mip.pixels.len(), 256 * 256 * 4);

    // The palette is real skin data, so the decoded base mip must contain
    // non-transparent, non-uniform pixels (guards against a decode that
    // silently reads garbage indices or an all-zero palette).
    assert!(mip.pixels.iter().any(|&p| p != 0), "all-zero pixels");
    assert!(mip.pixels.chunks_exact(4).any(|px| px[3] != 0), "fully transparent");
    let first = &mip.pixels[..4];
    assert!(mip.pixels.chunks_exact(4).any(|px| px != first), "uniform image");
}

#[test]
fn exports_real_ue1_texture_to_png_and_round_trips() {
    let bytes = asset("Male1Skins.utx");
    let pkg = Package::parse(&bytes).expect("parse Male1Skins.utx");
    let texture = ue1::read_texture(&pkg, &bytes).expect("read texture");

    let png_bytes = png::encode_texture_png(&texture).expect("encode PNG");
    assert_eq!(
        &png_bytes[..8],
        &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]
    );

    let (width, height, pixels) = png::decode_png_rgba(&png_bytes).expect("decode PNG");
    assert_eq!((width, height), (256, 256));
    assert_eq!(pixels, texture.base().unwrap().pixels);
}
