// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! The 1997 Unreal alpha "Unrealfile" container (file versions 23 - 30), which predates the `0x9E2A83C1` package tag.
//!
//! Layout as observed in the alpha package files, all little-endian:
//!
//! ```text
//! summary   char Tag[32] = "Unrealfile\x1A", i32 Version, i32 NumObjects,
//!           i32 NumNames, u32 NamesOffset, u32 ObjectsOffset,
//!           u32 NumDependencies, then that many NUL-terminated file names
//! name      NUL-terminated string, u32 Flags
//! object    u16 Name, [u16 Package, version >= 25], u16 Class, u32 Flags,
//!           u32 HeaderOffset; when HeaderOffset != 0 (not an import):
//!           u32 CRC, u32 DataOffset, u32 HeaderSize, u32 DataSize; when the
//!           class is `Class`, a 14-byte preload block (u32 Parent, u16
//!           PackageName, u32 ClassFlags, u32 HeaderSize)
//! ```
//!
//! Names are referenced as `u16` (0 = None, else index + 1) and objects as
//! `u32` (0 = null, else index + 1) into the one object table, which mixes
//! imports and exports. Each object is stored as two byte ranges: a fixed
//! "header" (its scalar fields and object references) and its "data" (the
//! element array of a database class such as `MeshVerts` or `Texture`).

use crate::binary::BinaryReader;
use crate::error::{ParseError, Result};
use crate::package::{
    EngineGeneration, ExportEntry, ImportEntry, NameTableEntry, ObjectRef, Package, PackageHeader,
};

/// The signature at the start of the 32-byte tag field.
pub const UNREALFILE_SIGNATURE: &[u8] = b"Unrealfile\x1a";
/// `PackageHeader::tag` of a package opened from an Unrealfile (`"Unre"`).
pub const UNREALFILE_TAG: u32 = u32::from_le_bytes(*b"Unre");

/// First file version whose object entries carry the object's package name
/// (`v25`; no `v24` sample exists).
const VERSION_OBJECT_PACKAGE: i32 = 25;

/// One entry of the object table.
#[derive(Debug, Clone, PartialEq)]
pub struct UnrealfileObject {
    pub name: String,
    pub class: String,
    pub flags: u32,
    /// 0 for an import (an object another file defines).
    pub header_offset: u32,
    pub header_size: u32,
    pub data_offset: u32,
    pub data_size: u32,
}

impl UnrealfileObject {
    fn range(&self, data: &'_ [u8], offset: u32, size: u32) -> Result<std::ops::Range<usize>> {
        let (start, len) = (offset as usize, size as usize);
        if self.header_offset == 0 || start + len > data.len() {
            return Err(ParseError::InvalidData {
                offset: offset as u64,
                message: format!("{} {}: object bytes out of range", self.class, self.name),
            });
        }
        Ok(start..start + len)
    }

    /// The object's header bytes.
    pub fn header<'a>(&self, data: &'a [u8]) -> Result<&'a [u8]> {
        Ok(&data[self.range(data, self.header_offset, self.header_size)?])
    }

    /// The object's data bytes.
    pub fn data<'a>(&self, data: &'a [u8]) -> Result<&'a [u8]> {
        Ok(&data[self.range(data, self.data_offset, self.data_size)?])
    }
}

/// The parsed tables of an Unrealfile.
#[derive(Debug, Clone)]
pub struct Unrealfile {
    pub version: i32,
    pub names: Vec<NameTableEntry>,
    pub objects: Vec<UnrealfileObject>,
    names_offset: u32,
    objects_offset: u32,
}

impl Unrealfile {
    /// Whether `data` starts with the Unrealfile signature.
    pub fn is_unrealfile(data: &[u8]) -> bool {
        data.starts_with(UNREALFILE_SIGNATURE)
    }

