//! Top-level `Package`: header + name/import/export tables tied together.

use std::path::Path;

use crate::binary::{BinaryReader, Endianness};
use crate::compression::{self, CompressionCodec};
use crate::error::Result;
use crate::package::export_table::{read_export_table, ExportEntry};
use crate::package::header::{CompressedChunk, PackageHeader};
use crate::package::import_table::{read_import_table, ImportEntry};
use crate::package::name_table::{read_name_table, NameTableEntry};

#[derive(Debug, Clone)]
pub struct Package {
    pub header: PackageHeader,
    pub names: Vec<NameTableEntry>,
    pub imports: Vec<ImportEntry>,
    pub exports: Vec<ExportEntry>,
    /// True when the package tag was byte-swapped, i.e. a big-endian
    /// (console-cooked) UE3 package.
    pub reverse_bytes: bool,
}

impl Package {
    /// Parses a package from an in-memory byte buffer.
    ///
    /// For UE4/5 packages split into `.uasset` + `.uexp`, pass the two
    /// files concatenated (see [`Package::open`]): export `SerialOffset`
    /// values are absolute offsets into the original, unsplit package, which
    /// is exactly what `.uasset` followed by `.uexp` reconstructs.
    ///
    /// Deliberately does *not* attempt automatic whole-package
    /// decompression for "fully compressed" UE3 packages (where the header
    /// and tables themselves, not just export payloads, are inside a
    /// compressed chunk): the embedded header's own compression fields
    /// describe the compression that produced the bytes we'd be re-parsing,
    /// which is ambiguous to unwind generically without a confirmed real
    /// sample to validate against. Per-export decompression (the common
    /// case — compressed bulk data inside an otherwise plain package) is
    /// available via [`Package::decompress_chunk`] once a later stage needs
    /// to materialize a specific export's bytes.
    pub fn parse(data: &[u8]) -> Result<Self> {
        let mut r = BinaryReader::new(data);
        let header = PackageHeader::parse(&mut r)?;
        let names = read_name_table(&mut r, &header)?;
        let imports = read_import_table(&mut r, &header, &names)?;
        let exports = read_export_table(&mut r, &header, &names)?;
        let reverse_bytes = r.endianness() == Endianness::Big;

        Ok(Package {
            header,
            names,
            imports,
            exports,
            reverse_bytes,
        })
    }

    /// Opens a package from disk: [`Package::read_bytes`] then
    /// [`Package::parse`].
    pub fn open(path: &Path) -> std::io::Result<(Self, Vec<u8>)> {
        let data = Self::read_bytes(path)?;
        let package = Self::parse(&data).map_err(std::io::Error::other)?;
        Ok((package, data))
    }

    /// Reads a package's bytes from disk. If `path` has a UE4/5-style
    /// companion `.uexp` file (same stem, `.uexp` extension) sitting next to
    /// it, the two are concatenated, matching the format's own offset
    /// convention. A UT2004 `.uz2` redirect file is decompressed first, so it
    /// opens like the package it holds.
    pub fn read_bytes(path: &Path) -> std::io::Result<Vec<u8>> {
        let mut data = std::fs::read(path)?;
        if crate::compression::uz2::is_uz2_path(path) {
            data = crate::compression::uz2::decompress(&data).map_err(std::io::Error::other)?;
        }

        let uexp_path = path.with_extension("uexp");
        if uexp_path != path && uexp_path.is_file() {
            let uexp = std::fs::read(&uexp_path)?;
            data.extend_from_slice(&uexp);
        }
        Ok(data)
    }

    /// Find an export entry by object name (case-insensitive).
    pub fn export_by_name(&self, name: &str) -> Option<&ExportEntry> {
        self.exports
            .iter()
            .find(|e| e.object_name.eq_ignore_ascii_case(name))
    }

    /// Read a texture export by name, dispatching to the per-engine reader.
    ///
    /// This is the public entry point the convert path uses. It resolves the
    /// export by name, then calls the generation-aware `assets::read_texture`
    /// with the raw package bytes.
    pub fn texture_by_name(&self, name: &str, raw: &[u8]) -> Result<crate::ir::texture::IrTexture> {
        let idx = self
            .exports
            .iter()
            .position(|e| e.object_name.eq_ignore_ascii_case(name))
            .ok_or_else(|| crate::error::ParseError::MissingExport { name: name.into() })?;
        crate::assets::read_texture(raw, self, idx)
    }

