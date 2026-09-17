//! Synthetic package builders shared by crate tests and the CLI crate.
//!
//! These match the generic (non-licensee) layouts the parsers implement.
//! Keep them in one place so a table-layout fix cannot drift across
//! `package_robustness`, `synthetic_packages`, and `unrealizer-cli` tests.

use crate::binary::BinaryWriter;
use crate::package::primitives::write_fstring_fixed;
use crate::package::PACKAGE_FILE_TAG;

/// Version-gated `FObjectExport` tail (UEViewer `Serialize3`).
pub fn write_ue3_export_tail(w: &mut BinaryWriter, version: i32) {
    if version < 543 {
        w.write_i32(0); // ComponentMap count
    }
    if version >= 247 {
        w.write_u32(0); // ExportFlags
    }
    if version >= 322 {
        w.write_i32(0); // NetObjectCount
        w.write_bytes(&[0u8; 16]); // Guid
    }
    if version >= 475 {
        w.write_i32(0); // U3unk6C
    }
}

/// One-import, one-export generic UE3 package (int32 FNames, HeadersSize,
/// PackageGroup FString). Table order: header, imports, names, exports.
pub fn minimal_ue3_package(version: u16, class_name: &str, object_name: &str) -> Vec<u8> {
    let names = ["None", "Core", "Class", class_name, object_name];
    let mut w = BinaryWriter::new();
    w.write_u32(PACKAGE_FILE_TAG);
    w.write_u16(version);
    w.write_u16(0);
    w.write_i32(0); // HeadersSize
    write_fstring_fixed(&mut w, "None");
    w.write_u32(0);
    w.write_i32(names.len() as i32);
    let name_offset_pos = w.position();
    w.write_i32(0);
    w.write_i32(1);
    let export_offset_pos = w.position();
    w.write_i32(0);
    w.write_i32(1);
    let import_offset_pos = w.position();
    w.write_i32(0);
    w.write_i32(0); // depends
    w.write_u32(0);
    w.write_u32(0);
    w.write_u32(0);
    w.write_u32(0); // guid
    w.write_i32(0);
    w.write_i32(0); // engine
    w.write_i32(0); // cooker
    w.write_u32(0);
    w.write_i32(0); // chunk count

    let import_offset = w.position();
    w.write_i32(1);
    w.write_i32(0); // class_package Core
    w.write_i32(2);
    w.write_i32(0); // class_name Class
    w.write_i32(0); // outer
    w.write_i32(3);
    w.write_i32(0); // object_name = class_name

    let name_offset = w.position();
    for name in names {
        write_fstring_fixed(&mut w, name);
        w.write_u64(0);
    }

    let export_offset = w.position();
    w.write_i32(-1);
    w.write_i32(0);
    w.write_i32(0);
    w.write_i32(4);
    w.write_i32(0);
    w.write_i32(0); // archetype
    w.write_u64(0);
    w.write_i32(0); // serial size
    w.write_i32(0); // serial offset
    write_ue3_export_tail(&mut w, version as i32);

    w.patch_bytes(name_offset_pos, &(name_offset as i32).to_le_bytes());
    w.patch_bytes(export_offset_pos, &(export_offset as i32).to_le_bytes());
    w.patch_bytes(import_offset_pos, &(import_offset as i32).to_le_bytes());
    w.into_bytes()
}