    pub fn parse(data: &[u8]) -> Result<Self> {
        let mut r = BinaryReader::new(data);
        r.skip(32)?;
        let version = r.read_i32()?;
        let object_count = table_count(&mut r, data.len(), "object")?;
        let name_count = table_count(&mut r, data.len(), "name")?;
        let names_offset = r.read_u32()?;
        let objects_offset = r.read_u32()?;

        r.seek(names_offset as u64);
        let mut names = Vec::with_capacity(name_count);
        for _ in 0..name_count {
            let name = read_cstring(&mut r)?;
            let flags = r.read_u32()? as u64;
            names.push(NameTableEntry {
                name,
                flags,
                ..Default::default()
            });
        }

        r.seek(objects_offset as u64);
        let mut objects = Vec::with_capacity(object_count);
        for _ in 0..object_count {
            let name = read_name(&mut r, &names)?;
            if version >= VERSION_OBJECT_PACKAGE {
                r.skip(2)?;
            }
            let class = read_name(&mut r, &names)?;
            let flags = r.read_u32()?;
            let header_offset = r.read_u32()?;
            let mut object = UnrealfileObject {
                name,
                class,
                flags,
                header_offset,
                header_size: 0,
                data_offset: 0,
                data_size: 0,
            };
            if header_offset != 0 {
                let _crc = r.read_u32()?;
                object.data_offset = r.read_u32()?;
                object.header_size = r.read_u32()?;
                object.data_size = r.read_u32()?;
                if object.class == "Class" {
                    r.skip(14)?; // class preload: parent, package, flags, header size
                }
            }
            objects.push(object);
        }
        Ok(Unrealfile {
            version,
            names,
            objects,
            names_offset,
            objects_offset,
        })
    }

    /// The name a `u16` name index refers to (0 = None).
    pub fn name(&self, index: u16) -> Result<&str> {
        name_at(&self.names, index, 0)
    }

    /// The object a `u32` object reference points at (`None` for null).
    pub fn object(&self, reference: u32) -> Result<Option<&UnrealfileObject>> {
        if reference == 0 {
            return Ok(None);
        }
        self.objects
            .get(reference as usize - 1)
            .map(Some)
            .ok_or(ParseError::IndexOutOfRange {
                offset: 0,
                index: reference as i64,
                len: self.objects.len(),
            })
    }

    /// The object behind an export of [`Unrealfile::to_package`].
    pub fn export_object(&self, export: &ExportEntry) -> Result<&UnrealfileObject> {
        self.objects
            .iter()
            .find(|o| o.header_offset != 0 && o.header_offset as i64 == export.serial_offset)
            .ok_or_else(|| ParseError::MissingExport {
                name: export.object_name.clone(),
            })
    }

    /// Translate a file object reference into the [`Package`] numbering of
    /// [`Unrealfile::to_package`]: exports are the non-import objects in
    /// file order. A reference to an import (an object in another file)
    /// comes back as `Null`.
    pub fn package_ref(&self, reference: u32) -> ObjectRef {
        let Some(index) = (reference as usize).checked_sub(1) else {
            return ObjectRef::Null;
        };
        match self.objects.get(index) {
            Some(o) if o.header_offset != 0 => ObjectRef::Export(
                self.objects[..index]
                    .iter()
                    .filter(|o| o.header_offset != 0)
                    .count() as u32,
            ),
            _ => ObjectRef::Null,
        }
    }

