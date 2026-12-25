// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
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

/// Versions, counts and offsets for [`write_ue4_5_summary`]. Everything not
/// listed here is written as zero / empty.
#[derive(Debug, Clone, Copy, Default)]
pub struct Ue45Summary {
    pub legacy_file_version: i32,
    pub file_version_ue4: i32,
    pub file_version_ue5: i32,
    pub custom_version_count: i32,
    pub total_header_size: i32,
    pub package_flags: u32,
    pub name_count: i32,
    pub name_offset: i32,
    pub export_count: i32,
    pub export_offset: i32,
    pub import_count: i32,
    pub import_offset: i32,
    pub depends_offset: i32,
}

/// `FPackageFileSummary` with every gate for the UE4/UE5 package layout. The length
/// depends only on the versions and flags, so callers can write it once with
/// zero offsets to measure it, then rewrite it in place.
pub fn write_ue4_5_summary(w: &mut BinaryWriter, s: &Ue45Summary) {
    let (ue4, ue5) = (s.file_version_ue4, s.file_version_ue5);
    let editor = s.package_flags & 0x8000_0000 == 0;
    w.write_u32(PACKAGE_FILE_TAG);
    w.write_i32(s.legacy_file_version);
    if s.legacy_file_version != -4 {
        w.write_i32(864); // LegacyUE3Version
    }
    w.write_i32(ue4);
    if s.legacy_file_version <= -8 {
        w.write_i32(ue5);
    }
    w.write_i32(0); // FileVersionLicenseeUE
    if ue5 >= 1016 {
        w.write_bytes(&[0xAB; 20]); // SavedHash
        w.write_i32(s.total_header_size);
    }
    w.write_i32(s.custom_version_count);
    for i in 0..s.custom_version_count {
        w.write_bytes(&[i as u8; 16]); // FGuid
        w.write_i32(i);
    }
    if ue5 < 1016 {
        w.write_i32(s.total_header_size);
    }
    write_fstring_fixed(w, "None"); // PackageName
    w.write_u32(s.package_flags);
    w.write_i32(s.name_count);
    w.write_i32(s.name_offset);
    if ue5 >= 1008 {
        w.write_i32(0); // SoftObjectPathsCount
        w.write_i32(0);
    }
    if editor && ue4 >= 516 {
        write_fstring_fixed(w, ""); // LocalizationId
    }
    if ue4 >= 459 {
        w.write_i32(0); // GatherableTextDataCount
        w.write_i32(0);
    }
    w.write_i32(s.export_count);
    w.write_i32(s.export_offset);
    w.write_i32(s.import_count);
    w.write_i32(s.import_offset);
    if ue5 >= 1015 {
        w.write_bytes(&[0; 16]); // Cell export/import counts and offsets
    }
    if ue5 >= 1014 {
        w.write_i32(0); // MetaDataOffset
    }
    w.write_i32(s.depends_offset);
    if ue4 >= 384 {
        w.write_i32(0); // SoftPackageReferencesCount
        w.write_i32(0);
    }
    if ue4 >= 510 {
        w.write_i32(0); // SearchableNamesOffset
    }
    w.write_i32(0); // ThumbnailTableOffset
    if ue5 >= 1018 {
        w.write_i32(0); // ImportTypeHierarchiesCount
        w.write_i32(0);
    }
    if ue5 < 1016 {
        w.write_bytes(&[0; 16]); // Guid
    }
    if editor && ue4 >= 518 {
        w.write_bytes(&[0; 16]); // PersistentGuid
    }
    w.write_i32(1); // GenerationCount
    w.write_i32(s.export_count);
    w.write_i32(s.name_count);
    for _ in 0..2 {
        // SavedBy / CompatibleWith FEngineVersion
        w.write_u16(4);
        w.write_u16(27);
        w.write_u16(0);
        w.write_u32(0);
        write_fstring_fixed(w, "++UE4+Release-4.27");
    }
    w.write_u32(0); // CompressionFlags
    w.write_i32(0); // CompressedChunkCount
    w.write_u32(0); // PackageSource
    w.write_i32(0); // AdditionalPackagesToCook
    w.write_i32(0); // AssetRegistryDataOffset
    w.write_i64(0); // BulkDataStartOffset
    w.write_i32(0); // WorldTileInfoDataOffset
    w.write_i32(0); // ChunkIDs
    w.write_i32(0); // PreloadDependencyCount
    w.write_i32(0); // PreloadDependencyOffset
    if ue5 >= 1001 {
        w.write_i32(0); // NamesReferencedFromExportDataCount
    }
    if ue5 >= 1002 {
        w.write_i64(0); // PayloadTocOffset
    }
    if ue5 >= 1009 {
        w.write_i32(0); // DataResourceOffset
    }
}

