// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Cooked UE4/UE5 `USkeleton` reader (`FReferenceSkeleton`).

use super::props::{skip_class_serialization_control, skip_object_guid, Ctx};
use super::skeletal_mesh::read_ref_skeleton_into;
use crate::binary::BinaryReader;
use crate::error::{ParseError, Result};
use crate::ir::IrSkeleton;
use crate::package::{ExportEntry, Package};

const VER_UE4_REFERENCE_SKELETON_REFACTOR: i32 = 310;

/// Reads a cooked or uncooked `USkeleton` export's reference skeleton into [`IrSkeleton`].
pub fn read_skeleton(pkg: &Package, export: &ExportEntry, data: &[u8]) -> Result<IrSkeleton> {
    let ctx = Ctx::new(pkg)?;
    let off = u64::try_from(export.serial_offset).map_err(|_| ParseError::InvalidData {
        offset: 0,
        message: format!("Skeleton {}: negative serial offset", export.object_name),
    })?;
    let export_end = if export.serial_size > 0 {
        off.saturating_add(export.serial_size as u64)
            .min(data.len() as u64)
    } else {
        data.len() as u64
    };
    if off > export_end {
        return Err(ParseError::InvalidData {
            offset: off,
            message: format!("Skeleton {} offset exceeds buffer", export.object_name),
        });
    }
    let mut r = BinaryReader::new(&data[..export_end as usize]);
    r.seek(off);

    skip_class_serialization_control(&mut r, &ctx)?;
    let _props = ctx.read_object_props(&mut r, "Skeleton")?;
    skip_object_guid(&mut r)?;

    if ctx.ue4 < VER_UE4_REFERENCE_SKELETON_REFACTOR {
        return Err(ParseError::Unsupported(format!(
            "USkeleton before VER_UE4_REFERENCE_SKELETON_REFACTOR (ue4={}) is not supported",
            ctx.ue4
        )));
    }
    let mut skel = IrSkeleton::new();
    read_ref_skeleton_into(&mut r, &ctx, &mut skel)?;
    Ok(skel)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::package::{
        EngineGeneration, ImportEntry, NameTableEntry, ObjectRef, PackageHeader, PACKAGE_FILE_TAG,
    };

    fn dummy_skel_pkg(names: &[&str], file_ver: i32) -> Package {
        let entries = names
            .iter()
            .map(|&s| NameTableEntry {
                name: s.into(),
                ..Default::default()
            })
            .collect();
        Package {
            header: PackageHeader {
                tag: PACKAGE_FILE_TAG,
                generation: EngineGeneration::Ue4,
                version: file_ver,
                licensee_version: 0,
                legacy_file_version: -7,
                file_version_ue4: file_ver,
                file_version_ue5: 0,
                total_header_size: 0,
                custom_versions: Vec::new(),
                folder_name: String::new(),
                package_flags: 0x8000_0000, // PKG_FilterEditorOnly: cooked
                name_count: names.len() as i32,
                name_offset: 0,
                export_count: 1,
                export_offset: 0,
                import_count: 2,
                import_offset: 0,
                depends_offset: None,
                guid: None,
                generations: Vec::new(),
                engine_version: None,
                cooker_version: None,
                compression_flags: None,
                compressed_chunks: Vec::new(),
                bulk_data_start_offset: 0,
                unversioned: false,
                soft_object_path_count: 0,
            },
            names: entries,
            imports: vec![
                ImportEntry {
                    class_package: "CoreUObject".into(),
                    class_name: "Package".into(),
                    outer: ObjectRef::Null,
                    object_name: "/Script/Engine".into(),
                },
                ImportEntry {
                    class_package: "CoreUObject".into(),
                    class_name: "Class".into(),
                    outer: ObjectRef::Import(0),
                    object_name: "Skeleton".into(),
                },
            ],
            exports: vec![ExportEntry {
                class: ObjectRef::Import(1),
                super_field: ObjectRef::Null,
                archetype: ObjectRef::Null,
                outer: ObjectRef::Null,
                object_name: "TestSkeleton".into(),
                flags: 0,
                serial_size: 0,
                serial_offset: 0,
            }],
            reverse_bytes: false,
            source_dir: None,
        }
    }

    fn write_fname(buf: &mut Vec<u8>, idx: i32) {
        buf.extend_from_slice(&idx.to_le_bytes());
        buf.extend_from_slice(&0i32.to_le_bytes());
    }

    fn write_f32s(buf: &mut Vec<u8>, vals: &[f32]) {
        for &v in vals {
            buf.extend_from_slice(&v.to_le_bytes());
        }
    }

    #[test]
    fn reads_skeleton_bones_and_bind_poses() {
        let pkg = dummy_skel_pkg(&["None", "Root", "Spine"], 513); // UE4.16
        let mut data = Vec::new();
        write_fname(&mut data, 0); // empty properties -> None
        data.extend_from_slice(&0i32.to_le_bytes()); // ObjectGuid absent

        // FReferenceSkeleton: 2 bones
        data.extend_from_slice(&2i32.to_le_bytes());
        write_fname(&mut data, 1);
        data.extend_from_slice(&(-1i32).to_le_bytes());
        write_fname(&mut data, 2);
        data.extend_from_slice(&0i32.to_le_bytes());

        // 2 bind poses (FTransform: quat[4], trans[3], scale[3])
        data.extend_from_slice(&2i32.to_le_bytes());
        write_f32s(&mut data, &[0.0, 0.0, 0.0, 1.0]); // Root rot
        write_f32s(&mut data, &[0.0, 0.0, 0.0]); // Root pos
        write_f32s(&mut data, &[1.0, 1.0, 1.0]); // Root scale
        write_f32s(&mut data, &[0.1, 0.2, 0.3, 0.92736185]); // Spine rot
        write_f32s(&mut data, &[10.0, 0.0, 0.0]); // Spine pos
        write_f32s(&mut data, &[1.0, 1.0, 1.0]); // Spine scale

        // FinalNameToIndexMap: 0 entries
        data.extend_from_slice(&0i32.to_le_bytes());

        let skel = read_skeleton(&pkg, &pkg.exports[0], &data).unwrap();
        assert_eq!(skel.bone_count(), 2);
        assert_eq!(skel.bones[0].name, "Root");
        assert_eq!(skel.bones[0].parent, -1);
        assert_eq!(skel.bones[1].name, "Spine");
        assert_eq!(skel.bones[1].parent, 0);
        // Child rotation stays in the native Standard convention.
        assert_eq!(skel.bones[1].bind_rotation[0], 0.1);
        assert_eq!(skel.bones[1].bind_rotation[1], 0.2);
        assert_eq!(skel.bones[1].bind_rotation[2], 0.3);
        assert!((skel.bones[1].bind_rotation[3] - 0.92736185).abs() < 1e-6);
        assert_eq!(skel.bones[1].bind_translation, [10.0, 0.0, 0.0]);
    }

    #[test]
    fn rejects_pre_refactor_and_truncated_skeleton() {
        let old_pkg = dummy_skel_pkg(&["None"], 300);
        let mut data = Vec::new();
        write_fname(&mut data, 0);
        data.extend_from_slice(&0i32.to_le_bytes());
        assert!(matches!(
            read_skeleton(&old_pkg, &old_pkg.exports[0], &data),
            Err(ParseError::Unsupported(_))
        ));

        let pkg = dummy_skel_pkg(&["None", "Root"], 513);
        let mut trunc = Vec::new();
        write_fname(&mut trunc, 0);
        trunc.extend_from_slice(&0i32.to_le_bytes());
        trunc.extend_from_slice(&1i32.to_le_bytes()); // 1 bone, missing pose
        write_fname(&mut trunc, 1);
        trunc.extend_from_slice(&(-1i32).to_le_bytes());
        assert!(read_skeleton(&pkg, &pkg.exports[0], &trunc).is_err());
    }

    #[test]
    fn reads_ue54_uncooked_skeleton_with_class_serialization_control() {
        let mut pkg = dummy_skel_pkg(&["None", "Root"], 522);
        pkg.header.generation = EngineGeneration::Ue5;
        pkg.header.legacy_file_version = -9;
        pkg.header.file_version_ue5 = 1018;
        pkg.header.package_flags = 0; // uncooked

        let mut data = Vec::new();
        data.push(0x02); // EClassSerializationControlExtension with overridable bit
        data.push(0x00); // EOverriddenPropertyOperation
        write_fname(&mut data, 0); // None (empty props)
        data.extend_from_slice(&0i32.to_le_bytes()); // ObjectGuid absent

        // FReferenceSkeleton: 1 bone with ExportName + LWC f64 FTransform
        data.extend_from_slice(&1i32.to_le_bytes());
        write_fname(&mut data, 1);
        data.extend_from_slice(&(-1i32).to_le_bytes());
        let mut bw = crate::binary::BinaryWriter::new();
        crate::package::primitives::write_fstring_fixed(&mut bw, "Root");
        data.extend_from_slice(&bw.into_bytes());

        data.extend_from_slice(&1i32.to_le_bytes());
        for v in [0.0f64, 0.0, 0.0, 1.0, 1.0, 2.0, 3.0, 1.0, 1.0, 1.0] {
            data.extend_from_slice(&v.to_le_bytes());
        }
        data.extend_from_slice(&0i32.to_le_bytes()); // FinalNameToIndexMap

        let skel = read_skeleton(&pkg, &pkg.exports[0], &data).unwrap();
        assert_eq!(skel.bone_count(), 1);
        assert_eq!(skel.bones[0].name, "Root");
        assert_eq!(skel.bones[0].bind_translation, [1.0, 2.0, 3.0]);
    }
}
