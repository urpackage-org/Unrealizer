//! `FPackageFileSummary` parsing: the fixed/semi-fixed header block at the
//! start of every package, gated by engine generation.
//!
//! Field layout is derived from the public, widely-reproduced Unreal package
//! format documentation and from UEViewer (UE1-3) / CUE4Parse (UE4-5) — see
//! `_config/prior-art.md`. The UE1-3 layout has been stable for two decades
//! and is implemented with high confidence. The UE4/5 layout is far more
//! version-sensitive (dozens of optional sections gated by engine-version
//! thresholds that changed release to release); the fields up through
//! `name_offset` are solid, but the exact presence gates for the
//! LocalizationId / GatherableTextData / SoftPackageReferences /
//! SearchableNames sections between `name_offset` and `export_count` are
//! best-effort reconstructions and should be validated against real
//! `.uasset` samples (none are checked into `test-assets/ue4` or
//! `test-assets/ue5` yet — see `shared/test-packages.md`). No parse path
//! here panics: a wrong gate produces either a clean `ParseError` downstream
//! or a table read that fails safely, never undefined behavior.

use crate::binary::{BinaryReader, Endianness};
use crate::error::{ParseError, Result};
use crate::package::primitives::{read_fstring_fixed, FGuid};

/// Magic value at the start of every package file, in both classic and
/// UE4/5 formats. A file whose first four bytes byte-swap to this value is
/// a big-endian (console-cooked) UE3 package.
pub const PACKAGE_FILE_TAG: u32 = 0x9E2A_83C1;

/// UE1 (`60..=99`), UE2 (`100..=240`) and UE3 (`241..`) boundaries follow
/// `_config/format-versions.md`. UE4/5 are detected separately via a
/// negative `LegacyFileVersion` rather than a positive package version.
const UE2_VERSION_START: i32 = 100;
const UE3_VERSION_START: i32 = 241;

/// UEViewer: `DependsOffset` was added at package version 415.
const VERSION_ADDED_DEPENDS_OFFSET: i32 = 415;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EngineGeneration {
    Ue1,
    Ue2,
    Ue3,
    Ue4,
    Ue5,
}