/// One-import, one-export editor (`PackageFlags` 0) UE4/UE5 package with
/// version-gated import/export entries. Table order: summary, names,
/// imports, exports. `DependsOffset` points at the end of the export table
/// but no depends map is written, so every byte is one the parser reads
/// (the truncation tests rely on that).
pub fn minimal_ue4_5_package(
    legacy_file_version: i32,
    file_version_ue4: i32,
    file_version_ue5: i32,
    class_name: &str,
    object_name: &str,
) -> Vec<u8> {
    let (ue4, ue5) = (file_version_ue4, file_version_ue5);
    let names = ["/Script/CoreUObject", "Class", class_name, object_name];
    let mut s = Ue45Summary {
        legacy_file_version,
        file_version_ue4,
        file_version_ue5,
        name_count: names.len() as i32,
        export_count: 1,
        import_count: 1,
        ..Default::default()
    };

    let mut w = BinaryWriter::new();
    write_ue4_5_summary(&mut w, &s);
    s.name_offset = w.position() as i32;
    for name in names {
        write_fstring_fixed(&mut w, name);
        w.write_u16(0); // non-case-preserving hash
        w.write_u16(0); // case-preserving hash
    }

    s.import_offset = w.position() as i32;
    w.write_i32(0); // class package -> names[0]
    w.write_i32(0);
    w.write_i32(1); // class name -> names[1]
    w.write_i32(0);
    w.write_i32(0); // outer
    w.write_i32(2); // object name -> names[2]
    w.write_i32(0);
    if ue4 >= 520 {
        w.write_i32(0); // PackageName (editor)
        w.write_i32(0);
    }
    if ue5 >= 1003 {
        w.write_i32(0); // bImportOptional
    }

    s.export_offset = w.position() as i32;
    w.write_i32(-1); // class -> import 0
    w.write_i32(0); // super
    if ue4 >= 508 {
        w.write_i32(0); // template
    }
    w.write_i32(0); // outer
    w.write_i32(3); // object name -> names[3]
    w.write_i32(0);
    w.write_u32(0); // object flags
    if ue4 >= 511 {
        w.write_i64(0); // serial size
        w.write_i64(0); // serial offset
    } else {
        w.write_i32(0);
        w.write_i32(0);
    }
    w.write_bytes(&[0; 12]); // bForcedExport, bNotForClient, bNotForServer
    if ue5 < 1005 {
        w.write_bytes(&[0; 16]); // PackageGuid
    }
    if ue5 >= 1006 {
        w.write_i32(0); // bIsInheritedInstance
    }
    w.write_u32(0); // PackageFlags
    if ue4 >= 365 {
        w.write_i32(0); // bNotAlwaysLoadedForEditorGame
    }
    if ue4 >= 485 {
        w.write_i32(1); // bIsAsset
    }
    if ue5 >= 1003 {
        w.write_i32(0); // bGeneratePublicHash
    }
    if ue4 >= 507 {
        w.write_bytes(&[0; 20]); // FirstExportDependency + 4 counts
    }
    if ue5 >= 1010 {
        w.write_i64(0); // ScriptSerializationStartOffset
        w.write_i64(0); // ScriptSerializationEndOffset
    }
    s.depends_offset = w.position() as i32;
    s.total_header_size = s.depends_offset;

    let mut summary = BinaryWriter::new();
    write_ue4_5_summary(&mut summary, &s);
    let summary = summary.into_bytes();
    w.patch_bytes(0, &summary);
    w.into_bytes()
}

