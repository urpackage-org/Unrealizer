//! Import table deserialization: references to objects defined in other
//! packages.

use crate::binary::BinaryReader;
use crate::error::{ParseError, Result};
use crate::package::compact_index::read_compact_index;
use crate::package::header::{EngineGeneration, PackageHeader};
use crate::package::name_table::NameTableEntry;
use crate::package::object_ref::ObjectRef;

#[derive(Debug, Clone, PartialEq)]
pub struct ImportEntry {
    pub class_package: String,
    pub class_name: String,
    pub outer: ObjectRef,
    pub object_name: String,
}

/// Fixed on-disk size of one UE4/5 `FObjectImport`: three `FName` values
/// (index + number, 8 bytes each — class package, class name, object name)
/// plus one `FPackageIndex` (4 bytes) for the outer = 3*8 + 4 = 28 bytes.
/// Newer (5.0+) assets add a trailing `bImportOptional` byte we don't rely
/// on; the stride computed in `read_import_table` absorbs it automatically.
const UE4_IMPORT_ENTRY_MIN_BYTES: u64 = 28;

fn resolve_name(names: &[NameTableEntry], index: i32, offset: u64) -> Result<String> {
    names
        .get(index.max(0) as usize)
        .map(|n| n.name.clone())
        .ok_or(ParseError::IndexOutOfRange {
            offset,
            index: index as i64,
            len: names.len(),
        })
}

pub fn read_import_table(
    r: &mut BinaryReader,
    header: &PackageHeader,
    names: &[NameTableEntry],
) -> Result<Vec<ImportEntry>> {
    r.seek(header.import_offset as u64);
    let count = header.import_count.max(0) as usize;
    let mut imports = Vec::with_capacity(count.min(1 << 20));

    match header.generation {
        EngineGeneration::Ue1 | EngineGeneration::Ue2 => {
            // UEViewer `FObjectImport::Serialize`: ClassPackage/ClassName/
            // ObjectName are compact-index FNames, but `PackageIndex` is a
            // plain int32.
            for _ in 0..count {
                let offset = r.position();
                let class_package = resolve_name(names, read_compact_index(r)?, offset)?;
                let class_name = resolve_name(names, read_compact_index(r)?, offset)?;
                let outer = ObjectRef::from_raw(r.read_i32()?);
                let object_name = resolve_name(names, read_compact_index(r)?, offset)?;
                imports.push(ImportEntry {
                    class_package,
                    class_name,
                    outer,
                    object_name,
                });
            }
        }
        EngineGeneration::Ue3 => {
            for _ in 0..count {
                let offset = r.position();
                let class_package_idx = r.read_i32()?;
                let _class_package_number = r.read_i32()?;
                let class_name_idx = r.read_i32()?;
                let _class_name_number = r.read_i32()?;
                let outer = ObjectRef::from_raw(r.read_i32()?);
                let object_name_idx = r.read_i32()?;
                let _object_name_number = r.read_i32()?;
                imports.push(ImportEntry {
                    class_package: resolve_name(names, class_package_idx, offset)?,
                    class_name: resolve_name(names, class_name_idx, offset)?,
                    outer,
                    object_name: resolve_name(names, object_name_idx, offset)?,
                });
            }
        }
        EngineGeneration::Ue4 | EngineGeneration::Ue5 => {
            // Fixed-width entries: seek explicitly per entry using a stride
            // derived from the known table span rather than trusting the
            // cursor position after fields whose exact presence (e.g. the
            // 5.0+ `bImportOptional` trailing bool) we're not fully certain
            // of. See the header module doc comment for context.
            let mut other_offsets = vec![header.name_offset, header.export_offset];
            if let Some(depends) = header.depends_offset {
                other_offsets.push(depends);
            }
            let table_end =
                next_table_boundary_from(header.import_offset, &other_offsets, r.len() as u64);
            let span = table_end.saturating_sub(header.import_offset as u64);
            let stride = if count > 0 {
                (span / count as u64).max(UE4_IMPORT_ENTRY_MIN_BYTES)
            } else {
                UE4_IMPORT_ENTRY_MIN_BYTES
            };

            for i in 0..count {
                r.seek(header.import_offset as u64 + i as u64 * stride);
                let offset = r.position();
                let class_package_idx = r.read_i32()?;
                let _class_package_number = r.read_i32()?;
                let class_name_idx = r.read_i32()?;
                let _class_name_number = r.read_i32()?;
                let outer = ObjectRef::from_raw(r.read_i32()?);
                let object_name_idx = r.read_i32()?;
                let _object_name_number = r.read_i32()?;

                imports.push(ImportEntry {
                    class_package: resolve_name(names, class_package_idx, offset)?,
                    class_name: resolve_name(names, class_name_idx, offset)?,
                    outer,
                    object_name: resolve_name(names, object_name_idx, offset)?,
                });
            }
        }
    }

    Ok(imports)
}

