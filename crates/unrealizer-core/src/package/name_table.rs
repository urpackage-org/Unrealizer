// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Name table deserialization: the array of unique strings every other
//! table refers to by index.

use crate::binary::BinaryReader;
use crate::error::Result;
use crate::package::header::{EngineGeneration, PackageHeader, VER_UE4_NAME_HASHES_SERIALIZED};
use crate::package::primitives::{read_fstring_compact, read_fstring_fixed};

#[derive(Debug, Clone, Default, PartialEq)]
pub struct NameTableEntry {
    pub name: String,
    /// UE1 (32 bits, widened) / UE2 / UE3 object flags. `0` for UE4/5,
    /// which don't carry per-name flags.
    pub flags: u64,
    /// UE4/5 only (0 for UE1-3): case-insensitive and case-preserving name
    /// hashes, present in name-table entries since roughly UE4.12. Real
    /// UE4/5 test content (Lyra, City Sample, Starter Content) postdates that, so this is assumed always
    /// present for the UE4/5 path; pre-4.12 assets are out of scope.
    pub non_case_preserving_hash: u16,
    pub case_preserving_hash: u16,
}

/// UEViewer: `ObjectFlags` widened from 32 to 64 bits at package version
/// 322. Best-effort threshold — see the module doc comment in `header.rs`.
const VERSION_64BIT_OBJECT_FLAGS: i32 = 322;

/// Includes the terminator. Names can be copied into many import and export rows.
const MAX_NAME_LEN: usize = 1024;

pub(super) fn check_name_len(len: usize, offset: u64) -> Result<()> {
    if len >= MAX_NAME_LEN {
        return Err(crate::error::ParseError::InvalidStringLength {
            offset,
            length: len as i64,
        });
    }
    Ok(())
}

/// Resolve a name-table index to its string, erroring on out-of-range.
/// Shared by the table readers and the property-tag parser.
pub fn resolve_name(names: &[NameTableEntry], index: i32, offset: u64) -> Result<String> {
    usize::try_from(index)
        .ok()
        .and_then(|i| names.get(i))
        .map(|n| n.name.clone())
        .ok_or(crate::error::ParseError::IndexOutOfRange {
            offset,
            index: index as i64,
            len: names.len(),
        })
}

/// [`resolve_name`] for a UE3+ FName: a stored number `n` reads as the suffix
/// `_{n-1}`, so `("Foo", 2)` is `Foo_1`.
pub(super) fn resolve_fname(
    names: &[NameTableEntry],
    index: i32,
    number: i32,
    offset: u64,
) -> Result<String> {
    let base = resolve_name(names, index, offset)?;
    Ok(if number > 0 {
        format!("{base}_{}", number - 1)
    } else {
        base
    })
}

