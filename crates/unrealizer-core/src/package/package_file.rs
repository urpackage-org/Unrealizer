// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Top-level `Package`: header + name/import/export tables tied together.

use std::path::{Path, PathBuf};

use crate::binary::{BinaryReader, Endianness};
use crate::compression::{self, CompressionCodec};
use crate::diagnose::ExportKind;
use crate::error::{ParseError, Result};
use crate::package::export_table::{read_export_table, ExportEntry};
use crate::package::header::{
    CompressedChunk, EngineGeneration, PackageHeader, PKG_STORE_COMPRESSED,
};
use crate::package::import_table::{read_import_table, ImportEntry};
use crate::package::name_table::{read_name_table, NameTableEntry};
use crate::package::unrealfile::Unrealfile;

/// Upper bound on total decompressed size for a `PKG_StoreCompressed` UE3 package (512 MiB).
const MAX_DECOMPRESSED_PACKAGE_SIZE: usize = 512 << 20;

#[derive(Debug, Clone)]
pub struct Package {
    pub header: PackageHeader,
    pub names: Vec<NameTableEntry>,
    pub imports: Vec<ImportEntry>,
    pub exports: Vec<ExportEntry>,
    /// True when the package tag was byte-swapped, i.e. a big-endian
    /// (console-cooked) UE3 package.
    pub reverse_bytes: bool,
    /// Directory containing the on-disk package (populated by [`Package::open`]),
    /// used to locate companion UE3 `.tfc` texture caches.
    pub source_dir: Option<PathBuf>,
}