/// Smallest of `other_offsets` that is strictly greater than `base_offset`,
/// falling back to `file_len`. Used to derive a per-entry stride for
/// fixed-width UE4/5 tables without depending on exact trailing-field
/// widths that vary by engine version.
pub(crate) fn next_table_boundary_from(
    base_offset: i32,
    other_offsets: &[i32],
    file_len: u64,
) -> u64 {
    other_offsets
        .iter()
        .filter(|&&o| o > base_offset)
        .map(|&o| o as u64)
        .min()
        .unwrap_or(file_len)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::binary::BinaryWriter;
    use crate::package::header::PACKAGE_FILE_TAG;

    fn header_ue1(import_offset: i32, import_count: i32) -> PackageHeader {
        PackageHeader {
            tag: PACKAGE_FILE_TAG,
            generation: EngineGeneration::Ue1,
            version: 68,
            licensee_version: 0,
            legacy_file_version: 0,
            custom_versions: Vec::new(),
            folder_name: "None".into(),
            package_flags: 0,
            name_count: 0,
            name_offset: 0,
            export_count: 0,
            export_offset: 0,
            import_count,
            import_offset,
            depends_offset: None,
            guid: None,
            generations: Vec::new(),
            engine_version: None,
            cooker_version: None,
            compression_flags: None,
            compressed_chunks: Vec::new(),
        }
    }

    fn names(strings: &[&str]) -> Vec<NameTableEntry> {
        strings
            .iter()
            .map(|s| NameTableEntry {
                name: (*s).to_string(),
                ..Default::default()
            })
            .collect()
    }

    #[test]
    fn reads_ue1_import_entries() {
        use crate::package::compact_index::write_compact_index;
        let ns = names(&["Core", "Class", "Package", "Texture"]);

        let mut w = BinaryWriter::new();
        write_compact_index(&mut w, 0); // class_package -> "Core"
        write_compact_index(&mut w, 1); // class_name -> "Class"
        w.write_i32(0); // outer -> null (plain int32 PackageIndex)
        write_compact_index(&mut w, 3); // object_name -> "Texture"
        let bytes = w.into_bytes();

        let header = header_ue1(0, 1);
        let mut r = BinaryReader::new(&bytes);
        let imports = read_import_table(&mut r, &header, &ns).unwrap();
        assert_eq!(imports.len(), 1);
        assert_eq!(imports[0].class_package, "Core");
        assert_eq!(imports[0].class_name, "Class");
        assert_eq!(imports[0].object_name, "Texture");
        assert_eq!(imports[0].outer, ObjectRef::Null);
    }

    #[test]
    fn out_of_range_name_index_errors_without_panic() {
        use crate::package::compact_index::write_compact_index;
        let ns = names(&["Core"]);
        let mut w = BinaryWriter::new();
        write_compact_index(&mut w, 99); // out of range
        write_compact_index(&mut w, 0);
        w.write_i32(0); // outer (plain int32 PackageIndex)
        write_compact_index(&mut w, 0);
        let bytes = w.into_bytes();

        let header = header_ue1(0, 1);
        let mut r = BinaryReader::new(&bytes);
        assert!(read_import_table(&mut r, &header, &ns).is_err());
    }

    fn header_ue4(import_offset: i32, import_count: i32, name_offset: i32) -> PackageHeader {
        PackageHeader {
            generation: EngineGeneration::Ue4,
            name_offset,
            import_offset,
            import_count,
            ..header_ue1(0, 0)
        }
    }

    #[test]
    fn reads_ue4_import_entries_via_computed_stride() {
        let ns = names(&["/Script/CoreUObject", "Class", "Texture2D"]);

        let mut w = BinaryWriter::new();
        // Entry 0
        w.write_i32(0); // class_package -> "/Script/CoreUObject"
        w.write_i32(0);
        w.write_i32(1); // class_name -> "Class"
        w.write_i32(0);
        w.write_i32(0); // outer -> null
        w.write_i32(2); // object_name -> "Texture2D"
        w.write_i32(0);
        w.write_u8(1); // trailing bImportOptional byte we don't rely on
        let entry_len = w.position();

        // Entry 1, identical shape, to prove the stride skips the trailing byte.
        w.write_i32(0);
        w.write_i32(0);
        w.write_i32(1);
        w.write_i32(0);
        w.write_i32(0);
        w.write_i32(2);
        w.write_i32(0);
        w.write_u8(1);

        let bytes = w.into_bytes();
        // name_offset marks the end of the import table for this synthetic layout.
        let header = header_ue4(0, 2, (2 * entry_len) as i32);
        let mut r = BinaryReader::new(&bytes);
        let imports = read_import_table(&mut r, &header, &ns).unwrap();
        assert_eq!(imports.len(), 2);
        assert_eq!(imports[1].class_name, "Class");
        assert_eq!(imports[1].object_name, "Texture2D");
    }
}