    /// Present the tables as a UE1 [`Package`] so every package consumer
    /// (list, info, scan, batch, the viewer) sees the objects. Classes are
    /// stored by name, so each distinct class becomes an import the exports
    /// point at; the file's own imports follow them. An export's
    /// `serial_offset` is its header offset and `serial_size` its header
    /// plus data size.
    pub fn to_package(&self) -> Package {
        let mut imports: Vec<ImportEntry> = Vec::new();
        let mut exports = Vec::new();
        for object in &self.objects {
            let class = imports
                .iter()
                .position(|i| i.class_name == "Class" && i.object_name == object.class)
                .unwrap_or_else(|| {
                    imports.push(ImportEntry {
                        class_package: String::new(),
                        class_name: "Class".into(),
                        outer: ObjectRef::Null,
                        object_name: object.class.clone(),
                    });
                    imports.len() - 1
                });
            if object.header_offset != 0 {
                exports.push(ExportEntry {
                    class: ObjectRef::Import(class as u32),
                    super_field: ObjectRef::Null,
                    archetype: ObjectRef::Null,
                    outer: ObjectRef::Null,
                    object_name: object.name.clone(),
                    flags: object.flags as u64,
                    serial_size: object.header_size as i64 + object.data_size as i64,
                    serial_offset: object.header_offset as i64,
                });
            }
        }
        imports.extend(
            self.objects
                .iter()
                .filter(|o| o.header_offset == 0)
                .map(|o| ImportEntry {
                    class_package: String::new(),
                    class_name: o.class.clone(),
                    outer: ObjectRef::Null,
                    object_name: o.name.clone(),
                }),
        );
        Package {
            header: PackageHeader {
                tag: UNREALFILE_TAG,
                generation: EngineGeneration::Ue1,
                version: self.version,
                licensee_version: 0,
                legacy_file_version: 0,
                file_version_ue4: 0,
                file_version_ue5: 0,
                total_header_size: 0,
                custom_versions: Vec::new(),
                folder_name: String::new(),
                package_flags: 0,
                name_count: self.names.len() as i32,
                name_offset: self.names_offset as i32,
                export_count: exports.len() as i32,
                export_offset: self.objects_offset as i32,
                import_count: imports.len() as i32,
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
            },
            names: self.names.clone(),
            imports,
            exports,
            reverse_bytes: false,
            source_dir: None,
        }
    }
}

/// A table count, rejected when it cannot fit in the file.
fn table_count(r: &mut BinaryReader, file_len: usize, what: &str) -> Result<usize> {
    let offset = r.position();
    let count = r.read_i32()?;
    usize::try_from(count)
        .ok()
        .filter(|&n| n <= file_len)
        .ok_or_else(|| ParseError::InvalidData {
            offset,
            message: format!("implausible Unrealfile {what} count {count}"),
        })
}

fn read_cstring(r: &mut BinaryReader) -> Result<String> {
    let offset = r.position();
    let mut bytes = Vec::new();
    loop {
        match r.read_u8()? {
            0 => break,
            b => bytes.push(b),
        }
        super::name_table::check_name_len(bytes.len(), offset)?;
    }
    Ok(bytes.iter().map(|&b| b as char).collect())
}

fn name_at(names: &[NameTableEntry], index: u16, offset: u64) -> Result<&str> {
    match index {
        0 => Ok("None"),
        i => {
            names
                .get(i as usize - 1)
                .map(|n| n.name.as_str())
                .ok_or(ParseError::IndexOutOfRange {
                    offset,
                    index: i as i64,
                    len: names.len(),
                })
        }
    }
}