impl Package {
    /// Parses a package from an already-flat in-memory byte buffer.
    ///
    /// For UE4/5 packages split into `.uasset` + `.uexp`, pass the two
    /// files concatenated. For UE3 packages stored with `PKG_StoreCompressed`,
    /// prefer [`Package::open`] / [`Package::read_bytes`] (or call
    /// [`Package::decompress_if_compressed`] first). A 1997 alpha
    /// "Unrealfile" container is read through [`Unrealfile`].
    pub fn parse(data: &[u8]) -> Result<Self> {
        if Unrealfile::is_unrealfile(data) {
            return Ok(Unrealfile::parse(data)?.to_package());
        }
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
            source_dir: None,
        })
    }

    /// Parses a package whose name, import, and export tables immediately
    /// follow the summary header in sequence (ignoring the header's saved PC
    /// file offsets), as stored inside console `.lin` and `.dat` linear-load
    /// streams. Returns `(package, bytes_consumed)`.
    pub fn parse_sequential(data: &[u8]) -> Result<(Self, usize)> {
        let mut r = BinaryReader::new(data);
        let mut header = PackageHeader::parse(&mut r)?;
        header.name_offset = i32::try_from(r.position()).map_err(|_| ParseError::InvalidData {
            offset: r.position(),
            message: "sequential name_offset overflows i32".into(),
        })?;
        let names = read_name_table(&mut r, &header)?;
        header.import_offset =
            i32::try_from(r.position()).map_err(|_| ParseError::InvalidData {
                offset: r.position(),
                message: "sequential import_offset overflows i32".into(),
            })?;
        let imports = read_import_table(&mut r, &header, &names)?;
        header.export_offset =
            i32::try_from(r.position()).map_err(|_| ParseError::InvalidData {
                offset: r.position(),
                message: "sequential export_offset overflows i32".into(),
            })?;
        let exports = read_export_table(&mut r, &header, &names)?;
        let reverse_bytes = r.endianness() == Endianness::Big;
        let consumed = r.position() as usize;

        Ok((
            Package {
                header,
                names,
                imports,
                exports,
                reverse_bytes,
                source_dir: None,
            },
            consumed,
        ))
    }

    /// Opens a package from disk: [`Package::read_bytes`] then
    /// [`Package::parse`].
    pub fn open(path: &Path) -> std::io::Result<(Self, Vec<u8>)> {
        let data = Self::read_bytes(path)?;
        let package = Self::parse_from_path(&data, path).map_err(std::io::Error::other)?;
        Ok((package, data))
    }

    pub(crate) fn parse_from_path(data: &[u8], path: &Path) -> Result<Self> {
        let mut package = Self::parse(data)?;
        package.source_dir = path.parent().map(|p| {
            if p.as_os_str().is_empty() {
                PathBuf::from(".")
            } else {
                p.to_path_buf()
            }
        });
        Ok(package)
    }

    /// True when this package is cooked for UT3 Xbox 360 (`v514`,
    /// `licensee_version == 0`, big-endian).
    pub fn is_ut3_xbox360(&self) -> bool {
        self.reverse_bytes && self.header.version == 514 && self.header.licensee_version == 0
    }

    /// True when this package matches a verified big-endian Xbox 360 UE3 title
    /// allowlist (`v373..=374`, `v514`, `v533..=575`, `v689/10`,
    /// `v719..=828` and `v845..=846`), avoiding PS3 packages (`v512` and intermediate
    /// versions) whose linear textures would be mis-untiled.
    pub fn is_xbox360_ue3(&self) -> bool {
        self.reverse_bytes
            && self.header.generation == EngineGeneration::Ue3
            && matches!(
                (self.header.version, self.header.licensee_version),
                (373..=374, 0)
                    | (514, 0)
                    | (533..=575, 0)
                    | (689, 10)
                    | (719..=828, 0)
                    | (845..=846, 0)
            )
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
        Self::decompress_if_compressed(data).map_err(std::io::Error::other)
    }

    /// Reconstructs a flat, uncompressed UE3 package buffer when `data` is
    /// wrapped in a whole-file `FCompressedChunkHeader` stream (later
    /// Xbox 360 `Core.xxx`/`Engine.xxx`/`Startup.xxx` appearing as `BE v0/2`)
    /// or stored with `PKG_StoreCompressed` and non-empty `compressed_chunks`.
    /// Uncompressed or non-UE3 packages are returned unchanged without copying.
    pub fn decompress_if_compressed(mut data: Vec<u8>) -> Result<Vec<u8>> {
        if let Some((endianness, sum_u, codecs)) = detect_whole_file_chunk_stream(&data) {
            if sum_u <= 0 || (sum_u as usize) > MAX_DECOMPRESSED_PACKAGE_SIZE {
                return Err(ParseError::InvalidData {
                    offset: 12,
                    message: format!("implausible whole-file UE3 chunk size {sum_u}"),
                });
            }
            let expected = sum_u as usize;
            let mut first_err = None;
            let mut unwrapped = None;
            for codec in codecs {
                match compression::decompress_ue3_chunk(&data, expected, codec, endianness) {
                    Ok(decoded) if starts_with_package_tag(&decoded) => {
                        unwrapped = Some(decoded);
                        break;
                    }
                    Ok(_) => {}
                    Err(e) => {
                        first_err.get_or_insert(e);
                    }
                }
            }
            match unwrapped {
                Some(decoded) => data = decoded,
                None => {
                    return Err(first_err.unwrap_or(ParseError::UnsupportedCompression {
                        codec: "unknown whole-file UE3 chunk compression",
                    }));
                }
            }
        }

        let mut r = BinaryReader::new(&data);
        let Ok((header, patch)) = PackageHeader::parse_with_offsets(&mut r) else {
            return Ok(data);
        };
        let endianness = r.endianness();
        if header.generation != EngineGeneration::Ue3
            || (header.package_flags & PKG_STORE_COMPRESSED == 0)
            || header.compressed_chunks.is_empty()
        {
            return Ok(data);
        }

        let comp_flags = header.compression_flags.unwrap_or(0);
        let codec = CompressionCodec::from_flags(comp_flags);
        if codec == CompressionCodec::None && comp_flags != 0 {
            return Err(ParseError::UnsupportedCompression {
                codec: "unknown UE3 compression flag",
            });
        }

        let mut max_end = 0usize;
        let mut prefix_end = data.len();
        for chunk in &header.compressed_chunks {
            if chunk.uncompressed_offset < 0
                || chunk.uncompressed_size < 0
                || chunk.compressed_offset < 0
                || chunk.compressed_size < 0
            {
                return Err(ParseError::InvalidData {
                    offset: 0,
                    message: "negative offset or size in UE3 compressed chunk table".into(),
                });
            }
            let uo = chunk.uncompressed_offset as usize;
            let us = chunk.uncompressed_size as usize;
            let end = uo.checked_add(us).ok_or(ParseError::InvalidData {
                offset: 0,
                message: "UE3 compressed chunk uncompressed range overflows".into(),
            })?;
            max_end = max_end.max(end);
            prefix_end = prefix_end.min(uo);
        }
        if max_end > MAX_DECOMPRESSED_PACKAGE_SIZE {
            return Err(ParseError::InvalidData {
                offset: 0,
                message: format!("UE3 decompressed package size {max_end} exceeds 512 MiB cap"),
            });
        }

        let mut out = vec![0u8; max_end];
        let copy_len = prefix_end.min(data.len()).min(out.len());
        out[..copy_len].copy_from_slice(&data[..copy_len]);

        // Chunks decode independently: spread them over the CPU cores, each
        // straight into its own (disjoint) part of `out`.
        let mut jobs = Vec::with_capacity(header.compressed_chunks.len());
        for chunk in &header.compressed_chunks {
            let co = chunk.compressed_offset as usize;
            let cs = chunk.compressed_size as usize;
            let ce = co.checked_add(cs).ok_or(ParseError::InvalidData {
                offset: co as u64,
                message: "UE3 compressed chunk range overflows".into(),
            })?;
            let compressed = data.get(co..ce).ok_or(ParseError::UnexpectedEof {
                offset: co as u64,
                needed: cs,
                available: data.len().saturating_sub(co),
            })?;
            jobs.push((
                compressed,
                co,
                chunk.uncompressed_offset as usize,
                chunk.uncompressed_size as usize,
            ));
        }
        decode_chunks(&jobs, &mut out, codec, endianness)?;

        // Patch the header flags after all chunks have been written so a
        // chunk covering the prefix region cannot overwrite them.
        let write_u32 = |buf: &mut [u8], off: usize, val: u32| {
            if off + 4 <= buf.len() {
                let bytes = match endianness {
                    Endianness::Little => val.to_le_bytes(),
                    Endianness::Big => val.to_be_bytes(),
                };
                buf[off..off + 4].copy_from_slice(&bytes);
            }
        };
        write_u32(
            &mut out,
            patch.package_flags_offset,
            header.package_flags & !PKG_STORE_COMPRESSED,
        );
        if let Some(off) = patch.compression_flags_offset {
            write_u32(&mut out, off, 0);
        }
        if let Some(off) = patch.compressed_chunk_count_offset {
            write_u32(&mut out, off, 0);
        }

        Ok(out)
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
        let named = |e: &ExportEntry| e.object_name.eq_ignore_ascii_case(name);
        // One name can cover several classes (`v35` has a Class, Mesh,
        // Texture and Palette all named `Krall`): prefer the texture.
        let idx = self
            .exports
            .iter()
            .position(|e| {
                named(e)
                    && crate::assets::common::export_class_name(self, e)
                        .to_ascii_lowercase()
                        .ends_with("texture")
            })
            .or_else(|| {
                self.exports.iter().position(|e| {
                    named(e)
                        && ExportKind::of_class(&crate::assets::common::export_class_name(self, e))
                            == ExportKind::Texture
                })
            })
            .or_else(|| self.exports.iter().position(named))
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
        let start =
            usize::try_from(chunk.compressed_offset).map_err(|_| ParseError::InvalidData {
                offset: 0,
                message: format!(
                    "negative compressed chunk offset {}",
                    chunk.compressed_offset
                ),
            })?;
        let size = usize::try_from(chunk.compressed_size).map_err(|_| ParseError::InvalidData {
            offset: start as u64,
            message: format!("negative compressed chunk size {}", chunk.compressed_size),
        })?;
        let end = start.checked_add(size).ok_or(ParseError::InvalidData {
            offset: start as u64,
            message: "compressed chunk range overflows".into(),
        })?;
        let bytes = file_data.get(start..end).ok_or(ParseError::UnexpectedEof {
            offset: start as u64,
            needed: size,
            available: file_data.len().saturating_sub(start),
        })?;
        compression::decompress(codec, bytes, chunk.uncompressed_size.max(0) as usize)
    }
}