/// Reads a null-terminated name string (UE1 packages below version 64).
fn read_cstring(r: &mut BinaryReader) -> Result<String> {
    let mut bytes = Vec::new();
    loop {
        let c = r.read_u8()?;
        if c == 0 {
            break;
        }
        if bytes.len() >= MAX_NAME_LEN {
            return Err(crate::error::ParseError::InvalidData {
                offset: r.position(),
                message: "unterminated or overlong name string".into(),
            });
        }
        bytes.push(c);
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// Unreal Championship name entry: `u16 length`, then `length` chars and a NUL.
fn read_uc1_name(r: &mut BinaryReader) -> Result<String> {
    let len = r.read_u16()? as usize;
    if len >= MAX_NAME_LEN {
        return Err(crate::error::ParseError::InvalidData {
            offset: r.position(),
            message: format!("implausible UC1 name length {len}"),
        });
    }
    let bytes = r.read_bytes(len + 1)?;
    Ok(String::from_utf8_lossy(&bytes[..len]).into_owned())
}

pub fn read_name_table(
    r: &mut BinaryReader,
    header: &PackageHeader,
) -> Result<Vec<NameTableEntry>> {
    r.seek(header.name_offset as u64);

    let count = super::table_count(header.name_count, "name", r.position())?;
    let mut names = Vec::with_capacity(count.min(1 << 20));

    for _ in 0..count {
        let offset = r.position();
        let entry = match header.generation {
            EngineGeneration::Ue1 | EngineGeneration::Ue2 => {
                // UEViewer `LoadNameTable2`: below version 64 names are plain
                // null-terminated strings; 64+ use the compact-index FString.
                let name = if header.version < 64 {
                    read_cstring(r)?
                } else if header.uses_uc1_names() {
                    read_uc1_name(r)?
                } else if header.uses_int32_indices() {
                    read_fstring_fixed(r)?
                } else {
                    read_fstring_compact(r)?
                };
                NameTableEntry {
                    name,
                    flags: r.read_u32()? as u64,
                    non_case_preserving_hash: 0,
                    case_preserving_hash: 0,
                }
            }
            EngineGeneration::Ue3 => {
                let name = read_fstring_fixed(r)?;
                let flags = if header.version >= VERSION_64BIT_OBJECT_FLAGS {
                    r.read_u64()?
                } else {
                    r.read_u32()? as u64
                };
                NameTableEntry {
                    name,
                    flags,
                    non_case_preserving_hash: 0,
                    case_preserving_hash: 0,
                }
            }
            EngineGeneration::Ue4 | EngineGeneration::Ue5 => {
                let name = read_fstring_fixed(r)?;
                let (non_case_preserving_hash, case_preserving_hash) =
                    if header.file_version_ue4 >= VER_UE4_NAME_HASHES_SERIALIZED {
                        (r.read_u16()?, r.read_u16()?)
                    } else {
                        (0, 0)
                    };
                NameTableEntry {
                    name,
                    flags: 0,
                    non_case_preserving_hash,
                    case_preserving_hash,
                }
            }
        };
        if entry.name.len() >= MAX_NAME_LEN {
            check_name_len(entry.name.chars().count(), offset)?;
        }
        names.push(entry);
    }

    Ok(names)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::binary::BinaryWriter;
    use crate::package::header::PACKAGE_FILE_TAG;
    use crate::package::primitives::write_fstring_compact;

    fn minimal_ue1_header(name_count: i32, name_offset: i32) -> PackageHeader {
        PackageHeader {
            tag: PACKAGE_FILE_TAG,
            generation: EngineGeneration::Ue1,
            version: 68,
            licensee_version: 0,
            legacy_file_version: 0,
            file_version_ue4: 0,
            file_version_ue5: 0,
            total_header_size: 0,
            custom_versions: Vec::new(),
            folder_name: "None".into(),
            package_flags: 0,
            name_count,
            name_offset,
            export_count: 0,
            export_offset: 0,
            import_count: 0,
            import_offset: 0,
            depends_offset: None,
            guid: None,
            generations: Vec::new(),
            engine_version: None,
            cooker_version: None,
            compression_flags: None,
            compressed_chunks: Vec::new(),
            bulk_data_start_offset: 0,
            soft_object_path_count: 0,
            unversioned: false,
        }
    }

    #[test]
    fn reads_ue1_pre64_null_terminated_names() {
        let mut w = BinaryWriter::new();
        w.write_bytes(b"Core\0");
        w.write_u32(0x1234);
        w.write_bytes(b"Engine\0");
        w.write_u32(0x5678);
        let bytes = w.into_bytes();

        let mut header = minimal_ue1_header(2, 0);
        header.version = 61; // below 64: null-terminated names
        let mut r = BinaryReader::new(&bytes);
        let names = read_name_table(&mut r, &header).unwrap();
        assert_eq!(names.len(), 2);
        assert_eq!(names[0].name, "Core");
        assert_eq!(names[0].flags, 0x1234);
        assert_eq!(names[1].name, "Engine");
    }

    #[test]
    fn reads_ue1_names_with_32bit_flags() {
        let mut w = BinaryWriter::new();
        write_fstring_compact(&mut w, "Core");
        w.write_u32(0x1234);
        write_fstring_compact(&mut w, "Engine");
        w.write_u32(0x5678);
        let bytes = w.into_bytes();

        let header = minimal_ue1_header(2, 0);
        let mut r = BinaryReader::new(&bytes);
        let names = read_name_table(&mut r, &header).unwrap();
        assert_eq!(names.len(), 2);
        assert_eq!(names[0].name, "Core");
        assert_eq!(names[0].flags, 0x1234);
        assert_eq!(names[1].name, "Engine");
    }

    #[test]
    fn seeks_to_name_offset_before_reading() {
        let mut w = BinaryWriter::new();
        w.write_bytes(&[0xAA, 0xBB, 0xCC]); // unrelated leading bytes
        write_fstring_compact(&mut w, "Object");
        w.write_u32(0);
        let bytes = w.into_bytes();

        let header = minimal_ue1_header(1, 3);
        let mut r = BinaryReader::new(&bytes);
        let names = read_name_table(&mut r, &header).unwrap();
        assert_eq!(names[0].name, "Object");
    }

    #[test]
    fn truncated_name_table_errors_without_panic() {
        let bytes = [0u8; 1];
        let header = minimal_ue1_header(5, 0);
        let mut r = BinaryReader::new(&bytes);
        assert!(read_name_table(&mut r, &header).is_err());
    }
}
