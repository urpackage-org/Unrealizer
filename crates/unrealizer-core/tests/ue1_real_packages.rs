//! End-to-end validation of the UE1 package parser against real shipped
//! game files in `test-assets/ue1/`: a code package (`.u`), a map (`.unr`),
//! a texture package (`.utx`), a sound package (`.uax`), and a music module
//! (`.umx`).
//!
//! Unlike the synthetic fixtures, these exercise the parser against bytes
//! written by the actual Unreal engine: version 60/61 (null-terminated names,
//! pre-68 heritage tail) and version 68 (compact-index FStrings, GUID +
//! generations).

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