fn starts_with_package_tag(data: &[u8]) -> bool {
    let Some(bytes) = data.get(..4) else {
        return false;
    };
    let raw: [u8; 4] = bytes.try_into().unwrap();
    u32::from_le_bytes(raw) == crate::package::header::PACKAGE_FILE_TAG
        || u32::from_be_bytes(raw) == crate::package::header::PACKAGE_FILE_TAG
}

fn detect_whole_file_chunk_stream(data: &[u8]) -> Option<(Endianness, i32, [CompressionCodec; 3])> {
    if data.len() < 16 {
        return None;
    }
    let tag_bytes: [u8; 4] = data[0..4].try_into().unwrap();
    let bsz_bytes: [u8; 4] = data[4..8].try_into().unwrap();
    let sum_bytes: [u8; 4] = data[12..16].try_into().unwrap();
    let pkg_tag = crate::package::header::PACKAGE_FILE_TAG;
    let is_block_or_double_tag = |raw: [u8; 4], from: fn([u8; 4]) -> u32| {
        let v = from(raw);
        v == pkg_tag || matches!(v, 0x10000 | 0x20000)
    };
    if u32::from_be_bytes(tag_bytes) == pkg_tag
        && is_block_or_double_tag(bsz_bytes, u32::from_be_bytes)
    {
        return Some((
            Endianness::Big,
            i32::from_be_bytes(sum_bytes),
            [
                CompressionCodec::Lzx,
                CompressionCodec::Zlib,
                CompressionCodec::Lzo,
            ],
        ));
    }
    if u32::from_le_bytes(tag_bytes) == pkg_tag
        && is_block_or_double_tag(bsz_bytes, u32::from_le_bytes)
    {
        return Some((
            Endianness::Little,
            i32::from_le_bytes(sum_bytes),
            [
                CompressionCodec::Lzo,
                CompressionCodec::Zlib,
                CompressionCodec::Lzx,
            ],
        ));
    }
    None
}