    /// Read a material export by name.
    ///
    /// Not implemented yet: material readers for UE1-UE5 do not exist in this
    /// commit. Once they do, this becomes the public entry point the convert
    /// path uses.
    pub fn material_by_name(
        &self,
        _name: &str,
        _raw: &[u8],
    ) -> Result<crate::ir::material::IrMaterial> {
        Err(crate::error::ParseError::NotImplemented {
            offset: 0,
            message: "material reading is not implemented yet".into(),
        })
    }

    /// Decompresses one entry from the package's UE3 compressed-chunk
    /// table against the raw file bytes it was read from. See the codec
    /// notes in `compression/mod.rs`, particularly for LZX.
    pub fn decompress_chunk(&self, chunk: &CompressedChunk, file_data: &[u8]) -> Result<Vec<u8>> {
        let codec = CompressionCodec::from_flags(self.header.compression_flags.unwrap_or(0));
        let start = chunk.compressed_offset as usize;
        let end = start + chunk.compressed_size.max(0) as usize;
        let bytes = file_data
            .get(start..end)
            .ok_or(crate::error::ParseError::UnexpectedEof {
                offset: start as u64,
                needed: chunk.compressed_size.max(0) as usize,
                available: file_data.len().saturating_sub(start),
            })?;
        compression::decompress(codec, bytes, chunk.uncompressed_size.max(0) as usize)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::binary::BinaryWriter;
    use crate::package::compact_index::write_compact_index;
    use crate::package::header::PACKAGE_FILE_TAG;
    use crate::package::primitives::write_fstring_compact;

    pub fn build_minimal_ue1_package() -> Vec<u8> {
        // Header (UE1 v68: no folder name; GUID + generation count tail)
        let mut w = BinaryWriter::new();
        w.write_u32(PACKAGE_FILE_TAG);
        w.write_u16(68); // version -> UE1
        w.write_u16(0); // licensee
        w.write_u32(0); // package flags
        w.write_i32(2); // name count
        let name_offset_pos = w.position();
        w.write_i32(0); // name offset (patched)
        w.write_i32(1); // export count
        let export_offset_pos = w.position();
        w.write_i32(0); // export offset (patched)
        w.write_i32(1); // import count
        let import_offset_pos = w.position();
        w.write_i32(0); // import offset (patched)

        // v>=68 tail: GUID + generation count (0).
        w.write_u32(0);
        w.write_u32(0);
        w.write_u32(0);
        w.write_u32(0);
        w.write_i32(0);

        let name_offset = w.position();
        write_fstring_compact(&mut w, "Core");
        w.write_u32(0);
        write_fstring_compact(&mut w, "MyThing");
        w.write_u32(0);

        let import_offset = w.position();
        write_compact_index(&mut w, 0); // class_package -> "Core"
        write_compact_index(&mut w, 0); // class_name -> "Core"
        w.write_i32(0); // outer -> null (plain int32 PackageIndex)
        write_compact_index(&mut w, 0); // object_name -> "Core"

        let export_offset = w.position();
        write_compact_index(&mut w, -1); // class -> import 0
        write_compact_index(&mut w, 0); // super
        w.write_i32(0); // outer -> null (plain int32 PackageIndex)
        write_compact_index(&mut w, 1); // object_name -> "MyThing"
        w.write_u32(0); // flags
        write_compact_index(&mut w, 0); // serial size

        w.patch_bytes(name_offset_pos, &(name_offset as i32).to_le_bytes());
        w.patch_bytes(export_offset_pos, &(export_offset as i32).to_le_bytes());
        w.patch_bytes(import_offset_pos, &(import_offset as i32).to_le_bytes());

        w.into_bytes()
    }

    #[test]
    fn parses_end_to_end_ue1_package() {
        let bytes = build_minimal_ue1_package();
        let package = Package::parse(&bytes).unwrap();
        assert_eq!(package.names.len(), 2);
        assert_eq!(package.imports.len(), 1);
        assert_eq!(package.exports.len(), 1);
        assert_eq!(package.exports[0].object_name, "MyThing");
        assert_eq!(package.imports[0].object_name, "Core");
    }

    #[test]
    fn truncated_package_returns_error_not_panic() {
        let mut bytes = build_minimal_ue1_package();
        bytes.truncate(bytes.len() / 2);
        assert!(Package::parse(&bytes).is_err());
    }
}
