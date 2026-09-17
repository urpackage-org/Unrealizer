//! Export table deserialization: objects defined (serialized) in this
//! package.

use crate::binary::BinaryReader;
use crate::error::Result;
use crate::package::compact_index::read_compact_index;
use crate::package::header::{EngineGeneration, PackageHeader};
use crate::package::import_table::next_table_boundary_from;
use crate::package::name_table::NameTableEntry;
use crate::package::object_ref::ObjectRef;

#[derive(Debug, Clone, PartialEq)]
pub struct ExportEntry {
    /// `Null` for an export that is itself a `UClass` definition.
    pub class: ObjectRef,
    pub super_field: ObjectRef,
    /// UE3/UE4/5 only; `Null` for UE1/2, which predate archetypes.
    pub archetype: ObjectRef,
    pub outer: ObjectRef,
    pub object_name: String,
    pub flags: u64,
    pub serial_size: i64,
    pub serial_offset: i64,
}

/// UEViewer: `ObjectFlags` widened from 32 to 64 bits at package version
/// 322 (same threshold as the name table — see `name_table.rs`).
const VERSION_64BIT_OBJECT_FLAGS: i32 = 322;

/// UE3 export entries gained an `ArchetypeIndex` field partway through the
/// engine's lifetime; conservatively treated as present for the whole UE3
/// range covered by `_config/format-versions.md` (241+).
const VERSION_HAS_ARCHETYPE: i32 = 241;

/// Confidently-parsed prefix of a UE4/5 `FObjectExport`: four
/// `FPackageIndex` (class, super, template, outer — 4 bytes each), one
/// `FName` object name (8 bytes), `ObjectFlags` (4 bytes), and 64-bit
/// `SerialSize`/`SerialOffset` (8 bytes each) = 4*4 + 8 + 4 + 8 + 8 = 44
/// bytes. Trailing fields (client/server/editor/asset bools, dependency
/// index arrays — their exact width varies by engine version) are skipped
/// via the computed stride rather than parsed field-by-field; see the
/// `header.rs` module doc comment.
const UE4_EXPORT_ENTRY_MIN_BYTES: u64 = 44;

/// UEViewer: `TMap<FName,int> ComponentMap` dropped at package version 543.
const VERSION_COMPONENT_MAP_REMOVED: i32 = 543;
const VERSION_EXPORT_FLAGS: i32 = 247;
const VERSION_NET_OBJECTS_AND_GUID: i32 = 322;
const VERSION_EXPORT_UNK6C: i32 = 475;

fn skip_ue3_export_tail(r: &mut BinaryReader, version: i32) -> Result<()> {
    if version < VERSION_COMPONENT_MAP_REMOVED {
        let count = r.read_i32()?;
        if !(0..=64).contains(&count) {
            return Err(crate::error::ParseError::InvalidData {
                offset: r.position(),
                message: format!("implausible UE3 ComponentMap count {count}"),
            });
        }
        r.skip(count as usize * 12)?;
    }
    if version >= VERSION_EXPORT_FLAGS {
        r.skip(4)?;
    }
    if version >= VERSION_NET_OBJECTS_AND_GUID {
        let net_count = r.read_i32()?;
        if !(0..=1024).contains(&net_count) {
            return Err(crate::error::ParseError::InvalidData {
                offset: r.position(),
                message: format!("implausible UE3 NetObjectCount {net_count}"),
            });
        }
        r.skip(net_count as usize * 4)?;
        r.skip(16)?;
    }
    if version >= VERSION_EXPORT_UNK6C {
        r.skip(4)?;
    }
    Ok(())
}