/// Decode UE3 package chunks `(compressed, compressed offset, uncompressed
/// offset, uncompressed size)` into disjoint ranges of `out`. Report the
/// first decoding error in table order.
fn decode_chunks(
    jobs: &[(&[u8], usize, usize, usize)],
    out: &mut [u8],
    codec: CompressionCodec,
    endianness: Endianness,
) -> Result<()> {
    let decode_one = |&(compressed, co, _, us): &(&[u8], usize, usize, usize)| {
        let decoded = compression::decompress_ue3_chunk(compressed, us, codec, endianness)?;
        if decoded.len() != us {
            return Err(ParseError::InvalidData {
                offset: co as u64,
                message: format!(
                    "UE3 compressed chunk decoded to {} bytes, header expected {us}",
                    decoded.len()
                ),
            });
        }
        Ok(decoded)
    };
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
    let mut order: Vec<usize> = (0..jobs.len()).collect();
    order.sort_by_key(|&i| (jobs[i].2, jobs[i].3));
    let disjoint = order
        .windows(2)
        .all(|w| jobs[w[0]].2 + jobs[w[0]].3 <= jobs[w[1]].2);
    if !disjoint {
        return Err(ParseError::InvalidData {
            offset: 0,
            message: "overlapping UE3 chunk output ranges".into(),
        });
    }
    if threads < 2 || jobs.len() < 2 {
        for job in jobs {
            let decoded = decode_one(job)?;
            out[job.2..job.2 + job.3].copy_from_slice(&decoded);
        }
        return Ok(());
    }
    // Hand each chunk its own slice of `out`.
    let mut slots: Vec<Option<&mut [u8]>> = (0..jobs.len()).map(|_| None).collect();
    let mut rest = out;
    let mut base = 0usize;
    for &i in &order {
        let (_, _, uo, us) = jobs[i];
        let tail = std::mem::take(&mut rest);
        let (_, from) = tail.split_at_mut(uo - base);
        let (mine, after) = from.split_at_mut(us);
        slots[i] = Some(mine);
        rest = after;
        base = uo + us;
    }
    let slots: Vec<std::sync::Mutex<Option<&mut [u8]>>> =
        slots.into_iter().map(std::sync::Mutex::new).collect();
    let errors: Vec<std::sync::Mutex<Option<ParseError>>> =
        jobs.iter().map(|_| std::sync::Mutex::new(None)).collect();
    let next = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..threads.min(jobs.len()) {
            scope.spawn(|| loop {
                let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let Some(job) = jobs.get(i) else { break };
                match decode_one(job) {
                    Ok(decoded) => {
                        if let Some(dst) = slots[i].lock().unwrap().take() {
                            dst.copy_from_slice(&decoded);
                        }
                    }
                    Err(e) => *errors[i].lock().unwrap() = Some(e),
                }
            });
        }
    });
    match errors.into_iter().find_map(|e| e.into_inner().unwrap()) {
        Some(e) => Err(e),
        None => Ok(()),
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
    fn limits_names_before_import_and_export_lookup() {
        use crate::package::fixtures::{minimal_compact_package, minimal_ue3_package};
        for len in [1023, 1024] {
            let name = "A".repeat(len);
            for data in [
                minimal_compact_package(68, false, "Mesh", &name),
                minimal_ue3_package(512, &name, "Rock"),
            ] {
                assert_eq!(Package::parse(&data).is_ok(), len < 1024);
            }
        }
    }

    #[test]
    fn numbered_table_names_keep_their_suffix() {
        use crate::package::fixtures::minimal_ue3_package;
        let data = minimal_ue3_package(512, "StaticMesh", "Rock");
        let h = PackageHeader::parse(&mut BinaryReader::new(&data)).unwrap();
        let mut numbered = data;
        // The number follows each FName index.
        for at in [h.import_offset as usize + 24, h.export_offset as usize + 16] {
            numbered[at..at + 4].copy_from_slice(&3i32.to_le_bytes());
        }
        let pkg = Package::parse(&numbered).unwrap();
        assert!(pkg.imports[0].object_name.ends_with("_2"));
        assert_eq!(pkg.exports[0].object_name, "Rock_2");
    }

    #[test]
    fn ue1_outer_index_starts_at_version_50() {
        use crate::package::ObjectRef;
        // A v50 import row: two names, int32 PackageIndex, object name.
        let mut data = build_minimal_ue1_package();
        let h = PackageHeader::parse(&mut BinaryReader::new(&data)).unwrap();
        data[4..6].copy_from_slice(&50u16.to_le_bytes());
        let at = h.import_offset as usize;
        data.truncate(at);
        data.extend([0, 0, 0xFE, 0xFF, 0xFF, 0xFF, 0]);
        let mut h = h;
        h.version = 50;
        h.import_count = 1;
        let names =
            crate::package::name_table::read_name_table(&mut BinaryReader::new(&data), &h).unwrap();
        let imports = crate::package::import_table::read_import_table(
            &mut BinaryReader::new(&data),
            &h,
            &names,
        )
        .unwrap();
        assert_eq!(imports[0].outer, ObjectRef::Import(1));
    }

    #[test]
    fn rejects_negative_table_counts() {
        for at in [12, 20, 28] {
            let mut data = build_minimal_ue1_package();
            for offset in [12, 20, 28] {
                data[offset..offset + 4].fill(0);
            }
            data[at..at + 4].copy_from_slice(&(-1i32).to_le_bytes());
            assert!(Package::parse(&data).is_err(), "count at {at}");
        }
    }

    #[test]
    fn rejects_negative_import_and_export_names() {
        let data = build_minimal_ue1_package();
        let h = PackageHeader::parse(&mut BinaryReader::new(&data)).unwrap();
        for at in [h.import_offset, h.export_offset + 6] {
            let mut bad = data.clone();
            bad[at as usize] = 0x81; // compact -1
            assert!(matches!(
                Package::parse(&bad),
                Err(ParseError::IndexOutOfRange { index: -1, .. })
            ));
        }
    }

    #[test]
    fn truncated_package_returns_error_not_panic() {
        let mut bytes = build_minimal_ue1_package();
        bytes.truncate(bytes.len() / 2);
        assert!(Package::parse(&bytes).is_err());
    }

    #[test]
    fn texture_lookup_prefers_supported_classes_with_duplicate_names() {
        let mut data = BinaryWriter::new();
        for word in [
            0, 1, 0, 2, 0, 8, 0, 3, 0, 0, 0, // NetIndex, Format = PF_DXT5, None
            0, 0, 0, 0, // empty SourceArt
            1, 0, 16, 16, -1, // one inline mip
        ] {
            data.write_i32(word);
        }
        data.write_bytes(&[0; 16]);
        data.write_i32(4);
        data.write_i32(4);
        let data = data.into_bytes();
        for class in [
            "Texture2D",
            "TextureCube",
            "Cubemap",
            "Texture2DArray",
            "TextureCubeArray",
        ] {
            let bytes = crate::package::fixtures::minimal_ue3_package(512, class, "Tex0");
            let mut pkg = Package::parse(&bytes).unwrap();
            for (entry, name) in
                pkg.names
                    .iter_mut()
                    .zip(["None", "Format", "ByteProperty", "PF_DXT5"])
            {
                entry.name = name.into();
            }
            let mut other = pkg.exports[0].clone();
            other.class = crate::package::ObjectRef::Import(1);
            other.serial_offset = data.len() as i64;
            pkg.exports.push(other);
            pkg.imports.push(pkg.imports[0].clone());
            for other_class in ["StaticMesh", "Palette"] {
                pkg.imports[1].object_name = other_class.into();
                for _ in 0..2 {
                    pkg.exports.reverse();
                    let tex = pkg.texture_by_name("tex0", &data).unwrap();
                    assert_eq!((tex.width, tex.height), (4, 4));
                }
            }
        }
    }

    #[test]
    fn rejects_overlapping_chunk_output() {
        let jobs = [(b"abcd".as_slice(), 0, 2, 4), (b"efgh".as_slice(), 4, 0, 4)];
        let mut out = [0; 6];
        assert!(
            decode_chunks(&jobs, &mut out, CompressionCodec::None, Endianness::Little).is_err()
        );
        assert_eq!(out, [0; 6]);
    }

    #[test]
    fn decode_chunks_fills_each_range_and_reports_the_first_bad_chunk() {
        use crate::package::header::PACKAGE_FILE_TAG;
        use flate2::write::ZlibEncoder;
        use flate2::Compression;
        use std::io::Write;

        let blob = |body: &[u8]| {
            let mut zw = ZlibEncoder::new(Vec::new(), Compression::fast());
            zw.write_all(body).unwrap();
            let z = zw.finish().unwrap();
            let mut out = Vec::new();
            for v in [
                PACKAGE_FILE_TAG as i32,
                65536,
                z.len() as i32,
                body.len() as i32,
            ] {
                out.extend_from_slice(&v.to_le_bytes());
            }
            out.extend_from_slice(&(z.len() as i32).to_le_bytes());
            out.extend_from_slice(&(body.len() as i32).to_le_bytes());
            out.extend_from_slice(&z);
            out
        };
        let bodies: Vec<Vec<u8>> = (0..6u8)
            .map(|k| (0..1000 + k as usize * 37).map(|i| (i as u8) ^ k).collect())
            .collect();
        let blobs: Vec<Vec<u8>> = bodies.iter().map(|b| blob(b)).collect();
        // Table order differs from output order.
        let mut offsets = vec![0usize; bodies.len()];
        let mut at = 16;
        for i in [3, 0, 5, 1, 4, 2] {
            offsets[i] = at;
            at += bodies[i].len();
        }
        let jobs: Vec<(&[u8], usize, usize, usize)> = blobs
            .iter()
            .zip(&bodies)
            .enumerate()
            .map(|(i, (z, b))| (z.as_slice(), i, offsets[i], b.len()))
            .collect();
        let mut out = vec![0xAAu8; at];
        decode_chunks(&jobs, &mut out, CompressionCodec::Zlib, Endianness::Little).unwrap();
        assert!(out[..16].iter().all(|&b| b == 0xAA));
        for (i, body) in bodies.iter().enumerate() {
            assert_eq!(
                &out[offsets[i]..offsets[i] + body.len()],
                &body[..],
                "chunk {i}"
            );
        }

        // Chunks 2 and 4 are broken: the error names chunk 2's offset.
        let broken = b"not zlib at all".to_vec();
        let mut bad = jobs.clone();
        bad[2].0 = &broken;
        bad[4].0 = &broken;
        let err = decode_chunks(&bad, &mut out, CompressionCodec::Zlib, Endianness::Little);
        let first = decode_chunks(
            &bad[2..3],
            &mut out,
            CompressionCodec::Zlib,
            Endianness::Little,
        );
        assert_eq!(
            format!("{:?}", err.unwrap_err()),
            format!("{:?}", first.unwrap_err())
        );
    }

    #[test]
    fn decompress_if_compressed_round_trips_le_and_be_ue3_packages() {
        use crate::package::header::PACKAGE_FILE_TAG;
        use flate2::write::ZlibEncoder;
        use flate2::Compression;
        use std::io::Write;

        for big_endian in [false, true] {
            let enc_u32 = |v: u32| -> [u8; 4] {
                if big_endian {
                    v.to_be_bytes()
                } else {
                    v.to_le_bytes()
                }
            };
            let enc_i32 = |v: i32| -> [u8; 4] {
                if big_endian {
                    v.to_be_bytes()
                } else {
                    v.to_le_bytes()
                }
            };
            let enc_u64 = |v: u64| -> [u8; 8] {
                if big_endian {
                    v.to_be_bytes()
                } else {
                    v.to_le_bytes()
                }
            };

            // Build an uncompressed UE3 body starting at NameOffset: 1 name ("Core", u64 flags = 0).
            let mut body = Vec::new();
            body.extend_from_slice(&enc_i32(5)); // "Core\0" FString length
            body.extend_from_slice(b"Core\0");
            body.extend_from_slice(&enc_u64(0)); // 64-bit name flags

            let mut zw = ZlibEncoder::new(Vec::new(), Compression::fast());
            zw.write_all(&body).unwrap();
            let zbytes = zw.finish().unwrap();

            // Wrap in FCompressedChunkHeader
            let mut chunk_blob = Vec::new();
            chunk_blob.extend_from_slice(&enc_u32(PACKAGE_FILE_TAG));
            chunk_blob.extend_from_slice(&enc_i32(65536));
            chunk_blob.extend_from_slice(&enc_i32(zbytes.len() as i32));
            chunk_blob.extend_from_slice(&enc_i32(body.len() as i32));
            chunk_blob.extend_from_slice(&enc_i32(zbytes.len() as i32));
            chunk_blob.extend_from_slice(&enc_i32(body.len() as i32));
            chunk_blob.extend_from_slice(&zbytes);

            let mut hdr = Vec::new();
            hdr.extend_from_slice(&enc_u32(PACKAGE_FILE_TAG));
            hdr.extend_from_slice(&enc_u32(512)); // ver=512, lic=0
            let tot_pos = hdr.len();
            hdr.extend_from_slice(&enc_i32(0)); // total_header_size placeholder
            hdr.extend_from_slice(&enc_i32(0)); // folder_name ""
            hdr.extend_from_slice(&enc_u32(PKG_STORE_COMPRESSED | 0x0008_0000));
            hdr.extend_from_slice(&enc_i32(1)); // name_count
            let name_off_pos = hdr.len();
            hdr.extend_from_slice(&enc_i32(0)); // name_offset
            hdr.extend_from_slice(&enc_i32(0)); // export_count
            let exp_off_pos = hdr.len();
            hdr.extend_from_slice(&enc_i32(0)); // export_offset
            hdr.extend_from_slice(&enc_i32(0)); // import_count
            let imp_off_pos = hdr.len();
            hdr.extend_from_slice(&enc_i32(0)); // import_offset
            let dep_off_pos = hdr.len();
            hdr.extend_from_slice(&enc_i32(0)); // depends_offset
            hdr.extend_from_slice(&[0u8; 16]); // guid
            hdr.extend_from_slice(&enc_i32(1)); // generation_count
            hdr.extend_from_slice(&enc_i32(0));
            hdr.extend_from_slice(&enc_i32(1));
            hdr.extend_from_slice(&enc_i32(0));
            hdr.extend_from_slice(&enc_i32(3518));
            hdr.extend_from_slice(&enc_i32(57));
            hdr.extend_from_slice(&enc_u32(1)); // COMPRESS_ZLIB
            hdr.extend_from_slice(&enc_i32(1)); // chunk_count
            let prefix_len = hdr.len() + 16;
            hdr.extend_from_slice(&enc_i32(prefix_len as i32)); // uncompressed_offset
            hdr.extend_from_slice(&enc_i32(body.len() as i32)); // uncompressed_size
            hdr.extend_from_slice(&enc_i32(prefix_len as i32)); // compressed_offset
            hdr.extend_from_slice(&enc_i32(chunk_blob.len() as i32)); // compressed_size

            let end_off = (prefix_len + body.len()) as i32;
            hdr[tot_pos..tot_pos + 4].copy_from_slice(&enc_i32(prefix_len as i32));
            hdr[name_off_pos..name_off_pos + 4].copy_from_slice(&enc_i32(prefix_len as i32));
            hdr[exp_off_pos..exp_off_pos + 4].copy_from_slice(&enc_i32(end_off));
            hdr[imp_off_pos..imp_off_pos + 4].copy_from_slice(&enc_i32(end_off));
            hdr[dep_off_pos..dep_off_pos + 4].copy_from_slice(&enc_i32(end_off));
            hdr.extend_from_slice(&chunk_blob);

            let uncompressed = Package::decompress_if_compressed(hdr).unwrap();
            let parsed = Package::parse(&uncompressed).unwrap();
            assert_eq!(parsed.reverse_bytes, big_endian);
            assert_eq!(parsed.header.version, 512);
            assert_eq!(parsed.names.len(), 1);
            assert_eq!(parsed.names[0].name, "Core");
            assert_eq!(parsed.header.compressed_chunks.len(), 0);
        }
    }

    #[test]
    fn decompress_if_compressed_unwraps_whole_file_chunk_stream() {
        use crate::package::header::PACKAGE_FILE_TAG;
        use flate2::write::ZlibEncoder;
        use flate2::Compression;
        use std::io::Write;

        for big_endian in [false, true] {
            let enc_u32 = |v: u32| -> [u8; 4] {
                if big_endian {
                    v.to_be_bytes()
                } else {
                    v.to_le_bytes()
                }
            };
            let enc_i32 = |v: i32| -> [u8; 4] {
                if big_endian {
                    v.to_be_bytes()
                } else {
                    v.to_le_bytes()
                }
            };

            // Minimal valid UE3 package (0 names/exports/imports) wrapped inside a whole-file chunk.
            let mut pkg = Vec::new();
            pkg.extend_from_slice(&enc_u32(PACKAGE_FILE_TAG));
            pkg.extend_from_slice(&enc_u32(512));
            pkg.extend_from_slice(&enc_i32(64)); // headers_size
            pkg.extend_from_slice(&enc_i32(0)); // folder_name
            pkg.extend_from_slice(&enc_u32(0)); // package_flags
            pkg.extend_from_slice(&enc_i32(0)); // name_count
            pkg.extend_from_slice(&enc_i32(64)); // name_offset
            pkg.extend_from_slice(&enc_i32(0)); // export_count
            pkg.extend_from_slice(&enc_i32(64)); // export_offset
            pkg.extend_from_slice(&enc_i32(0)); // import_count
            pkg.extend_from_slice(&enc_i32(64)); // import_offset

            let mut zw = ZlibEncoder::new(Vec::new(), Compression::fast());
            zw.write_all(&pkg).unwrap();
            let zbytes = zw.finish().unwrap();

            let mut wrapped = Vec::new();
            wrapped.extend_from_slice(&enc_u32(PACKAGE_FILE_TAG));
            wrapped.extend_from_slice(&enc_u32(0x20000)); // block_size -> reads as BE v0/2
            wrapped.extend_from_slice(&enc_i32(zbytes.len() as i32));
            wrapped.extend_from_slice(&enc_i32(pkg.len() as i32));
            wrapped.extend_from_slice(&enc_i32(zbytes.len() as i32));
            wrapped.extend_from_slice(&enc_i32(pkg.len() as i32));
            wrapped.extend_from_slice(&zbytes);
            wrapped.extend_from_slice(&[0u8; 32]); // zero padding as seen in Core.xxx

            let uncompressed = Package::decompress_if_compressed(wrapped).unwrap();
            let parsed = Package::parse(&uncompressed).unwrap();
            assert_eq!(parsed.reverse_bytes, big_endian);
            assert_eq!(parsed.header.version, 512);
        }
    }

    #[test]
    fn decompress_if_compressed_unwraps_double_tag_chunk_stream_and_matches_x360_versions() {
        use crate::package::header::PACKAGE_FILE_TAG;
        use flate2::write::ZlibEncoder;
        use flate2::Compression;
        use std::io::Write;

        // Inner BE v373/0 Xbox 360 package wrapped in LE double-tag stream.
        let mut inner = Vec::new();
        inner.extend_from_slice(&PACKAGE_FILE_TAG.to_be_bytes());
        inner.extend_from_slice(&373u32.to_be_bytes());
        inner.extend_from_slice(&64i32.to_be_bytes());
        inner.extend_from_slice(&0i32.to_be_bytes());
        inner.extend_from_slice(&0u32.to_be_bytes());
        inner.extend_from_slice(&0i32.to_be_bytes());
        inner.extend_from_slice(&64i32.to_be_bytes());
        inner.extend_from_slice(&0i32.to_be_bytes());
        inner.extend_from_slice(&64i32.to_be_bytes());
        inner.extend_from_slice(&0i32.to_be_bytes());
        inner.extend_from_slice(&64i32.to_be_bytes());

        let mut zw = ZlibEncoder::new(Vec::new(), Compression::fast());
        zw.write_all(&inner).unwrap();
        let zbytes = zw.finish().unwrap();

        let mut wrapped = Vec::new();
        wrapped.extend_from_slice(&PACKAGE_FILE_TAG.to_le_bytes());
        wrapped.extend_from_slice(&PACKAGE_FILE_TAG.to_le_bytes()); // Xbox 360 double tag
        wrapped.extend_from_slice(&(zbytes.len() as i32).to_le_bytes());
        wrapped.extend_from_slice(&(inner.len() as i32).to_le_bytes());
        wrapped.extend_from_slice(&(zbytes.len() as i32).to_le_bytes());
        wrapped.extend_from_slice(&(inner.len() as i32).to_le_bytes());
        wrapped.extend_from_slice(&zbytes);

        let uncompressed = Package::decompress_if_compressed(wrapped).unwrap();
        let parsed = Package::parse(&uncompressed).unwrap();
        assert!(parsed.reverse_bytes);
        assert_eq!(parsed.header.version, 373);
        assert!(parsed.is_xbox360_ue3());

        let mut p689 = parsed.clone();
        p689.header.version = 689;
        p689.header.licensee_version = 10;
        assert!(p689.is_xbox360_ue3());
        p689.header.licensee_version = 0;
        assert!(!p689.is_xbox360_ue3());
    }
}