/// Builds a minimal UE1/UE2/UE3 package. `is_ue3` selects the UE3 tail
/// (depends offset, engine/cooker versions, compression flags, chunk count)
/// plus the 64-bit object flags and archetype field on the export entry.
///
/// Table order is header -> imports -> names -> exports; the compact-index
/// readers seek to each table by absolute offset, so the order is arbitrary.
pub fn minimal_compact_package(
    version: u16,
    is_ue3: bool,
    class_name: &str,
    object_name: &str,
) -> Vec<u8> {
    let names = ["None", "Core", "Class", class_name, object_name];

    let mut w = BinaryWriter::new();
    w.write_u32(PACKAGE_FILE_TAG);
    w.write_u16(version);
    w.write_u16(0); // licensee
    if is_ue3 {
        crate::package::primitives::write_fstring_compact(&mut w, "None"); // (pre-validation UE3 layout)
    }
    w.write_u32(0); // package flags
    w.write_i32(names.len() as i32); // name count
    let name_offset_pos = w.position();
    w.write_i32(0); // name offset (patched)
    w.write_i32(1); // export count
    let export_offset_pos = w.position();
    w.write_i32(0); // export offset (patched)
    w.write_i32(1); // import count
    let import_offset_pos = w.position();
    w.write_i32(0); // import offset (patched)

    // Tail: UE1/UE2 (>= 68) GUID + generation count; UE3 keeps the
    // pre-validation depends-offset + guid + generations + engine fields.
    if is_ue3 {
        w.write_i32(0); // depends offset
    }
    w.write_u32(0); // guid
    w.write_u32(0);
    w.write_u32(0);
    w.write_u32(0);
    w.write_i32(0); // generation count
    if is_ue3 {
        w.write_i32(0); // engine version
        w.write_i32(0); // cooker version
        w.write_u32(0); // compression flags
        w.write_i32(0); // chunk count
    }

    let import_offset = w.position();
    crate::package::compact_index::write_compact_index(&mut w, 1); // class_package -> "Core"
    crate::package::compact_index::write_compact_index(&mut w, 2); // class_name -> "Class"
    if is_ue3 {
        crate::package::compact_index::write_compact_index(&mut w, 0); // outer -> null (pre-validation UE3)
    } else {
        w.write_i32(0); // outer -> null (plain int32 PackageIndex)
    }
    crate::package::compact_index::write_compact_index(&mut w, 3); // object_name -> class_name

    let name_offset = w.position();
    for name in names {
        crate::package::primitives::write_fstring_compact(&mut w, name);
        if is_ue3 {
            w.write_u64(0); // UE3 >= 322: 64-bit object flags
        } else {
            w.write_u32(0); // UE1/UE2: 32-bit object flags
        }
    }

    let export_offset = w.position();
    crate::package::compact_index::write_compact_index(&mut w, -1); // class -> import 0
    crate::package::compact_index::write_compact_index(&mut w, 0); // super -> null
    if is_ue3 {
        crate::package::compact_index::write_compact_index(&mut w, 0); // outer -> null (pre-validation UE3)
    } else {
        w.write_i32(0); // outer -> null (plain int32 PackageIndex)
    }
    crate::package::compact_index::write_compact_index(&mut w, 4); // object_name -> object_name
    if is_ue3 {
        crate::package::compact_index::write_compact_index(&mut w, 0); // archetype (UE3 >= 241)
        w.write_u64(0); // 64-bit object flags
    } else {
        w.write_u32(0); // 32-bit object flags
    }
    crate::package::compact_index::write_compact_index(&mut w, 0); // serial size (0 -> no serial offset)

    w.patch_bytes(name_offset_pos, &(name_offset as i32).to_le_bytes());
    w.patch_bytes(export_offset_pos, &(export_offset as i32).to_le_bytes());
    w.patch_bytes(import_offset_pos, &(import_offset as i32).to_le_bytes());

    w.into_bytes()
}

/// Body of a rigged UE1 mesh (package version 69) in ActorX's axes: one
/// triangle (front, left hand, head) on one bone, half size, pivot 10 units
/// up, turned by the stock yaw. Its only material names skin 1.
pub fn ue1_skeletal_mesh_body() -> Vec<u8> {
    // Properties, two box + sphere pairs, empty arrays and counters.
    let mut data = vec![0u8; 1 + 41 + 5 + 5 + 1 + 5 + 41 + 5 + 3 + 16];
    let floats = |out: &mut Vec<u8>, v: &[f32]| {
        out.extend(v.iter().flat_map(|f| f.to_le_bytes()));
    };
    floats(&mut data, &[0.5; 3]); // MeshScale
    floats(&mut data, &[0.0, 0.0, 10.0]); // MeshOrigin
    for angle in [0i32, -16384, 0] {
        data.extend(angle.to_le_bytes()); // RotOrigin
    }
    data.extend([0; 8 + 1]); // CurPoly, CurVertex, TextureLOD
    data.extend([0, 0]); // CollapsePointThus, FaceLevel
    data.extend([1, 0, 0, 1, 0, 2, 0, 0, 0]); // one face
    data.push(0); // CollapseWedgeThus
    data.extend([3, 0, 0, 0, 0, 1, 0, 0, 0, 2, 0, 0, 0]); // three wedges
    data.extend([1, 0, 0, 0, 0, 1, 0, 0, 0]); // one material: skin 1
    data.push(0); // SpecialFaces
    data.extend([0; 8 + 24 + 1 + 4]); // ModelVerts .. OldFrameVerts
    data.push(0); // float-UV wedges
    data.push(3); // Points: front, left hand, head
    floats(&mut data, &[0.0, -8.0, 10.0]);
    floats(&mut data, &[6.0, 0.0, 10.0]);
    floats(&mut data, &[0.0, 0.0, 90.0]);
    data.push(1); // RefSkeleton: one bone
    data.extend([0; 1 + 4 + 12]);
    floats(&mut data, &[1.0]); // orientation W
    data.extend([0; 12 + 4 + 12 + 4 + 4]);
    data.extend([0; 3 + 4 + 1 + 4 + 48]); // weights .. WeaponAdjust
    data
}