pub fn read_export_table(
    r: &mut BinaryReader,
    header: &PackageHeader,
    names: &[NameTableEntry],
) -> Result<Vec<ExportEntry>> {
    r.seek(header.export_offset as u64);
    let count = header.export_count.max(0) as usize;
    let mut exports = Vec::with_capacity(count.min(1 << 20));

    match header.generation {
        EngineGeneration::Ue1 | EngineGeneration::Ue2 => {
            // UEViewer `FObjectExport::Serialize2`: ClassIndex/SuperIndex/
            // ObjectName/SerialSize/SerialOffset are compact indices, but
            // `PackageIndex` is a plain int32.
            for _ in 0..count {
                let class = ObjectRef::from_raw(read_compact_index(r)?);
                let super_field = ObjectRef::from_raw(read_compact_index(r)?);
                let outer = ObjectRef::from_raw(r.read_i32()?);
                let name_offset = r.position();
                let object_name = names
                    .get(read_compact_index(r)?.max(0) as usize)
                    .map(|n| n.name.clone())
                    .ok_or_else(|| crate::error::ParseError::InvalidData {
                        offset: name_offset,
                        message: "export object name index out of range".into(),
                    })?;
                let flags = r.read_u32()? as u64;
                let serial_size = read_compact_index(r)? as i64;
                let serial_offset = if serial_size != 0 {
                    read_compact_index(r)? as i64
                } else {
                    0
                };

                exports.push(ExportEntry {
                    class,
                    super_field,
                    archetype: ObjectRef::Null,
                    outer,
                    object_name,
                    flags,
                    serial_size,
                    serial_offset,
                });
            }
        }
        EngineGeneration::Ue3 => {
            // UEViewer `FObjectExport::Serialize3`: int32 package indices and
            // FName (index+number), 64-bit flags from version 195, then a
            // version-gated tail (ComponentMap until 543, ExportFlags,
            // NetObjectCount+Guid, U3unk6C). Validated against UT3
            // `CH_Krall_Cine.upk` (version 512, 59 exports of 72 bytes).
            for _ in 0..count {
                let class = ObjectRef::from_raw(r.read_i32()?);
                let super_field = ObjectRef::from_raw(r.read_i32()?);
                let outer = ObjectRef::from_raw(r.read_i32()?);
                let name_offset = r.position();
                let name_idx = r.read_i32()?;
                let _name_number = r.read_i32()?;
                let object_name = names
                    .get(name_idx.max(0) as usize)
                    .map(|n| n.name.clone())
                    .ok_or_else(|| crate::error::ParseError::InvalidData {
                        offset: name_offset,
                        message: "export object name index out of range".into(),
                    })?;
                let archetype = if header.version >= VERSION_HAS_ARCHETYPE {
                    ObjectRef::from_raw(r.read_i32()?)
                } else {
                    ObjectRef::Null
                };
                let flags = if header.version >= VERSION_64BIT_OBJECT_FLAGS || header.version >= 195
                {
                    r.read_u64()?
                } else {
                    r.read_u32()? as u64
                };
                let serial_size = r.read_i32()? as i64;
                let serial_offset = if serial_size != 0 || header.version >= 249 {
                    r.read_i32()? as i64
                } else {
                    0
                };
                skip_ue3_export_tail(r, header.version)?;

                exports.push(ExportEntry {
                    class,
                    super_field,
                    archetype,
                    outer,
                    object_name,
                    flags,
                    serial_size,
                    serial_offset,
                });
            }
        }
        EngineGeneration::Ue4 | EngineGeneration::Ue5 => {
            let table_end = next_table_boundary_from(
                header.export_offset,
                &[header.name_offset, header.import_offset],
                r.len() as u64,
            );
            let span = table_end.saturating_sub(header.export_offset as u64);
            let stride = if count > 0 {
                (span / count as u64).max(UE4_EXPORT_ENTRY_MIN_BYTES)
            } else {
                UE4_EXPORT_ENTRY_MIN_BYTES
            };

            for i in 0..count {
                r.seek(header.export_offset as u64 + i as u64 * stride);
                let class = ObjectRef::from_raw(r.read_i32()?);
                let super_field = ObjectRef::from_raw(r.read_i32()?);
                let archetype = ObjectRef::from_raw(r.read_i32()?);
                let outer = ObjectRef::from_raw(r.read_i32()?);
                let name_offset = r.position();
                let name_idx = r.read_i32()?;
                let _name_number = r.read_i32()?;
                let flags = r.read_u32()? as u64;
                let serial_size = r.read_i64()?;
                let serial_offset = r.read_i64()?;

                let object_name = names
                    .get(name_idx.max(0) as usize)
                    .map(|n| n.name.clone())
                    .ok_or_else(|| crate::error::ParseError::InvalidData {
                        offset: name_offset,
                        message: "export object name index out of range".into(),
                    })?;

                exports.push(ExportEntry {
                    class,
                    super_field,
                    archetype,
                    outer,
                    object_name,
                    flags,
                    serial_size,
                    serial_offset,
                });
            }
        }
    }

    Ok(exports)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::binary::BinaryWriter;
    use crate::package::compact_index::write_compact_index;
    use crate::package::header::PACKAGE_FILE_TAG;

    fn names(strings: &[&str]) -> Vec<NameTableEntry> {
        strings
            .iter()
            .map(|s| NameTableEntry {
                name: (*s).to_string(),
                ..Default::default()
            })
            .collect()
    }

    fn header_ue1(export_offset: i32, export_count: i32) -> PackageHeader {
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
            export_count,
            export_offset,
            import_count: 0,
            import_offset: 0,
            depends_offset: None,
            guid: None,
            generations: Vec::new(),
            engine_version: None,
            cooker_version: None,
            compression_flags: None,
            compressed_chunks: Vec::new(),
        }
    }

    #[test]
    fn reads_ue1_export_without_archetype_or_64bit_flags() {
        let ns = names(&["Texture2D", "MyTexture"]);
        let mut w = BinaryWriter::new();
        write_compact_index(&mut w, -1); // class -> import 0
        write_compact_index(&mut w, 0); // super -> null
        w.write_i32(0); // outer -> null (plain int32 PackageIndex)
        write_compact_index(&mut w, 1); // object_name -> "MyTexture"
        w.write_u32(0x40); // 32-bit flags
        write_compact_index(&mut w, 1024); // serial size
        write_compact_index(&mut w, 512); // serial offset
        let bytes = w.into_bytes();

        let header = header_ue1(0, 1);
        let mut r = BinaryReader::new(&bytes);
        let exports = read_export_table(&mut r, &header, &ns).unwrap();
        assert_eq!(exports.len(), 1);
        assert_eq!(exports[0].class, ObjectRef::Import(0));
        assert_eq!(exports[0].object_name, "MyTexture");
        assert_eq!(exports[0].archetype, ObjectRef::Null);
        assert_eq!(exports[0].serial_size, 1024);
        assert_eq!(exports[0].serial_offset, 512);
    }

    #[test]
    fn zero_serial_size_omits_serial_offset_field() {
        let ns = names(&["Foo"]);
        let mut w = BinaryWriter::new();
        write_compact_index(&mut w, 0); // class
        write_compact_index(&mut w, 0); // super
        w.write_i32(0); // outer (plain int32 PackageIndex)
        write_compact_index(&mut w, 0); // object_name
        w.write_u32(0);
        write_compact_index(&mut w, 0); // serial size == 0, no offset follows
        w.write_u8(0xFF); // sentinel proving we stopped reading here
        let bytes = w.into_bytes();

        let header = header_ue1(0, 1);
        let mut r = BinaryReader::new(&bytes);
        let exports = read_export_table(&mut r, &header, &ns).unwrap();
        assert_eq!(exports[0].serial_size, 0);
        assert_eq!(exports[0].serial_offset, 0);
        assert_eq!(r.read_u8().unwrap(), 0xFF);
    }

    #[test]
    fn truncated_export_table_errors_without_panic() {
        let bytes = [0u8; 2];
        let header = header_ue1(0, 3);
        let mut r = BinaryReader::new(&bytes);
        assert!(read_export_table(&mut r, &header, &[]).is_err());
    }
}