fn read_name(r: &mut BinaryReader, names: &[NameTableEntry]) -> Result<String> {
    let offset = r.position();
    let index = r.read_u16()?;
    name_at(names, index, offset).map(str::to_owned)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// One object of [`build_unrealfile`]: name, class, header and data bytes
    /// (`None` for an import).
    pub(crate) type TestObject<'a> = (&'a str, &'a str, Option<(Vec<u8>, Vec<u8>)>);

    /// Serialize a minimal Unrealfile. `names` must list every object and
    /// class name; object bytes are laid out data first, then header, the
    /// way the engine saves a database object.
    pub(crate) fn build_unrealfile(
        version: i32,
        names: &[&str],
        objects: &[TestObject],
    ) -> Vec<u8> {
        let name_index = |n: &str| names.iter().position(|x| *x == n).unwrap() as u16 + 1;
        let mut out = vec![0u8; 56];
        out[..UNREALFILE_SIGNATURE.len()].copy_from_slice(UNREALFILE_SIGNATURE);
        let names_offset = out.len() as u32;
        for name in names {
            out.extend_from_slice(name.as_bytes());
            out.push(0);
            out.extend_from_slice(&7u32.to_le_bytes());
        }
        let mut table = Vec::new();
        for (name, class, bytes) in objects {
            table.extend_from_slice(&name_index(name).to_le_bytes());
            if version >= VERSION_OBJECT_PACKAGE {
                table.extend_from_slice(&0u16.to_le_bytes());
            }
            table.extend_from_slice(&name_index(class).to_le_bytes());
            table.extend_from_slice(&0x70011u32.to_le_bytes());
            let Some((header, data)) = bytes else {
                table.extend_from_slice(&0u32.to_le_bytes());
                continue;
            };
            let data_offset = out.len() as u32;
            out.extend_from_slice(data);
            let header_offset = out.len() as u32;
            out.extend_from_slice(header);
            for v in [
                header_offset,
                0,
                data_offset,
                header.len() as u32,
                data.len() as u32,
            ] {
                table.extend_from_slice(&v.to_le_bytes());
            }
            if *class == "Class" {
                table.extend_from_slice(&[0u8; 14]);
            }
        }
        let objects_offset = out.len() as u32;
        out.extend_from_slice(&table);
        let summary = [
            version as u32,
            objects.len() as u32,
            names.len() as u32,
            names_offset,
            objects_offset,
            0,
        ];
        for (i, v) in summary.iter().enumerate() {
            out[32 + i * 4..36 + i * 4].copy_from_slice(&v.to_le_bytes());
        }
        out
    }

    #[test]
    fn limits_names_before_copying_object_fields() {
        let name = "A".repeat(1024);
        let data = build_unrealfile(23, &[&name], &[(&name, &name, None)]);
        assert!(matches!(
            Unrealfile::parse(&data),
            Err(ParseError::InvalidStringLength { .. })
        ));
    }

    #[test]
    fn parses_v23_and_v25_tables_into_a_package() {
        for version in [23, 25] {
            let names = ["Class", "Mesh", "Palette", "Krall", "Actor"];
            let objects = [
                ("Actor", "Class", Some((vec![0u8; 94], vec![1, 2, 3]))),
                ("Krall", "Palette", None),
                ("Krall", "Mesh", Some((vec![9u8; 143], Vec::new()))),
            ];
            let data = build_unrealfile(version, &names, &objects);
            assert!(Unrealfile::is_unrealfile(&data));

            let file = Unrealfile::parse(&data).unwrap();
            assert_eq!(file.version, version);
            assert_eq!(file.names.len(), 5);
            assert_eq!(file.names[3].flags, 7);
            assert_eq!(file.objects.len(), 3);
            assert_eq!(file.objects[0].data(&data).unwrap(), [1, 2, 3]);
            assert_eq!(file.objects[2].header(&data).unwrap(), [9u8; 143]);
            assert!(file.objects[1].header(&data).is_err());
            assert_eq!(file.name(4).unwrap(), "Krall");
            assert_eq!(file.name(0).unwrap(), "None");
            assert!(file.name(6).is_err());
            // Object refs are 1-based into the mixed table; exports skip imports.
            assert_eq!(file.package_ref(0), ObjectRef::Null);
            assert_eq!(file.package_ref(1), ObjectRef::Export(0));
            assert_eq!(file.package_ref(2), ObjectRef::Null);
            assert_eq!(file.package_ref(3), ObjectRef::Export(1));

            let pkg = Package::parse(&data).unwrap();
            assert_eq!(pkg.header.tag, UNREALFILE_TAG);
            assert_eq!(pkg.header.generation, EngineGeneration::Ue1);
            assert_eq!(pkg.header.version, version);
            assert_eq!(pkg.exports.len(), 2);
            let mesh = &pkg.exports[1];
            assert_eq!(mesh.object_name, "Krall");
            assert_eq!(crate::assets::common::export_class_name(&pkg, mesh), "Mesh");
            assert_eq!(mesh.serial_size, 143);
            assert_eq!(pkg.exports[0].serial_size, 97);
            assert_eq!(file.export_object(mesh).unwrap(), &file.objects[2]);
            // Three class imports, then the file's one real import.
            assert_eq!(pkg.imports.len(), 4);
            assert_eq!(pkg.imports[3].class_name, "Palette");
            assert_eq!(pkg.imports[3].object_name, "Krall");
        }
    }

    #[test]
    fn rejects_truncated_and_implausible_tables() {
        let data = build_unrealfile(23, &["Class"], &[("Class", "Class", None)]);
        assert!(Unrealfile::parse(&data[..data.len() - 2]).is_err());
        let mut bad = data.clone();
        bad[36..40].copy_from_slice(&i32::MAX.to_le_bytes());
        assert!(Unrealfile::parse(&bad).is_err());
    }
}