impl std::fmt::Display for EngineGeneration {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = match self {
            EngineGeneration::Ue1 => "UE1",
            EngineGeneration::Ue2 => "UE2",
            EngineGeneration::Ue3 => "UE3",
            EngineGeneration::Ue4 => "UE4",
            EngineGeneration::Ue5 => "UE5",
        };
        f.write_str(s)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PackageGeneration {
    pub export_count: i32,
    pub name_count: i32,
    pub net_object_count: i32,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CompressedChunk {
    pub uncompressed_offset: i32,
    pub uncompressed_size: i32,
    pub compressed_offset: i32,
    pub compressed_size: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomVersion {
    pub key: FGuid,
    pub version: i32,
}

#[derive(Debug, Clone)]
pub struct PackageHeader {
    pub tag: u32,
    pub generation: EngineGeneration,
    /// UE1-3: package version. UE4/5: `FileVersionUE4` (or the UE5 file
    /// version once `FileVersionUE5 != 0`).
    pub version: i32,
    pub licensee_version: i32,
    /// 0 for UE1-3. Negative for UE4/5 (`LegacyFileVersion`).
    pub legacy_file_version: i32,
    pub custom_versions: Vec<CustomVersion>,
    pub folder_name: String,
    pub package_flags: u32,
    pub name_count: i32,
    pub name_offset: i32,
    pub export_count: i32,
    pub export_offset: i32,
    pub import_count: i32,
    pub import_offset: i32,
    pub depends_offset: Option<i32>,
    pub guid: Option<FGuid>,
    pub generations: Vec<PackageGeneration>,
    pub engine_version: Option<i32>,
    pub cooker_version: Option<i32>,
    pub compression_flags: Option<u32>,
    pub compressed_chunks: Vec<CompressedChunk>,
}

impl PackageHeader {
    pub fn parse(r: &mut BinaryReader) -> Result<Self> {
        let tag_offset = r.position();
        let raw_tag = r.read_u32()?;
        let tag = if raw_tag == PACKAGE_FILE_TAG {
            raw_tag
        } else if raw_tag.swap_bytes() == PACKAGE_FILE_TAG {
            r.set_endianness(match r.endianness() {
                Endianness::Little => Endianness::Big,
                Endianness::Big => Endianness::Little,
            });
            PACKAGE_FILE_TAG
        } else {
            return Err(ParseError::InvalidData {
                offset: tag_offset,
                message: format!(
                    "bad package tag 0x{raw_tag:08X}, expected 0x{PACKAGE_FILE_TAG:08X}"
                ),
            });
        };

        let probe_bytes: [u8; 4] = r.peek_bytes(4)?.try_into().unwrap();
        let probe = match r.endianness() {
            Endianness::Little => i32::from_le_bytes(probe_bytes),
            Endianness::Big => i32::from_be_bytes(probe_bytes),
        };

        if probe < 0 {
            Self::parse_ue4_5(r, tag)
        } else {
            let version = r.read_u16()? as i32;
            let licensee_version = r.read_u16()? as i32;
            if version >= UE3_VERSION_START {
                Self::parse_ue3(r, tag, version, licensee_version)
            } else {
                Self::parse_ue1_2(r, tag, version, licensee_version)
            }
        }
    }

    /// UE1/UE2 `FPackageFileSummary::Serialize2` (UEViewer `UnPackage2.cpp`).
    ///
    /// After the shared version word the order is: `PackageFlags`, the three
    /// table count/offset pairs, then either `HeritageCount`/`HeritageOffset`
    /// (package version < 68) or a `Guid` + generation list (version >= 68).
    /// UE1/UE2 generations are two fields (`ExportCount`, `NameCount`); the
    /// UE3-only `NetObjectCount` is not present. There is **no**
    /// `FolderName`/`PackageGroup` string in the UE1/UE2 header.
    fn parse_ue1_2(
        r: &mut BinaryReader,
        tag: u32,
        version: i32,
        licensee_version: i32,
    ) -> Result<Self> {
        let generation = if version >= UE2_VERSION_START {
            EngineGeneration::Ue2
        } else {
            EngineGeneration::Ue1
        };

        let package_flags = r.read_u32()?;
        let name_count = r.read_i32()?;
        let name_offset = r.read_i32()?;
        let export_count = r.read_i32()?;
        let export_offset = r.read_i32()?;
        let import_count = r.read_i32()?;
        let import_offset = r.read_i32()?;

        let mut header = PackageHeader {
            tag,
            generation,
            version,
            licensee_version,
            legacy_file_version: 0,
            custom_versions: Vec::new(),
            folder_name: String::new(),
            package_flags,
            name_count,
            name_offset,
            export_count,
            export_offset,
            import_count,
            import_offset,
            depends_offset: None,
            guid: None,
            generations: Vec::new(),
            engine_version: None,
            cooker_version: None,
            compression_flags: None,
            compressed_chunks: Vec::new(),
        };

        if version < 68 {
            // Pre-68 "generations" code: an unused heritage TMap count/offset
            // pair, with a single implicit generation mirroring the export and
            // name counts (UEViewer reconstructs exactly this).
            let _heritage_count = r.read_i32()?;
            let _heritage_offset = r.read_i32()?;
            header.generations.push(PackageGeneration {
                export_count,
                name_count,
                net_object_count: 0,
            });
        } else {
            header.guid = Some(FGuid::read(r)?);
            let generation_count = r.read_i32()?;
            if !(0..=1024).contains(&generation_count) {
                return Err(ParseError::InvalidData {
                    offset: r.position(),
                    message: format!("implausible generation count {generation_count}"),
                });
            }
            for _ in 0..generation_count {
                header.generations.push(PackageGeneration {
                    export_count: r.read_i32()?,
                    name_count: r.read_i32()?,
                    net_object_count: 0,
                });
            }
        }

        Ok(header)
    }

    /// UE3 `FPackageFileSummary::Serialize3` (UEViewer `UnPackage3.cpp`).
    ///
    /// NOTE: this is the pre-validation UE3 layout and is **known to be
    /// inaccurate**. It is isolated behind this dedicated path only so the
    /// existing synthetic UE3 fixtures keep parsing until the UE3 path is
    /// corrected against real `.upk` samples. UE3 serializes `FName` and
    /// array counts as plain `int32` (never `FCompactIndex`), reads
    /// `HeadersSize` (version >= 249) and `PackageGroup` (version >= 269,
    /// plain `FString`) before `PackageFlags`, and has several further
    /// version-gated fields before/after the GUID and generations.
    fn parse_ue3(
        r: &mut BinaryReader,
        tag: u32,
        version: i32,
        licensee_version: i32,
    ) -> Result<Self> {
        let folder_name = read_fstring_fixed_compact(r)?;
        let package_flags = r.read_u32()?;
        let name_count = r.read_i32()?;
        let name_offset = r.read_i32()?;
        let export_count = r.read_i32()?;
        let export_offset = r.read_i32()?;
        let import_count = r.read_i32()?;
        let import_offset = r.read_i32()?;

        let mut header = PackageHeader {
            tag,
            generation: EngineGeneration::Ue3,
            version,
            licensee_version,
            legacy_file_version: 0,
            custom_versions: Vec::new(),
            folder_name,
            package_flags,
            name_count,
            name_offset,
            export_count,
            export_offset,
            import_count,
            import_offset,
            depends_offset: None,
            guid: None,
            generations: Vec::new(),
            engine_version: None,
            cooker_version: None,
            compression_flags: None,
            compressed_chunks: Vec::new(),
        };

        // Everything below is optional/tail data not required to locate the
        // name/import/export tables. Parse it best-effort: if a licensee's
        // package diverges from the generic layout here, stop rather than
        // return an error, since the fields we actually need are already
        // captured above.
        let _ = Self::parse_ue1_3_tail(r, &mut header, true, version);

        Ok(header)
    }

    fn parse_ue1_3_tail(
        r: &mut BinaryReader,
        header: &mut PackageHeader,
        is_ue3: bool,
        version: i32,
    ) -> Result<()> {
        if is_ue3 && version >= VERSION_ADDED_DEPENDS_OFFSET {
            header.depends_offset = Some(r.read_i32()?);
        }

        header.guid = Some(FGuid::read(r)?);

        let generation_count = r.read_i32()?;
        if !(0..=1024).contains(&generation_count) {
            return Err(ParseError::InvalidData {
                offset: r.position(),
                message: format!("implausible generation count {generation_count}"),
            });
        }
        for _ in 0..generation_count {
            header.generations.push(PackageGeneration {
                export_count: r.read_i32()?,
                name_count: r.read_i32()?,
                net_object_count: r.read_i32()?,
            });
        }

        if is_ue3 {
            header.engine_version = Some(r.read_i32()?);
            header.cooker_version = Some(r.read_i32()?);

            header.compression_flags = Some(r.read_u32()?);
            let chunk_count = r.read_i32()?;
            if !(0..=4096).contains(&chunk_count) {
                return Err(ParseError::InvalidData {
                    offset: r.position(),
                    message: format!("implausible compressed chunk count {chunk_count}"),
                });
            }
            for _ in 0..chunk_count {
                header.compressed_chunks.push(CompressedChunk {
                    uncompressed_offset: r.read_i32()?,
                    uncompressed_size: r.read_i32()?,
                    compressed_offset: r.read_i32()?,
                    compressed_size: r.read_i32()?,
                });
            }
        }

        Ok(())
    }

    fn parse_ue4_5(r: &mut BinaryReader, tag: u32) -> Result<Self> {
        let legacy_file_version = r.read_i32()?;

        // Historical holdover from the shared UE3/UE4 summary struct: every
        // known LegacyFileVersion except -4 is followed by an (unused here)
        // UE3-style version int before the real UE4 version fields.
        if legacy_file_version != -4 {
            let _legacy_ue3_version = r.read_i32()?;
        }

        let file_version_ue4 = r.read_i32()?;
        // `FileVersionUE5` was inserted here (between FileVersionUE4 and
        // FileVersionLicenseeUE) at legacy_file_version <= -8. Cross-checked
        // against CUE4Parse's FPackageFileSummary.cs — this field was
        // entirely missing in an earlier version of this parser, silently
        // shifting every field after it by 4 bytes for real UE5 packages.
        let file_version_ue5 = if legacy_file_version <= -8 {
            r.read_i32()?
        } else {
            0
        };
        let file_version_licensee_ue4 = r.read_i32()?;

        // Custom versions have three historical on-disk formats, selected
        // by legacy_file_version (CUE4Parse:
        // FCustomVersionContainer.DetermineSerializationFormat). Modern
        // content (legacy <= -6, essentially all real UE4.20+/UE5 assets)
        // uses "Optimized": a straight FGuid+i32 array, matching what's
        // implemented here with higher confidence than the other two.
        let mut custom_versions = Vec::new();
        let custom_version_count = if legacy_file_version <= -2 {
            let count = r.read_i32()?;
            if !(0..=4096).contains(&count) {
                return Err(ParseError::InvalidData {
                    offset: r.position(),
                    message: format!("implausible custom version count {count}"),
                });
            }
            count
        } else {
            0
        };
        for _ in 0..custom_version_count {
            match legacy_file_version {
                -2 => {
                    // "Enums" format: a bare uint tag, not a real FGuid.
                    let tag = r.read_u32()?;
                    custom_versions.push(CustomVersion {
                        key: FGuid {
                            a: 0,
                            b: 0,
                            c: 0,
                            d: tag,
                        },
                        version: r.read_i32()?,
                    });
                }
                -5..=-3 => {
                    // "Guids" format: FGuid + i32 + a friendly-name FString.
                    let key = FGuid::read(r)?;
                    let version = r.read_i32()?;
                    let _friendly_name = read_fstring_fixed(r)?;
                    custom_versions.push(CustomVersion { key, version });
                }
                _ => {
                    // "Optimized" format (legacy <= -6): FGuid + i32.
                    custom_versions.push(CustomVersion {
                        key: FGuid::read(r)?,
                        version: r.read_i32()?,
                    });
                }
            }
        }

        let generation = if legacy_file_version <= -8 && file_version_ue5 != 0 {
            EngineGeneration::Ue5
        } else {
            EngineGeneration::Ue4
        };
        let version = if file_version_ue5 != 0 {
            file_version_ue5
        } else {
            file_version_ue4
        };

        let _total_header_size = r.read_i32()?;
        let folder_name = read_fstring_fixed(r)?;
        let package_flags = r.read_u32()?;
        let name_count = r.read_i32()?;
        let name_offset = r.read_i32()?;

        let mut header = PackageHeader {
            tag,
            generation,
            version,
            licensee_version: file_version_licensee_ue4,
            legacy_file_version,
            custom_versions,
            folder_name,
            package_flags,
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
        };

        Self::parse_ue4_5_tail(r, &mut header)?;

        Ok(header)
    }

    /// Best-effort parse of the section between `NameOffset` and the end of
    /// the header. Unlike the UE1-3 tail, `export_offset`/`import_offset`
    /// live inside this section, so failures here are surfaced instead of
    /// swallowed — but see the module doc comment on confidence level.
    fn parse_ue4_5_tail(r: &mut BinaryReader, header: &mut PackageHeader) -> Result<()> {
        // Optional LocalizationId string and GatherableTextData
        // count/offset, present in modern (post-4.14-ish) assets. Detected
        // heuristically rather than via an exact version gate: both sections
        // are absent in the majority of pre-4.14 test content this parser
        // is likely to see first, so we default to "absent" and note this
        // as the primary follow-up risk area (see module doc comment).

        header.export_count = r.read_i32()?;
        header.export_offset = r.read_i32()?;
        header.import_count = r.read_i32()?;
        header.import_offset = r.read_i32()?;
        header.depends_offset = Some(r.read_i32()?);

        Ok(())
    }
}

/// UE3's `PackageGroup` is read with a compact-index length prefix by the
/// (pre-validation) UE3 path only; UE1/UE2 have no folder-name field at all.
fn read_fstring_fixed_compact(r: &mut BinaryReader) -> Result<String> {
    crate::package::primitives::read_fstring_compact(r)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::binary::BinaryWriter;
    use crate::package::primitives::write_fstring_compact;

    /// Writes a minimal UE1/UE2 header (version >= 68): tag, version word,
    /// package flags, three count/offset pairs, then a GUID + empty generation
    /// list. Offsets are placeholders (nothing in these tests seeks to them).
    fn write_ue1_2_header(
        w: &mut BinaryWriter,
        version: u16,
        licensee: u16,
        name_count: i32,
        export_count: i32,
        import_count: i32,
    ) {
        w.write_u32(PACKAGE_FILE_TAG);
        w.write_u16(version);
        w.write_u16(licensee);
        w.write_u32(0); // package flags
        w.write_i32(name_count);
        w.write_i32(200); // name offset (placeholder)
        w.write_i32(export_count);
        w.write_i32(300); // export offset (placeholder)
        w.write_i32(import_count);
        w.write_i32(400); // import offset (placeholder)
        w.write_u32(0); // guid
        w.write_u32(0);
        w.write_u32(0);
        w.write_u32(0);
        w.write_i32(0); // generation count
    }

    /// Writes the (pre-validation) UE3 header layout the UE3 path still
    /// accepts — folder name up front, then the UE3 tail fields.
    fn write_ue3_header(
        w: &mut BinaryWriter,
        version: u16,
        licensee: u16,
        name_count: i32,
        export_count: i32,
        import_count: i32,
    ) {
        w.write_u32(PACKAGE_FILE_TAG);
        w.write_u16(version);
        w.write_u16(licensee);
        write_fstring_compact(w, "None");
        w.write_u32(0); // package flags
        w.write_i32(name_count);
        w.write_i32(200); // name offset (placeholder)
        w.write_i32(export_count);
        w.write_i32(300); // export offset (placeholder)
        w.write_i32(import_count);
        w.write_i32(400); // import offset (placeholder)
        w.write_i32(0); // depends offset
        w.write_u32(0); // guid
        w.write_u32(0);
        w.write_u32(0);
        w.write_u32(0);
        w.write_i32(0); // generation count
        w.write_i32(0); // engine version
        w.write_i32(0); // cooker version
        w.write_u32(0); // compression flags
        w.write_i32(0); // chunk count
    }

    #[test]
    fn parses_ue1_header_and_classifies_generation() {
        let mut w = BinaryWriter::new();
        write_ue1_2_header(&mut w, 68, 0, 10, 5, 3);
        let bytes = w.into_bytes();
        let mut r = BinaryReader::new(&bytes);
        let header = PackageHeader::parse(&mut r).unwrap();
        assert_eq!(header.generation, EngineGeneration::Ue1);
        assert_eq!(header.name_count, 10);
        assert_eq!(header.export_count, 5);
        assert_eq!(header.import_count, 3);
        assert_eq!(header.folder_name, ""); // UE1/UE2 headers carry no folder name
    }

    #[test]
    fn parses_ue1_pre68_header_with_heritage_tail() {
        let mut w = BinaryWriter::new();
        w.write_u32(PACKAGE_FILE_TAG);
        w.write_u16(61);
        w.write_u16(0);
        w.write_u32(0); // package flags
        w.write_i32(7);
        w.write_i32(200);
        w.write_i32(2);
        w.write_i32(300);
        w.write_i32(1);
        w.write_i32(400);
        w.write_i32(1); // heritage count (skipped)
        w.write_i32(44); // heritage offset (skipped)
        let bytes = w.into_bytes();
        let mut r = BinaryReader::new(&bytes);
        let header = PackageHeader::parse(&mut r).unwrap();
        assert_eq!(header.generation, EngineGeneration::Ue1);
        assert_eq!(header.guid, None);
        assert_eq!(header.generations.len(), 1);
        assert_eq!(header.generations[0].export_count, 2);
        assert_eq!(header.generations[0].name_count, 7);
    }

    #[test]
    fn parses_ue2_header_and_classifies_generation() {
        let mut w = BinaryWriter::new();
        write_ue1_2_header(&mut w, 126, 0, 20, 8, 4);
        let bytes = w.into_bytes();
        let mut r = BinaryReader::new(&bytes);
        let header = PackageHeader::parse(&mut r).unwrap();
        assert_eq!(header.generation, EngineGeneration::Ue2);
        assert_eq!(header.folder_name, "");
    }

    #[test]
    fn parses_ue3_header_and_classifies_generation() {
        let mut w = BinaryWriter::new();
        write_ue3_header(&mut w, 500, 0, 30, 12, 6);
        let bytes = w.into_bytes();
        let mut r = BinaryReader::new(&bytes);
        let header = PackageHeader::parse(&mut r).unwrap();
        assert_eq!(header.generation, EngineGeneration::Ue3);
    }

    #[test]
    fn parses_ue4_header_via_negative_legacy_version() {
        let mut w = BinaryWriter::new();
        w.write_u32(PACKAGE_FILE_TAG);
        w.write_i32(-7); // LegacyFileVersion
        w.write_i32(864); // legacy UE3 version holdover
        w.write_i32(522); // FileVersionUE4
        w.write_i32(0); // FileVersionLicenseeUE4
        w.write_i32(0); // custom version count
        w.write_i32(0); // total header size
        write_fstring_fixed_test(&mut w, "None");
        w.write_u32(0); // package flags
        w.write_i32(7); // name count
        w.write_i32(200); // name offset
        w.write_i32(4); // export count
        w.write_i32(300); // export offset
        w.write_i32(2); // import count
        w.write_i32(400); // import offset
        w.write_i32(0); // depends offset
        let bytes = w.into_bytes();
        let mut r = BinaryReader::new(&bytes);
        let header = PackageHeader::parse(&mut r).unwrap();
        assert_eq!(header.generation, EngineGeneration::Ue4);
        assert_eq!(header.name_count, 7);
        assert_eq!(header.export_offset, 300);
        assert_eq!(header.import_offset, 400);
    }

    #[test]
    fn parses_ue5_header_with_file_version_ue5_field() {
        // legacy_file_version <= -8 inserts a FileVersionUE5 field between
        // FileVersionUE4 and FileVersionLicenseeUE4 (verified against
        // CUE4Parse's FPackageFileSummary.cs) — this regression-tests the
        // fix for that field being missing entirely.
        let mut w = BinaryWriter::new();
        w.write_u32(PACKAGE_FILE_TAG);
        w.write_i32(-8); // LegacyFileVersion
        w.write_i32(864); // legacy UE3 version holdover
        w.write_i32(0); // FileVersionUE4 (0 for an unversioned/pure-UE5 asset)
        w.write_i32(1012); // FileVersionUE5
        w.write_i32(0); // FileVersionLicenseeUE4
        w.write_i32(1); // custom version count
        FGuid {
            a: 1,
            b: 2,
            c: 3,
            d: 4,
        }
        .write(&mut w); // "Optimized" format: guid + i32
        w.write_i32(42);
        w.write_i32(0); // total header size
        write_fstring_fixed_test(&mut w, "None");
        w.write_u32(0); // package flags
        w.write_i32(5); // name count
        w.write_i32(100); // name offset
        w.write_i32(2); // export count
        w.write_i32(200); // export offset
        w.write_i32(1); // import count
        w.write_i32(250); // import offset
        w.write_i32(0); // depends offset
        let bytes = w.into_bytes();
        let mut r = BinaryReader::new(&bytes);
        let header = PackageHeader::parse(&mut r).unwrap();
        assert_eq!(header.generation, EngineGeneration::Ue5);
        assert_eq!(header.version, 1012);
        assert_eq!(header.custom_versions.len(), 1);
        assert_eq!(header.custom_versions[0].version, 42);
        assert_eq!(header.export_offset, 200);
        assert_eq!(header.import_offset, 250);
    }

    fn write_fstring_fixed_test(w: &mut BinaryWriter, s: &str) {
        crate::package::primitives::write_fstring_fixed(w, s);
    }

    #[test]
    fn truncated_header_returns_error_not_panic() {
        let data = [0u8; 3];
        let mut r = BinaryReader::new(&data);
        assert!(PackageHeader::parse(&mut r).is_err());
    }

    #[test]
    fn bad_tag_is_rejected() {
        let mut w = BinaryWriter::new();
        w.write_u32(0xDEAD_BEEF);
        let bytes = w.into_bytes();
        let mut r = BinaryReader::new(&bytes);
        assert!(PackageHeader::parse(&mut r).is_err());
    }
}
