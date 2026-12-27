// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! UE4.26+/UE5 IoStore containers: a `.utoc` table of contents plus one or
//! more `.ucas` data partitions (`Name.ucas`, `Name_s1.ucas`, ...).
//!
//! Layout follows CUE4Parse (`FIoStoreTocResource.cs`, `IoStoreReader.cs`)
//! and retoc (`iostore.rs`):
//!
//! - 144-byte `FIoStoreTocHeader`, then chunk ids (12 bytes each), chunk
//!   offset/lengths (5+5 big-endian bytes), perfect-hash seeds, compression
//!   blocks (5-byte offset, 3-byte compressed size, 3-byte size, 1-byte
//!   method), method names, optional signatures, directory index.
//! - A chunk's offset/length live in one uncompressed address space cut
//!   into `CompressionBlockSize` blocks; each block names where its bytes
//!   sit in the `.ucas` partitions.
//! - The directory index names files (`/Game/...uasset`) and maps each to a
//!   chunk. Package chunks are zen packages (`asset::zen`), not legacy
//!   `.uasset` files.
//! - Encrypted containers use AES-256-ECB per block, or AES-256-CTR (UE 5.6+,
//!   with per-block and directory-index IVs in `EncryptionIVs`).

use super::aes_key::{align16, key_required, AesKey};
use super::source::{Cursor, FileSource, ReadAt};
use crate::compression::decompress_named;
use crate::error::{ParseError, Result};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub const TOC_MAGIC: &[u8; 16] = b"-==--==--==--==-";
const HEADER_SIZE: usize = 144;

// `EIoStoreTocVersion`
const VER_DIRECTORY_INDEX: u8 = 2;
const VER_PARTITION_SIZE: u8 = 3;
const VER_PERFECT_HASH: u8 = 4;
const VER_PERFECT_HASH_WITH_OVERFLOW: u8 = 5;
const VER_CONTAINER_ENCRYPTION_METHOD: u8 = 10;
const VER_TOC_PATCH_FLAGS: u8 = 11;
const VER_ENCRYPTED_TOC_SECTIONS: u8 = 12;

// `EIoContainerFlags`
const FLAG_ENCRYPTED: u8 = 1 << 1;
const FLAG_SIGNED: u8 = 1 << 2;
const FLAG_INDEXED: u8 = 1 << 3;
const FLAG_PATCH: u8 = 1 << 5;

// `EIoEncryptionMethod`
const ENC_NONE: u8 = 0;
const ENC_AES_ECB: u8 = 1;
const ENC_AES_CTR: u8 = 2;

/// `EIoChunkType5` (UE5). UE4.26/4.27 used a different numbering for the
/// same idea; `IoStore::engine` reports which one a container uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ChunkId {
    pub id: u64,
    pub index: u16,
    pub kind: u8,
}

impl ChunkId {
    pub const EXPORT_BUNDLE_DATA: u8 = 1;
    pub const BULK_DATA: u8 = 2;
    pub const OPTIONAL_BULK_DATA: u8 = 3;
    pub const MEMORY_MAPPED_BULK_DATA: u8 = 4;
    pub const SCRIPT_OBJECTS: u8 = 5;
    pub const CONTAINER_HEADER: u8 = 6;

    fn parse(b: &[u8]) -> Self {
        Self {
            id: u64::from_le_bytes(b[0..8].try_into().unwrap()),
            // Stored network order (big-endian).
            index: u16::from_be_bytes([b[8], b[9]]),
            kind: b[11],
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Block {
    offset: u64,
    compressed: u32,
    size: u32,
    method: u8,
}

#[derive(Debug, Clone)]
pub struct IoEntry {
    /// Path with the mount point applied, `../../../` stripped, e.g.
    /// `Lyra/Content/Characters/Heroes/Mannequin/Meshes/SK_Mannequin.uasset`.
    pub name: String,
    pub chunk: ChunkId,
    pub size: u64,
}

pub struct IoStore {
    pub path: PathBuf,
    pub version: u8,
    pub encrypted: bool,
    pub mount_point: String,
    pub compression_block_size: u32,
    pub chunks: Vec<(ChunkId, u64, u64)>,
    /// Named files from the directory index, sorted by name.
    pub entries: Vec<IoEntry>,
    blocks: Vec<Block>,
    methods: Vec<String>,
    encryption_method: u8,
    ivs: Vec<[u8; 12]>,
    partition_size: u64,
    partitions: Vec<Arc<dyn ReadAt>>,
    by_chunk: HashMap<ChunkId, usize>,
    key: Option<AesKey>,
}

impl std::fmt::Debug for IoStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IoStore")
            .field("path", &self.path)
            .field("version", &self.version)
            .field("chunks", &self.chunks.len())
            .field("entries", &self.entries.len())
            .finish()
    }
}

fn be40(b: &[u8]) -> u64 {
    b.iter().fold(0u64, |acc, &x| (acc << 8) | x as u64)
}

#[derive(Debug, Clone, Default)]
pub struct ContainerHeader {
    pub imported_packages: HashMap<u64, Vec<u64>>,
}

const CONTAINER_HEADER_SIGNATURE: u32 = 0x496F_436E;

/// Parse an `FIoContainerHeader` (`ChunkId::CONTAINER_HEADER`) chunk to recover
/// `PackageId -> ImportedPackages` dependency lists (CUE4Parse `FIoContainerHeader.cs`).
pub fn parse_container_header(data: &[u8]) -> Option<ContainerHeader> {
    let mut c = Cursor::new(data);
    let sig = c.u32().ok()?;
    if sig != CONTAINER_HEADER_SIGNATURE {
        return None;
    }
    let version = c.i32().ok()?;
    if !(0..=16).contains(&version) {
        return None;
    }
    let _container_id = c.u64().ok()?;
    let mut imported_packages = HashMap::new();
    if version < 2 {
        // Initial (v0) & LocalizedPackages (v1) serialize a u32 PackageCount before PackageIds.
        let _pkg_count = c.u32().ok()?;
        read_pkg_ids_and_entries(&mut c, version, &mut imported_packages)?;
    } else {
        read_pkg_ids_and_entries(&mut c, version, &mut imported_packages)?;
        if c.pos + 12 <= data.len() {
            let _ = read_pkg_ids_and_entries(&mut c, version, &mut imported_packages);
        }
    }
    Some(ContainerHeader { imported_packages })
}

fn read_pkg_ids_and_entries(
    c: &mut Cursor<'_>,
    version: i32,
    out: &mut HashMap<u64, Vec<u64>>,
) -> Option<()> {
    let id_count = c.count(8).ok()?;
    let mut pkg_ids = Vec::with_capacity(id_count);
    for _ in 0..id_count {
        pkg_ids.push(c.u64().ok()?);
    }
    let store_entries_size = c.i32().ok()?;
    if store_entries_size < 0 {
        return None;
    }
    // Both the fixed records and their relative views live in this section.
    let data = c.bytes(store_entries_size as usize).ok()?;
    let mut c = Cursor::new(data);
    for pkg_id in pkg_ids {
        if version < 3 {
            // ExportCount (i32) + ExportBundleCount (i32)
            c.bytes(8).ok()?;
        }
        // FFilePackageStoreEntry::ImportedPackages (`TArrayView<FPackageId>`)
        let view_pos = c.pos;
        let num = c.i32().ok()?;
        let rel_off = c.i32().ok()?;
        // ShaderMapHashes (`TArrayView`)
        c.bytes(8).ok()?;
        if num > 0 {
            let count = usize::try_from(num).ok()?;
            let abs = isize::try_from(view_pos)
                .ok()?
                .checked_add(rel_off as isize)?;
            let start = usize::try_from(abs).ok()?;
            let byte_len = count.checked_mul(8)?;
            let slice = data.get(start..start.checked_add(byte_len)?)?;
            let mut deps = Vec::with_capacity(count);
            for chunk in slice.as_chunks::<8>().0 {
                deps.push(u64::from_le_bytes(*chunk));
            }
            out.insert(pkg_id, deps);
        } else {
            out.entry(pkg_id).or_default();
        }
    }
    Some(())
}

impl IoStore {
    /// Opens `Name.utoc` and its `Name.ucas` / `Name_sN.ucas` partitions.
    pub fn open(utoc: &Path, key: Option<AesKey>) -> Result<Self> {
        let toc = std::fs::read(utoc)?;
        let mut partitions: Vec<Arc<dyn ReadAt>> = Vec::new();
        let ucas = utoc.with_extension("ucas");
        if ucas.is_file() {
            partitions.push(Arc::new(FileSource::open(&ucas)?));
            let stem = utoc.file_stem().unwrap_or_default().to_string_lossy();
            for i in 1.. {
                let p = utoc.with_file_name(format!("{stem}_s{i}.ucas"));
                if !p.is_file() {
                    break;
                }
                partitions.push(Arc::new(FileSource::open(&p)?));
            }
        }
        Self::from_parts(utoc.to_path_buf(), &toc, partitions, key)
    }

    pub fn from_parts(
        path: PathBuf,
        toc: &[u8],
        partitions: Vec<Arc<dyn ReadAt>>,
        key: Option<AesKey>,
    ) -> Result<Self> {
        if toc.len() < HEADER_SIZE || &toc[..16] != TOC_MAGIC {
            return Err(ParseError::InvalidData {
                offset: 0,
                message: "not a .utoc (missing -==--==--==--==- magic)".into(),
            });
        }
        let mut h = Cursor::new(toc);
        h.bytes(16)?;
        let version = h.u8()?;
        h.bytes(3)?;
        let header_size = h.u32()? as usize;
        let entry_count = h.u32()? as usize;
        let block_count = h.u32()? as usize;
        let block_entry_size = h.u32()?;
        let method_count = h.u32()? as usize;
        let method_len = h.u32()? as usize;
        let compression_block_size = h.u32()?;
        let directory_index_size = h.u32()? as usize;
        let mut partition_count = h.u32()?;
        h.u64()?; // container id
        h.bytes(16)?; // encryption key guid
        let flags = h.u8()?;
        let encryption_method = h.u8()?;
        h.u16()?;
        let perfect_hash_seeds = h.u32()? as usize;
        let mut partition_size = h.u64()?;
        let chunks_without_perfect_hash = h.u32()? as usize;
        let _source_hash_count = h.u32()?; // offset 100..104
        let header_iv_count = h.u32()? as usize; // offset 104..108
        if version < VER_PARTITION_SIZE {
            partition_count = 1;
            partition_size = u64::MAX;
        }
        if partition_size == 0 {
            partition_size = u64::MAX;
        }
        if version >= VER_ENCRYPTED_TOC_SECTIONS
            && (flags & (FLAG_ENCRYPTED | FLAG_SIGNED | FLAG_PATCH) != 0
                || encryption_method == ENC_AES_CTR)
        {
            return Err(ParseError::Unsupported(
                "IoStore v12 EncryptedTocSections/Signed/Patch is not supported yet".into(),
            ));
        }
        let (encryption_method, encrypted, expected_iv_count) = if version
            < VER_CONTAINER_ENCRYPTION_METHOD
        {
            let enc = flags & FLAG_ENCRYPTED != 0;
            (if enc { ENC_AES_ECB } else { ENC_NONE }, enc, 0)
        } else {
            let encrypted = flags & FLAG_ENCRYPTED != 0;
            if encrypted || encryption_method == ENC_AES_CTR {
                match encryption_method {
                    // UE 5.6+ encrypted containers with ENC_NONE conservatively fall back
                    // to AES-ECB (matching CUE4Parse IoStoreReader).
                    ENC_NONE | ENC_AES_ECB | ENC_AES_CTR => {}
                    other => {
                        return Err(ParseError::Unsupported(format!(
                            "unsupported IoStore encryption method {other}"
                        )));
                    }
                }
            }
            let expected_ivs = if encryption_method == ENC_AES_CTR {
                let dir_index_iv = usize::from(flags & FLAG_INDEXED != 0);
                let expected = block_count.checked_add(dir_index_iv).ok_or_else(|| {
                    ParseError::InvalidData {
                        offset: 28,
                        message: "utoc encryption IV count overflow".into(),
                    }
                })?;
                if header_iv_count != expected {
                    return Err(ParseError::InvalidData {
                        offset: 104,
                        message: format!(
                            "utoc header claims {header_iv_count} encryption IVs, expected {expected}"
                        ),
                    });
                }
                expected
            } else {
                0
            };
            (encryption_method, encrypted, expected_ivs)
        };
        if block_entry_size != 12 {
            return Err(ParseError::InvalidData {
                offset: 36,
                message: format!(
                    "utoc compression block entry size {block_entry_size}, expected 12"
                ),
            });
        }
        let need = entry_count
            .saturating_mul(22)
            .saturating_add(block_count.saturating_mul(12));
        if need > toc.len() {
            return Err(ParseError::InvalidData {
                offset: 24,
                message: format!(
                    "utoc claims {entry_count} chunks and {block_count} blocks; file is too small"
                ),
            });
        }
        let mut c = Cursor::new(toc);
        c.pos = header_size.max(HEADER_SIZE);
        let ids: Vec<ChunkId> = (0..entry_count)
            .map(|_| c.bytes(12).map(ChunkId::parse))
            .collect::<Result<_>>()?;
        let mut chunks = Vec::with_capacity(entry_count);
        for id in &ids {
            let b = c.bytes(10)?;
            chunks.push((*id, be40(&b[0..5]), be40(&b[5..10])));
        }
        let (seeds, overflow) = if version >= VER_PERFECT_HASH_WITH_OVERFLOW {
            (perfect_hash_seeds, chunks_without_perfect_hash)
        } else if version >= VER_PERFECT_HASH {
            (perfect_hash_seeds, 0)
        } else {
            (0, 0)
        };
        c.bytes(seeds * 4)?;
        c.bytes(overflow * 4)?;
        let mut blocks = Vec::with_capacity(block_count);
        for _ in 0..block_count {
            let b = c.bytes(12)?;
            let off_size = u64::from_le_bytes(b[0..8].try_into().unwrap());
            let size_method = u32::from_le_bytes(b[8..12].try_into().unwrap());
            blocks.push(Block {
                offset: off_size & ((1 << 40) - 1),
                compressed: ((off_size >> 40) & 0xFF_FFFF) as u32,
                size: size_method & 0xFF_FFFF,
                method: (size_method >> 24) as u8,
            });
        }
        let ivs = if expected_iv_count > 0 {
            let iv_byte_len =
                expected_iv_count
                    .checked_mul(12)
                    .ok_or_else(|| ParseError::InvalidData {
                        offset: 104,
                        message: "utoc encryption IV table size overflow".into(),
                    })?;
            let iv_bytes = c.bytes(iv_byte_len)?;
            iv_bytes.as_chunks::<12>().0.to_vec()
        } else {
            Vec::new()
        };
        if method_count > 0 {
            if method_count > 255 {
                return Err(ParseError::InvalidData {
                    offset: 36,
                    message: format!(
                        "utoc compression method count {method_count} exceeds maximum 255"
                    ),
                });
            }
            if method_len == 0 {
                return Err(ParseError::InvalidData {
                    offset: 40,
                    message: format!(
                        "utoc compression method length is 0 for {method_count} methods"
                    ),
                });
            }
            let remaining = c.data.len().saturating_sub(c.pos);
            if method_count
                .checked_mul(method_len)
                .is_none_or(|n| n > remaining)
            {
                return Err(ParseError::InvalidData {
                    offset: 36,
                    message: format!(
                        "utoc claims {method_count} compression methods of {method_len} bytes, \
                         which does not fit in remaining {remaining} bytes"
                    ),
                });
            }
        }
        let mut methods = Vec::with_capacity(1 + method_count);
        methods.push(String::new());
        for _ in 0..method_count {
            let raw = c.bytes(method_len)?;
            let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
            methods.push(String::from_utf8_lossy(&raw[..end]).into_owned());
        }
        if flags & FLAG_SIGNED != 0 {
            let hash_size = c.u32()? as usize;
            c.bytes(hash_size * 2 + 20 * block_count)?;
        }
        if version >= VER_TOC_PATCH_FLAGS && flags & FLAG_PATCH != 0 {
            c.bytes(entry_count)?;
        }
        let mut by_chunk = HashMap::with_capacity(chunks.len());
        for (i, (id, _, _)) in chunks.iter().enumerate() {
            by_chunk.insert(*id, i);
        }
        let mut store = Self {
            path,
            version,
            encrypted,
            mount_point: String::new(),
            compression_block_size,
            chunks,
            entries: Vec::new(),
            blocks,
            methods,
            encryption_method,
            ivs,
            partition_size,
            partitions,
            by_chunk,
            key,
        };
        let _ = partition_count;
        if version >= VER_DIRECTORY_INDEX && flags & FLAG_INDEXED != 0 && directory_index_size > 0 {
            let mut index = c.bytes(directory_index_size)?.to_vec();
            if encrypted {
                let k = store
                    .key
                    .as_ref()
                    .ok_or_else(|| key_required("this .utoc directory index"))?;
                if store.encryption_method == ENC_AES_CTR {
                    let iv = store.ivs.last().ok_or_else(|| ParseError::InvalidData {
                        offset: 104,
                        message: "utoc missing directory index encryption IV".into(),
                    })?;
                    k.decrypt_ctr(iv, &mut index);
                } else {
                    let n = index.len() - index.len() % 16;
                    k.decrypt(&mut index[..n]);
                }
            }
            store.read_directory_index(&index)?;
        }
        Ok(store)
    }

    fn read_directory_index(&mut self, index: &[u8]) -> Result<()> {
        let mut c = Cursor::new(index);
        let mount = c.fstring().map_err(|_| ParseError::InvalidData {
            offset: 0,
            message: if self.encrypted {
                "utoc directory index did not decrypt: wrong AES key".into()
            } else {
                "utoc directory index mount point is unreadable".into()
            },
        })?;
        let dir_count = c.count(16)?;
        let mut dirs = Vec::with_capacity(dir_count);
        for _ in 0..dir_count {
            dirs.push([c.u32()?, c.u32()?, c.u32()?, c.u32()?]);
        }
        let file_count = c.count(12)?;
        let mut files = Vec::with_capacity(file_count);
        for _ in 0..file_count {
            files.push([c.u32()?, c.u32()?, c.u32()?]);
        }
        let string_count = c.count(4)?;
        let mut strings = Vec::with_capacity(string_count);
        for _ in 0..string_count {
            strings.push(c.fstring()?);
        }
        let mount = super::clean_mount_prefix(&mount);
        let mount = if mount.is_empty() || mount.ends_with('/') {
            mount
        } else {
            format!("{mount}/")
        };
        self.mount_point = mount.clone();
        const NONE: u32 = u32::MAX;
        let name = |i: u32| strings.get(i as usize).map(String::as_str).unwrap_or("");
        // Iterative walk: (directory index, path so far).
        let mut stack = vec![(0u32, mount)];
        let mut guard = 0usize;
        while let Some((d, prefix)) = stack.pop() {
            let Some(dir) = dirs.get(d as usize) else {
                continue;
            };
            guard += 1;
            if guard > dirs.len() + 1 {
                break; // cycle in a corrupt index
            }
            let mut f = dir[3];
            let mut steps = 0;
            while f != NONE && steps <= files.len() {
                let Some(file) = files.get(f as usize) else {
                    break;
                };
                let toc_index = file[2] as usize;
                if let Some(&(chunk, _, size)) = self.chunks.get(toc_index) {
                    let filename = name(file[0]);
                    if filename.is_empty() {
                        return Err(ParseError::InvalidData {
                            offset: 0,
                            message: format!("invalid IoStore filename index {}", file[0]),
                        });
                    }
                    if let Some(safe) = super::sanitize_archive_path(&format!("{prefix}{filename}"))
                    {
                        self.entries.push(IoEntry {
                            name: safe,
                            chunk,
                            size,
                        });
                    }
                }
                f = file[1];
                steps += 1;
            }
            let mut child = dir[1];
            let mut steps = 0;
            while child != NONE && steps <= dirs.len() {
                let Some(cd) = dirs.get(child as usize) else {
                    break;
                };
                stack.push((child, format!("{prefix}{}/", name(cd[0]))));
                child = cd[2];
                steps += 1;
            }
        }
        self.entries.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(())
    }

    pub fn find(&self, name: &str) -> Option<&IoEntry> {
        let name = name.replace('\\', "/");
        let name = name.trim_start_matches('/');
        self.entries
            .binary_search_by(|e| e.name.as_str().cmp(name))
            .ok()
            .map(|i| &self.entries[i])
            .or_else(|| {
                self.entries
                    .iter()
                    .find(|e| e.name.eq_ignore_ascii_case(name))
            })
    }

    pub fn has_chunk(&self, id: &ChunkId) -> bool {
        self.by_chunk.contains_key(id)
    }

    /// Reads one whole chunk (decrypting and decompressing its blocks).
    pub fn read_chunk(&self, id: &ChunkId) -> Result<Vec<u8>> {
        let &i = self.by_chunk.get(id).ok_or_else(|| {
            ParseError::Unsupported(format!(
                "chunk {:016x}:{}:{} is not in {}",
                id.id,
                id.index,
                id.kind,
                self.path.display()
            ))
        })?;
        let (_, offset, length) = self.chunks[i];
        self.read_range(offset, length)
    }

    pub fn read(&self, name: &str) -> Result<Vec<u8>> {
        let e = self
            .find(name)
            .ok_or_else(|| ParseError::Unsupported(format!("utoc has no entry {name}")))?;
        self.read_chunk(&e.chunk)
    }

    /// Reads and parses this container's `CONTAINER_HEADER` chunk when present.
    pub fn container_header(&self) -> Option<ContainerHeader> {
        let id = self
            .chunks
            .iter()
            .map(|(id, _, _)| *id)
            .find(|id| id.kind == ChunkId::CONTAINER_HEADER)?;
        let bytes = self.read_chunk(&id).ok()?;
        parse_container_header(&bytes)
    }

    fn read_range(&self, offset: u64, length: u64) -> Result<Vec<u8>> {
        const MAX_IO_ALLOC: usize = 64 * 1024 * 1024;
        let bs = self.compression_block_size.max(1) as u64;
        if length == 0 {
            return Ok(Vec::new());
        }
        let end = offset
            .checked_add(length - 1)
            .ok_or_else(|| ParseError::InvalidData {
                offset,
                message: "iostore read range overflow".into(),
            })?;
        let mut out = Vec::with_capacity((length as usize).min(MAX_IO_ALLOC));
        let first = (offset / bs) as usize;
        let last = (end / bs) as usize;
        let mut skip = (offset % bs) as usize;
        for bi in first..=last {
            let b = *self.blocks.get(bi).ok_or(ParseError::IndexOutOfRange {
                offset,
                index: bi as i64,
                len: self.blocks.len(),
            })?;
            let raw_len = if self.encrypted && self.encryption_method != ENC_AES_CTR {
                align16(b.compressed as u64).ok_or_else(|| ParseError::InvalidData {
                    offset: b.offset,
                    message: "iostore compressed block size overflow".into(),
                })?
            } else {
                b.compressed as u64
            };
            let part = (b.offset / self.partition_size) as usize;
            let part_off = b.offset % self.partition_size;
            let src = self.partitions.get(part).ok_or_else(|| {
                ParseError::Unsupported(format!(
                    "{} needs .ucas partition {part}, which is missing",
                    self.path.display()
                ))
            })?;
            let mut raw = src.read_at(part_off, raw_len as usize)?;
            if self.encrypted {
                let k = self
                    .key
                    .as_ref()
                    .ok_or_else(|| key_required(&self.path.display().to_string()))?;
                if self.encryption_method == ENC_AES_CTR {
                    let iv = self.ivs.get(bi).ok_or(ParseError::IndexOutOfRange {
                        offset: b.offset,
                        index: bi as i64,
                        len: self.ivs.len(),
                    })?;
                    k.decrypt_ctr(iv, &mut raw);
                } else {
                    k.decrypt(&mut raw);
                }
            }
            raw.truncate(b.compressed as usize);
            let method = self.methods.get(b.method as usize).map(String::as_str);
            let data = match method {
                Some("") | None if b.method == 0 => {
                    raw.truncate(b.size as usize);
                    raw
                }
                Some(m) => decompress_named(m, &raw, b.size as usize)?,
                None => {
                    return Err(ParseError::InvalidData {
                        offset: b.offset,
                        message: format!("block uses unknown compression slot {}", b.method),
                    })
                }
            };
            let limit = if bi == last { end % bs + 1 } else { bs } as usize;
            let bytes = data.get(skip..limit).ok_or(ParseError::UnexpectedEof {
                offset: b.offset,
                needed: limit - skip,
                available: data.len().saturating_sub(skip),
            })?;
            out.extend_from_slice(bytes);
            skip = 0;
        }
        if (out.len() as u64) < length {
            return Err(ParseError::UnexpectedEof {
                offset,
                needed: length as usize,
                available: out.len(),
            });
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_non_utoc() {
        assert!(IoStore::from_parts("x.utoc".into(), &[0u8; 200], vec![], None).is_err());
    }

    #[test]
    fn decodes_big_endian_40_bit_offsets() {
        assert_eq!(be40(&[0, 0, 0, 1, 0]), 256);
        assert_eq!(be40(&[1, 0, 0, 0, 0]), 1 << 32);
    }

    #[test]
    fn parses_v0_and_v3_container_headers() {
        for version in [0i32, 3] {
            let mut d = Vec::new();
            d.extend(CONTAINER_HEADER_SIGNATURE.to_le_bytes());
            d.extend(version.to_le_bytes());
            d.extend(0xAABB_u64.to_le_bytes()); // ContainerId
            if version < 2 {
                d.extend(1u32.to_le_bytes()); // PackageCount (v0/v1 only)
            }
            d.extend(1i32.to_le_bytes()); // 1 PackageId
            d.extend(0x1111_2222_3333_4444_u64.to_le_bytes());

            let entry_size = if version < 3 { 24 } else { 16 };
            let deps_payload_size = 16usize; // 2 imported u64 package ids
            let store_entries_size = (entry_size + deps_payload_size) as i32;
            d.extend(store_entries_size.to_le_bytes());
            if version < 3 {
                d.extend(0i32.to_le_bytes()); // ExportCount
                d.extend(0i32.to_le_bytes()); // ExportBundleCount
            }
            // CArrayView { num = 2, offset_from_here = 16 (skips this 8B view + 8B shader view) }
            d.extend(2i32.to_le_bytes());
            d.extend(16i32.to_le_bytes());
            d.extend(0u64.to_le_bytes()); // ShaderMapHashes empty CArrayView
            d.extend(0xAAAA_u64.to_le_bytes());
            d.extend(0xBBBB_u64.to_le_bytes());

            let hdr = parse_container_header(&d).expect("valid header");
            assert_eq!(
                hdr.imported_packages.get(&0x1111_2222_3333_4444),
                Some(&vec![0xAAAA_u64, 0xBBBB_u64])
            );
        }
        assert!(parse_container_header(&[0u8; 32]).is_none());
    }

    #[test]
    fn import_views_stay_inside_store_entries() {
        for size in [8i32, 16] {
            let mut d = Vec::new();
            d.extend(CONTAINER_HEADER_SIGNATURE.to_le_bytes());
            d.extend(3i32.to_le_bytes());
            d.extend(0u64.to_le_bytes());
            d.extend(1i32.to_le_bytes());
            d.extend(42u64.to_le_bytes());
            d.extend(size.to_le_bytes());
            d.extend(1i32.to_le_bytes());
            d.extend(16i32.to_le_bytes());
            d.extend(0u64.to_le_bytes());
            d.extend(99u64.to_le_bytes()); // outside the declared section
            assert!(parse_container_header(&d).is_none());
        }
    }

    struct SyntheticContainer {
        toc: Vec<u8>,
        partitions: Vec<Arc<dyn ReadAt>>,
        chunk_ids: [ChunkId; 3],
        chunk_data: [Vec<u8>; 3],
        dir_index_plain_len: usize,
        compressed_sizes: Vec<u32>,
    }

    struct SyntheticConfig {
        version: u8,
        flags: u8,
        encryption_method: u8,
        header_method_override: Option<u8>,
        header_iv_count_override: Option<u32>,
        partition_size: u64,
        pad_ctr_trailing_block: bool,
    }

    impl Default for SyntheticConfig {
        fn default() -> Self {
            Self {
                version: VER_CONTAINER_ENCRYPTION_METHOD,
                flags: FLAG_ENCRYPTED | FLAG_INDEXED,
                encryption_method: ENC_AES_CTR,
                header_method_override: None,
                header_iv_count_override: None,
                partition_size: u64::MAX,
                pad_ctr_trailing_block: true,
            }
        }
    }

    fn push_fstring(out: &mut Vec<u8>, s: &str) {
        let len = (s.len() + 1) as i32;
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(s.as_bytes());
        out.push(0);
    }

    fn build_dir_index() -> Vec<u8> {
        let mut out = Vec::new();
        push_fstring(&mut out, "../../../Game/Content/");

        // 3 directories: root(0), Meshes(1), Config(2)
        out.extend_from_slice(&3u32.to_le_bytes());
        for rec in [
            [u32::MAX, 1, u32::MAX, u32::MAX],
            [0, u32::MAX, 2, 0],
            [1, u32::MAX, u32::MAX, 2],
        ] {
            for v in rec {
                out.extend_from_slice(&v.to_le_bytes());
            }
        }

        // 3 files: Cube.uasset(0), Cube.ubulk(1), Data.bin(2)
        out.extend_from_slice(&3u32.to_le_bytes());
        for rec in [[2, 1, 0], [3, u32::MAX, 1], [4, u32::MAX, 2]] {
            for v in rec {
                out.extend_from_slice(&v.to_le_bytes());
            }
        }

        let strings = ["Meshes", "Config", "Cube.uasset", "Cube.ubulk", "Data.bin"];
        out.extend_from_slice(&(strings.len() as u32).to_le_bytes());
        for s in strings {
            push_fstring(&mut out, s);
        }
        assert_ne!(out.len() % 16, 0, "directory index must not be 16B aligned");
        out
    }

    /// Repeated-byte keys and IVs for synthetic test containers.
    fn fill_test_bytes<const N: usize>(byte: u8) -> [u8; N] {
        std::array::from_fn(|_| byte)
    }

    fn aes256_encrypt_ecb(key: &[u8; 32], data: &mut [u8]) {
        use aes::cipher::{generic_array::GenericArray, BlockEncrypt, KeyInit};
        let cipher = aes::Aes256::new(GenericArray::from_slice(key));
        for block in data.as_chunks_mut::<16>().0 {
            cipher.encrypt_block(GenericArray::from_mut_slice(block));
        }
    }

    fn build_synthetic_container(
        key_bytes: &[u8; 32],
        cfg: &SyntheticConfig,
    ) -> SyntheticContainer {
        use std::io::Write;
        let aes_key = AesKey::from_bytes(key_bytes);

        // Deterministic payloads with sizes that produce non-16-aligned compressed outputs.
        let c0_b0: Vec<u8> = (0..64).map(|i| ((i * 3) ^ (i >> 2)) as u8).collect();
        let c0_b1: Vec<u8> = (0..64).map(|i| ((i * 5 + 11) ^ 0x5A) as u8).collect();
        let c0_b2: Vec<u8> = (0..21).map(|i| (i * 9 + 1) as u8).collect();
        let mut chunk0 = Vec::new();
        chunk0.extend_from_slice(&c0_b0);
        chunk0.extend_from_slice(&c0_b1);
        chunk0.extend_from_slice(&c0_b2);

        let c1_b3: Vec<u8> = (0..64).map(|i| ((i * 7 + 3) ^ (i >> 1)) as u8).collect();
        let c1_b4: Vec<u8> = (0..21).map(|i| ((i * 11 + 5) ^ 0x3C) as u8).collect();
        let mut chunk1 = Vec::new();
        chunk1.extend_from_slice(&c1_b3);
        chunk1.extend_from_slice(&c1_b4);

        // Chunk 2 sits at sub-block offset 19 inside block 3 and spans into block 4.
        let chunk2 = chunk1[19..19 + 66].to_vec();

        let compress_zlib = |plain: &[u8]| -> Vec<u8> {
            let mut enc =
                flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
            enc.write_all(plain).unwrap();
            enc.finish().unwrap()
        };

        let raw_blocks: Vec<(Vec<u8>, u32, u8)> = vec![
            (compress_zlib(&c0_b0), c0_b0.len() as u32, 1),
            (lz4_flex::block::compress(&c0_b1), c0_b1.len() as u32, 2),
            (c0_b2.clone(), c0_b2.len() as u32, 0),
            (compress_zlib(&c1_b3), c1_b3.len() as u32, 1),
            (lz4_flex::block::compress(&c1_b4), c1_b4.len() as u32, 2),
        ];

        let block_count = raw_blocks.len();
        let entry_count = 3usize;
        let is_encrypted = cfg.flags & FLAG_ENCRYPTED != 0;
        let is_indexed = cfg.flags & FLAG_INDEXED != 0;
        let effective_method = if cfg.version < VER_CONTAINER_ENCRYPTION_METHOD {
            if is_encrypted {
                ENC_AES_ECB
            } else {
                ENC_NONE
            }
        } else {
            cfg.encryption_method
        };
        let iv_count =
            if cfg.version >= VER_CONTAINER_ENCRYPTION_METHOD && effective_method == ENC_AES_CTR {
                block_count + usize::from(is_indexed)
            } else {
                0
            };
        let ivs: Vec<[u8; 12]> = (0..iv_count)
            .map(|idx| std::array::from_fn(|j| ((idx as u8).wrapping_mul(17)) ^ (0xA0 + j as u8)))
            .collect();

        let mut ucas_stream = Vec::new();
        let mut toc_blocks = Vec::with_capacity(block_count);
        let mut compressed_sizes = Vec::with_capacity(block_count);

        for (bi, (payload, uncomp_len, method)) in raw_blocks.iter().enumerate() {
            let comp_len = payload.len() as u32;
            assert_ne!(
                comp_len % 16,
                0,
                "synthetic block {bi} compressed size {comp_len} should not be 16B aligned"
            );
            compressed_sizes.push(comp_len);

            let is_last = bi + 1 == block_count;
            let unpadded_last_ctr =
                effective_method == ENC_AES_CTR && is_last && !cfg.pad_ctr_trailing_block;
            let disk_len = if !is_encrypted || unpadded_last_ctr {
                payload.len()
            } else {
                align16(payload.len() as u64).unwrap() as usize
            };

            if cfg.partition_size != u64::MAX {
                let off_in_part = (ucas_stream.len() as u64) % cfg.partition_size;
                if off_in_part + disk_len as u64 > cfg.partition_size {
                    let pad = (cfg.partition_size - off_in_part) as usize;
                    ucas_stream.resize(ucas_stream.len() + pad, 0);
                }
            }

            let block_offset = ucas_stream.len() as u64;
            let mut block_buf = payload.clone();
            block_buf.resize(disk_len, 0xAA);

            if is_encrypted {
                if effective_method == ENC_AES_CTR {
                    aes_key.decrypt_ctr(&ivs[bi], &mut block_buf);
                } else {
                    aes256_encrypt_ecb(key_bytes, &mut block_buf);
                }
            }
            ucas_stream.extend_from_slice(&block_buf);

            toc_blocks.push(Block {
                offset: block_offset,
                compressed: comp_len,
                size: *uncomp_len,
                method: *method,
            });
        }

        let partitions: Vec<Arc<dyn ReadAt>> = if cfg.partition_size == u64::MAX {
            vec![Arc::new(ucas_stream)]
        } else {
            let ps = cfg.partition_size as usize;
            ucas_stream
                .chunks(ps)
                .map(|c| Arc::new(c.to_vec()) as Arc<dyn ReadAt>)
                .collect()
        };

        let dir_index_plain = build_dir_index();
        let dir_index_plain_len = dir_index_plain.len();
        let mut dir_index_bytes = if is_indexed {
            let mut buf = dir_index_plain;
            if is_encrypted {
                if effective_method == ENC_AES_CTR {
                    aes_key.decrypt_ctr(ivs.last().unwrap(), &mut buf);
                } else {
                    let padded = align16(buf.len() as u64).unwrap() as usize;
                    buf.resize(padded, 0);
                    aes256_encrypt_ecb(key_bytes, &mut buf);
                }
            }
            buf
        } else {
            Vec::new()
        };
        if !is_indexed {
            dir_index_bytes.clear();
        }

        let chunk_ids = [
            ChunkId {
                id: 0x1001,
                index: 0,
                kind: ChunkId::EXPORT_BUNDLE_DATA,
            },
            ChunkId {
                id: 0x1002,
                index: 1,
                kind: ChunkId::BULK_DATA,
            },
            ChunkId {
                id: 0x1003,
                index: 0,
                kind: ChunkId::BULK_DATA,
            },
        ];
        let chunk_ranges: [(u64, u64); 3] = [
            (0, chunk0.len() as u64),
            (192, chunk1.len() as u64),
            (192 + 19, chunk2.len() as u64),
        ];

        let mut toc = Vec::new();
        // 144-byte FIoStoreTocHeader
        toc.extend_from_slice(TOC_MAGIC);
        toc.push(cfg.version);
        toc.extend_from_slice(&[0u8; 3]);
        toc.extend_from_slice(&(HEADER_SIZE as u32).to_le_bytes());
        toc.extend_from_slice(&(entry_count as u32).to_le_bytes());
        toc.extend_from_slice(&(block_count as u32).to_le_bytes());
        toc.extend_from_slice(&12u32.to_le_bytes());
        toc.extend_from_slice(&2u32.to_le_bytes()); // method_count
        toc.extend_from_slice(&32u32.to_le_bytes()); // method_len
        toc.extend_from_slice(&64u32.to_le_bytes()); // compression_block_size
        toc.extend_from_slice(&(dir_index_bytes.len() as u32).to_le_bytes());
        toc.extend_from_slice(&(partitions.len() as u32).to_le_bytes());
        toc.extend_from_slice(&0xDEAD_BEEF_CAFE_BABEu64.to_le_bytes());
        toc.extend_from_slice(&[0u8; 16]); // encryption key guid
        toc.push(cfg.flags);
        toc.push(cfg.header_method_override.unwrap_or(cfg.encryption_method));
        toc.extend_from_slice(&0u16.to_le_bytes());
        toc.extend_from_slice(&0u32.to_le_bytes()); // perfect_hash_seeds
        toc.extend_from_slice(&cfg.partition_size.to_le_bytes());
        toc.extend_from_slice(&0u32.to_le_bytes()); // chunks_without_perfect_hash
        toc.extend_from_slice(&0u32.to_le_bytes()); // _source_hash_count (100..104)
        toc.extend_from_slice(
            &cfg.header_iv_count_override
                .unwrap_or(iv_count as u32)
                .to_le_bytes(),
        ); // EncryptionIVCount (104..108)
        toc.extend_from_slice(&[0u8; 36]); // 108..144
        assert_eq!(toc.len(), HEADER_SIZE);

        // ChunkIds (12B each)
        for cid in chunk_ids {
            toc.extend_from_slice(&cid.id.to_le_bytes());
            toc.extend_from_slice(&cid.index.to_be_bytes());
            toc.push(0);
            toc.push(cid.kind);
        }

        // ChunkOffsetLengths (5B BE offset + 5B BE length)
        for (off, len) in chunk_ranges {
            toc.extend_from_slice(&off.to_be_bytes()[3..8]);
            toc.extend_from_slice(&len.to_be_bytes()[3..8]);
        }

        // CompressionBlocks (12B each)
        for b in &toc_blocks {
            let off_size = (b.offset & ((1 << 40) - 1)) | ((b.compressed as u64) << 40);
            let size_method = (b.size & 0xFF_FFFF) | ((b.method as u32) << 24);
            toc.extend_from_slice(&off_size.to_le_bytes());
            toc.extend_from_slice(&size_method.to_le_bytes());
        }

        // EncryptionIVs (immediately after blocks, before methods)
        for iv in &ivs {
            toc.extend_from_slice(iv);
        }

        // CompressionMethods (2 * 32B)
        for m in ["Zlib", "LZ4"] {
            let mut slot = [0u8; 32];
            slot[..m.len()].copy_from_slice(m.as_bytes());
            toc.extend_from_slice(&slot);
        }

        // Signatures if FLAG_SIGNED
        if cfg.flags & FLAG_SIGNED != 0 {
            let hash_size = 32usize;
            toc.extend_from_slice(&(hash_size as u32).to_le_bytes());
            toc.extend(std::iter::repeat_n(
                0xCCu8,
                hash_size * 2 + 20 * block_count,
            ));
        }

        // PatchFlags if v11+ and FLAG_PATCH
        if cfg.version >= VER_TOC_PATCH_FLAGS && cfg.flags & FLAG_PATCH != 0 {
            toc.extend(std::iter::repeat_n(0x01u8, entry_count));
        }

        // DirectoryIndex
        if cfg.flags & FLAG_INDEXED != 0 {
            toc.extend_from_slice(&dir_index_bytes);
        }

        SyntheticContainer {
            toc,
            partitions,
            chunk_ids,
            chunk_data: [chunk0, chunk1, chunk2],
            dir_index_plain_len,
            compressed_sizes,
        }
    }

    fn verify_container_reads(store: &IoStore, syn: &SyntheticContainer) {
        let names: Vec<&str> = store.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "Game/Content/Config/Data.bin",
                "Game/Content/Meshes/Cube.uasset",
                "Game/Content/Meshes/Cube.ubulk",
            ]
        );
        assert_eq!(
            store.read("Game/Content/Meshes/Cube.uasset").unwrap(),
            syn.chunk_data[0]
        );
        assert_eq!(
            store.read("Game/Content/Meshes/Cube.ubulk").unwrap(),
            syn.chunk_data[1]
        );
        assert_eq!(
            store.read("Game/Content/Config/Data.bin").unwrap(),
            syn.chunk_data[2]
        );
        for (cid, expected) in syn.chunk_ids.iter().zip(&syn.chunk_data) {
            assert_eq!(&store.read_chunk(cid).unwrap(), expected);
        }
    }

    #[test]
    fn reads_ue56_aes_ctr_indexed_utoc_and_ucas() {
        let key_bytes = fill_test_bytes::<32>(0x37);
        let key = AesKey::from_bytes(&key_bytes);

        for pad_trailing in [true, false] {
            let syn = build_synthetic_container(
                &key_bytes,
                &SyntheticConfig {
                    pad_ctr_trailing_block: pad_trailing,
                    ..Default::default()
                },
            );
            assert_ne!(syn.dir_index_plain_len % 16, 0);
            assert!(syn.compressed_sizes.iter().all(|&s| s % 16 != 0));

            let store = IoStore::from_parts(
                "pakchunk0.utoc".into(),
                &syn.toc,
                syn.partitions.clone(),
                Some(key.clone()),
            )
            .unwrap();
            assert!(store.encrypted);
            assert_eq!(store.encryption_method, ENC_AES_CTR);
            verify_container_reads(&store, &syn);
        }
    }

    #[test]
    fn reads_ue56_aes_ctr_signed_and_v11_patch_containers() {
        let key_bytes = fill_test_bytes::<32>(0x5C);
        let key = AesKey::from_bytes(&key_bytes);

        let signed = build_synthetic_container(
            &key_bytes,
            &SyntheticConfig {
                version: 10,
                flags: FLAG_ENCRYPTED | FLAG_SIGNED | FLAG_INDEXED,
                ..Default::default()
            },
        );
        let store = IoStore::from_parts(
            "signed.utoc".into(),
            &signed.toc,
            signed.partitions.clone(),
            Some(key.clone()),
        )
        .unwrap();
        verify_container_reads(&store, &signed);

        let v11_patch = build_synthetic_container(
            &key_bytes,
            &SyntheticConfig {
                version: VER_TOC_PATCH_FLAGS,
                flags: FLAG_ENCRYPTED | FLAG_SIGNED | FLAG_INDEXED | FLAG_PATCH,
                ..Default::default()
            },
        );
        let patch_store = IoStore::from_parts(
            "patch_v11.utoc".into(),
            &v11_patch.toc,
            v11_patch.partitions.clone(),
            Some(key),
        )
        .unwrap();
        verify_container_reads(&patch_store, &v11_patch);
    }

    #[test]
    fn reads_ue56_aes_ctr_non_indexed_by_chunk_id() {
        let key_bytes = fill_test_bytes::<32>(0x91);
        let key = AesKey::from_bytes(&key_bytes);
        let syn = build_synthetic_container(
            &key_bytes,
            &SyntheticConfig {
                flags: FLAG_ENCRYPTED,
                ..Default::default()
            },
        );

        // Opening without key succeeds when there is no directory index; read_chunk requires key.
        let no_key_store = IoStore::from_parts(
            "nonindexed.utoc".into(),
            &syn.toc,
            syn.partitions.clone(),
            None,
        )
        .unwrap();
        assert!(no_key_store.entries.is_empty());
        let err = no_key_store.read_chunk(&syn.chunk_ids[0]).unwrap_err();
        assert!(err.to_string().contains("--aes-key"), "got: {err}");

        let store = IoStore::from_parts(
            "nonindexed.utoc".into(),
            &syn.toc,
            syn.partitions.clone(),
            Some(key),
        )
        .unwrap();
        assert_eq!(store.ivs.len(), 5);
        for (cid, expected) in syn.chunk_ids.iter().zip(&syn.chunk_data) {
            assert_eq!(&store.read_chunk(cid).unwrap(), expected);
        }
    }

    #[test]
    fn reads_ue56_aes_ctr_multi_partition() {
        let key_bytes = fill_test_bytes::<32>(0xA4);
        let key = AesKey::from_bytes(&key_bytes);
        let syn = build_synthetic_container(
            &key_bytes,
            &SyntheticConfig {
                partition_size: 128,
                ..Default::default()
            },
        );
        assert!(syn.partitions.len() >= 2);
        let store = IoStore::from_parts(
            "multipart.utoc".into(),
            &syn.toc,
            syn.partitions.clone(),
            Some(key),
        )
        .unwrap();
        verify_container_reads(&store, &syn);
    }

    #[test]
    fn aes_ctr_validates_ivs_even_without_encrypted_flag() {
        let key_bytes = fill_test_bytes::<32>(0x11);
        let syn = build_synthetic_container(
            &key_bytes,
            &SyntheticConfig {
                flags: FLAG_INDEXED,
                encryption_method: ENC_AES_CTR,
                ..Default::default()
            },
        );
        let store = IoStore::from_parts(
            "ctr_unencrypted.utoc".into(),
            &syn.toc,
            syn.partitions.clone(),
            None,
        )
        .unwrap();
        assert!(!store.encrypted);
        assert_eq!(store.ivs.len(), 6);
        verify_container_reads(&store, &syn);
    }

    #[test]
    fn aes_ctr_error_paths() {
        let key_bytes = fill_test_bytes::<32>(0x22);
        let wrong_key = AesKey::from_bytes(&fill_test_bytes(0x55));

        // 1. Indexed CTR without key -> Unsupported ("--aes-key").
        let indexed = build_synthetic_container(&key_bytes, &SyntheticConfig::default());
        let err = IoStore::from_parts(
            "missing_key.utoc".into(),
            &indexed.toc,
            indexed.partitions.clone(),
            None,
        )
        .unwrap_err();
        assert!(matches!(err, ParseError::Unsupported(_)));
        assert!(err.to_string().contains("--aes-key"), "got: {err}");

        // 2. Indexed CTR with wrong key -> InvalidData ("wrong AES key").
        let err = IoStore::from_parts(
            "wrong_key.utoc".into(),
            &indexed.toc,
            indexed.partitions.clone(),
            Some(wrong_key.clone()),
        )
        .unwrap_err();
        assert!(matches!(err, ParseError::InvalidData { .. }));
        assert!(err.to_string().contains("wrong AES key"), "got: {err}");

        // 3. Non-indexed CTR with wrong key on compressed chunk -> DecompressionFailed.
        let non_indexed = build_synthetic_container(
            &key_bytes,
            &SyntheticConfig {
                flags: FLAG_ENCRYPTED,
                ..Default::default()
            },
        );
        let bad_store = IoStore::from_parts(
            "bad_nonindexed.utoc".into(),
            &non_indexed.toc,
            non_indexed.partitions.clone(),
            Some(wrong_key),
        )
        .unwrap();
        let err = bad_store.read_chunk(&non_indexed.chunk_ids[0]).unwrap_err();
        assert!(
            matches!(err, ParseError::DecompressionFailed { .. }),
            "got: {err}"
        );

        // 4. Mismatched EncryptionIVCount -> InvalidData { offset: 104, .. }.
        let bad_iv_count = build_synthetic_container(
            &key_bytes,
            &SyntheticConfig {
                header_iv_count_override: Some(99),
                ..Default::default()
            },
        );
        let err = IoStore::from_parts(
            "bad_iv_count.utoc".into(),
            &bad_iv_count.toc,
            bad_iv_count.partitions,
            Some(AesKey::from_bytes(&key_bytes)),
        )
        .unwrap_err();
        assert!(matches!(err, ParseError::InvalidData { offset: 104, .. }));

        // 5. Truncated EncryptionIVs table -> UnexpectedEof inside IV read.
        // Header + 3*12 ChunkIds + 3*10 OffsetLengths + 5*12 Blocks = 270 bytes before EncryptionIVs.
        let mut trunc_toc = indexed.toc.clone();
        trunc_toc.truncate(HEADER_SIZE + 3 * 12 + 3 * 10 + 5 * 12 + 12);
        let err = IoStore::from_parts(
            "trunc_ivs.utoc".into(),
            &trunc_toc,
            indexed.partitions.clone(),
            Some(AesKey::from_bytes(&key_bytes)),
        )
        .unwrap_err();
        assert!(
            matches!(
                err,
                ParseError::UnexpectedEof {
                    needed: 72,
                    available: 12,
                    ..
                }
            ),
            "got: {err}"
        );

        // 6. Unsupported encryption_method (3) -> Unsupported.
        let bad_method = build_synthetic_container(
            &key_bytes,
            &SyntheticConfig {
                header_method_override: Some(3),
                ..Default::default()
            },
        );
        let err = IoStore::from_parts(
            "bad_method.utoc".into(),
            &bad_method.toc,
            bad_method.partitions,
            Some(AesKey::from_bytes(&key_bytes)),
        )
        .unwrap_err();
        assert!(matches!(err, ParseError::Unsupported(_)), "got: {err}");

        // 7. Unsupported v12 EncryptedTocSections -> Unsupported.
        let v12 = build_synthetic_container(
            &key_bytes,
            &SyntheticConfig {
                version: VER_ENCRYPTED_TOC_SECTIONS,
                ..Default::default()
            },
        );
        let err = IoStore::from_parts(
            "v12.utoc".into(),
            &v12.toc,
            v12.partitions,
            Some(AesKey::from_bytes(&key_bytes)),
        )
        .unwrap_err();
        assert!(matches!(err, ParseError::Unsupported(_)), "got: {err}");
    }

    #[test]
    fn preserves_unencrypted_and_aes_ecb_containers() {
        let key_bytes = fill_test_bytes::<32>(0x77);
        let key = AesKey::from_bytes(&key_bytes);

        // Unencrypted v5 & v10
        for version in [5u8, 10] {
            let syn = build_synthetic_container(
                &key_bytes,
                &SyntheticConfig {
                    version,
                    flags: FLAG_INDEXED,
                    encryption_method: ENC_NONE,
                    ..Default::default()
                },
            );
            let store =
                IoStore::from_parts("plain.utoc".into(), &syn.toc, syn.partitions.clone(), None)
                    .unwrap();
            assert!(!store.encrypted);
            verify_container_reads(&store, &syn);
        }

        // AES-ECB v5 (with non-zero reserved bytes at offsets 81 and 104, which must be ignored)
        let ecb_v5 = build_synthetic_container(
            &key_bytes,
            &SyntheticConfig {
                version: 5,
                flags: FLAG_ENCRYPTED | FLAG_INDEXED,
                encryption_method: ENC_NONE,
                header_method_override: Some(ENC_AES_CTR),
                header_iv_count_override: Some(999),
                ..Default::default()
            },
        );
        let store_v5 = IoStore::from_parts(
            "ecb_v5.utoc".into(),
            &ecb_v5.toc,
            ecb_v5.partitions.clone(),
            Some(key.clone()),
        )
        .unwrap();
        assert!(store_v5.encrypted);
        assert_eq!(store_v5.encryption_method, ENC_AES_ECB);
        verify_container_reads(&store_v5, &ecb_v5);

        // AES-ECB v10
        let ecb_v10 = build_synthetic_container(
            &key_bytes,
            &SyntheticConfig {
                version: 10,
                flags: FLAG_ENCRYPTED | FLAG_INDEXED,
                encryption_method: ENC_AES_ECB,
                ..Default::default()
            },
        );
        let err = IoStore::from_parts(
            "ecb_v10_nokey.utoc".into(),
            &ecb_v10.toc,
            ecb_v10.partitions.clone(),
            None,
        )
        .unwrap_err();
        assert!(err.to_string().contains("--aes-key"));

        let store_v10 = IoStore::from_parts(
            "ecb_v10.utoc".into(),
            &ecb_v10.toc,
            ecb_v10.partitions.clone(),
            Some(key),
        )
        .unwrap();
        assert!(store_v10.encrypted);
        assert_eq!(store_v10.encryption_method, ENC_AES_ECB);
        verify_container_reads(&store_v10, &ecb_v10);
    }

    struct HeaderSpec {
        version: u8,
        entry_count: u32,
        block_count: u32,
        method_count: u32,
        method_len: u32,
        compression_block_size: u32,
        directory_index_size: u32,
        flags: u8,
        encryption_method: u8,
        header_iv_count: u32,
    }

    impl Default for HeaderSpec {
        fn default() -> Self {
            Self {
                version: 10,
                entry_count: 0,
                block_count: 0,
                method_count: 0,
                method_len: 32,
                compression_block_size: 64,
                directory_index_size: 0,
                flags: 0,
                encryption_method: ENC_NONE,
                header_iv_count: 0,
            }
        }
    }

    fn minimal_toc_header(spec: HeaderSpec) -> Vec<u8> {
        let mut toc = vec![0u8; HEADER_SIZE];
        toc[..16].copy_from_slice(TOC_MAGIC);
        toc[16] = spec.version;
        toc[20..24].copy_from_slice(&(HEADER_SIZE as u32).to_le_bytes());
        toc[24..28].copy_from_slice(&spec.entry_count.to_le_bytes());
        toc[28..32].copy_from_slice(&spec.block_count.to_le_bytes());
        toc[32..36].copy_from_slice(&12u32.to_le_bytes());
        toc[36..40].copy_from_slice(&spec.method_count.to_le_bytes());
        toc[40..44].copy_from_slice(&spec.method_len.to_le_bytes());
        toc[44..48].copy_from_slice(&spec.compression_block_size.to_le_bytes());
        toc[48..52].copy_from_slice(&spec.directory_index_size.to_le_bytes());
        toc[52..56].copy_from_slice(&1u32.to_le_bytes());
        toc[80] = spec.flags;
        toc[81] = spec.encryption_method;
        toc[88..96].copy_from_slice(&u64::MAX.to_le_bytes());
        toc[104..108].copy_from_slice(&spec.header_iv_count.to_le_bytes());
        toc
    }

    #[test]
    fn short_block_cannot_borrow_from_next_block() {
        let mut toc = minimal_toc_header(HeaderSpec {
            block_count: 2,
            compression_block_size: 8,
            ..Default::default()
        });
        for (offset, size) in [(0u64, 4u32), (4, 8)] {
            toc.extend((offset | ((size as u64) << 40)).to_le_bytes());
            toc.extend(size.to_le_bytes());
        }
        let bytes = [vec![1u8; 4], vec![2; 8]].concat();
        let store =
            IoStore::from_parts("short.utoc".into(), &toc, vec![Arc::new(bytes)], None).unwrap();
        assert!(matches!(
            store.read_range(0, 10),
            Err(ParseError::UnexpectedEof { .. })
        ));
    }

    #[test]
    fn rejects_invalid_filename_index() {
        let syn = build_synthetic_container(
            &fill_test_bytes(0),
            &SyntheticConfig {
                flags: FLAG_INDEXED,
                encryption_method: ENC_NONE,
                ..Default::default()
            },
        );
        let mut store =
            IoStore::from_parts("plain.utoc".into(), &syn.toc, syn.partitions, None).unwrap();
        let mut index = build_dir_index();
        let first_file = 4 + "../../../Game/Content/".len() + 1 + 4 + 3 * 16 + 4;
        index[first_file..first_file + 4].copy_from_slice(&99u32.to_le_bytes());
        assert!(store.read_directory_index(&index).is_err());
        assert!(store.find("Game/Content/Meshes").is_none());
    }

    #[test]
    fn rejects_malformed_compression_method_counts_without_oom() {
        // method_count = u32::MAX, method_len = 0 -> InvalidData (never OOM/abort)
        let toc_oom = minimal_toc_header(HeaderSpec {
            method_count: u32::MAX,
            method_len: 0,
            ..Default::default()
        });
        let err = IoStore::from_parts("oom.utoc".into(), &toc_oom, vec![], None).unwrap_err();
        assert!(
            matches!(err, ParseError::InvalidData { offset: 36, .. }),
            "got: {err}"
        );

        // method_count > 0 with method_len = 0 -> InvalidData at method_len offset 40
        let toc_zero_len = minimal_toc_header(HeaderSpec {
            method_count: 1,
            method_len: 0,
            ..Default::default()
        });
        let err = IoStore::from_parts("zero_method_len.utoc".into(), &toc_zero_len, vec![], None)
            .unwrap_err();
        assert!(
            matches!(err, ParseError::InvalidData { offset: 40, .. }),
            "got: {err}"
        );

        // method_count > 255 -> InvalidData at method_count offset 36
        let toc_too_many = minimal_toc_header(HeaderSpec {
            method_count: 256,
            ..Default::default()
        });
        let err = IoStore::from_parts("too_many_methods.utoc".into(), &toc_too_many, vec![], None)
            .unwrap_err();
        assert!(
            matches!(err, ParseError::InvalidData { offset: 36, .. }),
            "got: {err}"
        );

        // method_count * method_len exceeds remaining bytes -> InvalidData
        let toc_overflow = minimal_toc_header(HeaderSpec {
            method_count: 8,
            method_len: 64,
            ..Default::default()
        });
        let err = IoStore::from_parts("oversized_methods.utoc".into(), &toc_overflow, vec![], None)
            .unwrap_err();
        assert!(
            matches!(err, ParseError::InvalidData { offset: 36, .. }),
            "got: {err}"
        );

        // method_count = 0 with method_len = 0 is valid
        let toc_none = minimal_toc_header(HeaderSpec {
            method_count: 0,
            method_len: 0,
            ..Default::default()
        });
        let store = IoStore::from_parts("no_methods.utoc".into(), &toc_none, vec![], None).unwrap();
        assert_eq!(store.methods, vec![String::new()]);
    }

    #[test]
    fn uncompressed_block_clamps_to_uncompressed_size_without_cross_block_bleed() {
        // Challenger 2 Probe 5a-2 regression:
        // compression_block_size = 8, chunk (0, 12)
        // Block 0: offset=0, compressed=20 (> size=8), method=0 -> bytes 0..20
        // Block 1: offset=20, compressed=4, size=4, method=0 -> [0xAA, 0xBB, 0xCC, 0xDD]
        let mut toc = minimal_toc_header(HeaderSpec {
            entry_count: 1,
            block_count: 2,
            compression_block_size: 8,
            ..Default::default()
        });
        let cid = ChunkId {
            id: 0x5A02,
            index: 0,
            kind: ChunkId::BULK_DATA,
        };
        // ChunkId (12B)
        toc.extend_from_slice(&cid.id.to_le_bytes());
        toc.extend_from_slice(&cid.index.to_be_bytes());
        toc.push(0);
        toc.push(cid.kind);
        // ChunkOffsetLength (offset=0, length=12)
        toc.extend_from_slice(&0u64.to_be_bytes()[3..8]);
        toc.extend_from_slice(&12u64.to_be_bytes()[3..8]);
        // Block 0: offset=0, compressed=20, size=8, method=0
        let b0_off_size = 20u64 << 40;
        let b0_size_method = 8u32;
        toc.extend_from_slice(&b0_off_size.to_le_bytes());
        toc.extend_from_slice(&b0_size_method.to_le_bytes());
        // Block 1: offset=20, compressed=4, size=4, method=0
        let b1_off_size = 20u64 | (4u64 << 40);
        let b1_size_method = 4u32;
        toc.extend_from_slice(&b1_off_size.to_le_bytes());
        toc.extend_from_slice(&b1_size_method.to_le_bytes());

        let mut ucas: Vec<u8> = (0u8..20).collect();
        ucas.extend_from_slice(&[0xAA, 0xBB, 0xCC, 0xDD]);
        let store =
            IoStore::from_parts("probe_5a2.utoc".into(), &toc, vec![Arc::new(ucas)], None).unwrap();
        let got = store.read_chunk(&cid).unwrap();
        assert_eq!(got, vec![0, 1, 2, 3, 4, 5, 6, 7, 0xAA, 0xBB, 0xCC, 0xDD]);
    }

    #[test]
    fn v10_and_v11_non_ctr_ignore_header_iv_count_and_unencrypted_method_byte() {
        let key_bytes = fill_test_bytes::<32>(0x61);
        let key = AesKey::from_bytes(&key_bytes);

        for version in [VER_CONTAINER_ENCRYPTION_METHOD, VER_TOC_PATCH_FLAGS] {
            // Unencrypted v10/v11 with non-zero byte 81 and non-zero header_iv_count
            let plain = build_synthetic_container(
                &key_bytes,
                &SyntheticConfig {
                    version,
                    flags: FLAG_INDEXED,
                    encryption_method: ENC_NONE,
                    header_method_override: Some(0x7F),
                    header_iv_count_override: Some(99),
                    ..Default::default()
                },
            );
            let store = IoStore::from_parts(
                "v10_plain_reserved.utoc".into(),
                &plain.toc,
                plain.partitions.clone(),
                None,
            )
            .unwrap();
            assert!(!store.encrypted);
            assert!(store.ivs.is_empty());
            verify_container_reads(&store, &plain);

            // Encrypted ECB v10/v11 with non-zero header_iv_count
            let ecb = build_synthetic_container(
                &key_bytes,
                &SyntheticConfig {
                    version,
                    flags: FLAG_ENCRYPTED | FLAG_INDEXED,
                    encryption_method: ENC_AES_ECB,
                    header_iv_count_override: Some(77),
                    ..Default::default()
                },
            );
            let store = IoStore::from_parts(
                "v10_ecb_nonzero_iv_count.utoc".into(),
                &ecb.toc,
                ecb.partitions.clone(),
                Some(key.clone()),
            )
            .unwrap();
            assert!(store.encrypted);
            assert_eq!(store.encryption_method, ENC_AES_ECB);
            assert!(store.ivs.is_empty());
            verify_container_reads(&store, &ecb);

            // Encrypted v10/v11 with ENC_NONE falls back conservatively to AES-ECB
            let ecb_fallback = build_synthetic_container(
                &key_bytes,
                &SyntheticConfig {
                    version,
                    flags: FLAG_ENCRYPTED | FLAG_INDEXED,
                    encryption_method: ENC_NONE,
                    header_iv_count_override: Some(5),
                    ..Default::default()
                },
            );
            let store = IoStore::from_parts(
                "v10_enc_none_fallback.utoc".into(),
                &ecb_fallback.toc,
                ecb_fallback.partitions.clone(),
                Some(key.clone()),
            )
            .unwrap();
            assert!(store.encrypted);
            assert_eq!(store.encryption_method, ENC_NONE);
            assert!(store.ivs.is_empty());
            verify_container_reads(&store, &ecb_fallback);
        }
    }

    #[test]
    fn v12_allows_plain_unencrypted_and_rejects_encrypted_signed_patch_or_ctr() {
        let key_bytes = fill_test_bytes::<32>(0x44);
        let key = AesKey::from_bytes(&key_bytes);

        // Plain unencrypted v12 parses cleanly (even with legacy non-zero bytes at 81/104)
        let plain_v12 = build_synthetic_container(
            &key_bytes,
            &SyntheticConfig {
                version: VER_ENCRYPTED_TOC_SECTIONS,
                flags: FLAG_INDEXED,
                encryption_method: ENC_NONE,
                header_method_override: Some(ENC_AES_ECB),
                header_iv_count_override: Some(12),
                ..Default::default()
            },
        );
        let store = IoStore::from_parts(
            "plain_v12.utoc".into(),
            &plain_v12.toc,
            plain_v12.partitions.clone(),
            None,
        )
        .unwrap();
        assert!(!store.encrypted);
        verify_container_reads(&store, &plain_v12);

        // v12 with FLAG_ENCRYPTED (CTR or ECB), FLAG_SIGNED, FLAG_PATCH, or ENC_AES_CTR -> Unsupported
        for (flags, method) in [
            (FLAG_ENCRYPTED | FLAG_INDEXED, ENC_AES_CTR),
            (FLAG_ENCRYPTED | FLAG_INDEXED, ENC_AES_ECB),
            (FLAG_ENCRYPTED | FLAG_INDEXED, ENC_NONE),
            (FLAG_SIGNED | FLAG_INDEXED, ENC_NONE),
            (FLAG_PATCH | FLAG_INDEXED, ENC_NONE),
            (FLAG_INDEXED, ENC_AES_CTR),
        ] {
            let syn = build_synthetic_container(
                &key_bytes,
                &SyntheticConfig {
                    version: VER_ENCRYPTED_TOC_SECTIONS,
                    flags,
                    encryption_method: method,
                    ..Default::default()
                },
            );
            let err = IoStore::from_parts(
                "unsupported_v12.utoc".into(),
                &syn.toc,
                syn.partitions,
                Some(key.clone()),
            )
            .unwrap_err();
            assert!(
                matches!(err, ParseError::Unsupported(_)),
                "flags={flags:#x} method={method} got: {err}"
            );
        }
    }

    #[test]
    fn aes_ctr_zero_dir_index_and_zero_blocks_and_ecb_unaligned_dir_index() {
        let key_bytes = fill_test_bytes::<32>(0x88);
        let key = AesKey::from_bytes(&key_bytes);

        // 1. FLAG_INDEXED | FLAG_ENCRYPTED + ENC_AES_CTR with directory_index_size == 0
        //    expected_ivs = 1 (block) + 1 (dir index flag) = 2
        let iv_block = fill_test_bytes::<12>(0x11);
        let iv_index = fill_test_bytes::<12>(0x22);
        let payload = b"ctr-zero-dir-index";
        let mut encrypted_block = payload.to_vec();
        key.decrypt_ctr(&iv_block, &mut encrypted_block);

        let cid = ChunkId {
            id: 0x7001,
            index: 0,
            kind: ChunkId::BULK_DATA,
        };
        let mut toc = minimal_toc_header(HeaderSpec {
            entry_count: 1,
            block_count: 1,
            flags: FLAG_INDEXED | FLAG_ENCRYPTED,
            encryption_method: ENC_AES_CTR,
            header_iv_count: 2,
            ..Default::default()
        });
        toc.extend_from_slice(&cid.id.to_le_bytes());
        toc.extend_from_slice(&cid.index.to_be_bytes());
        toc.push(0);
        toc.push(cid.kind);
        toc.extend_from_slice(&0u64.to_be_bytes()[3..8]);
        toc.extend_from_slice(&(payload.len() as u64).to_be_bytes()[3..8]);
        let off_size = (payload.len() as u64) << 40;
        let size_method = payload.len() as u32;
        toc.extend_from_slice(&off_size.to_le_bytes());
        toc.extend_from_slice(&size_method.to_le_bytes());
        toc.extend_from_slice(&iv_block);
        toc.extend_from_slice(&iv_index);

        let store_no_key = IoStore::from_parts(
            "zero_dir_nokey.utoc".into(),
            &toc,
            vec![Arc::new(encrypted_block.clone())],
            None,
        )
        .unwrap();
        assert!(store_no_key.entries.is_empty());
        assert!(store_no_key
            .read_chunk(&cid)
            .unwrap_err()
            .to_string()
            .contains("--aes-key"));

        let store = IoStore::from_parts(
            "zero_dir.utoc".into(),
            &toc,
            vec![Arc::new(encrypted_block)],
            Some(key.clone()),
        )
        .unwrap();
        assert!(store.entries.is_empty());
        assert_eq!(store.ivs.len(), 2);
        assert_eq!(store.read_chunk(&cid).unwrap(), payload);

        // 2. block_count == 0 with FLAG_INDEXED | FLAG_ENCRYPTED + ENC_AES_CTR (1 IV for dir index)
        let mut dir_plain = Vec::new();
        push_fstring(&mut dir_plain, "../../../Game/Content/");
        dir_plain.extend_from_slice(&1u32.to_le_bytes());
        for v in [u32::MAX, u32::MAX, u32::MAX, 0u32] {
            dir_plain.extend_from_slice(&v.to_le_bytes());
        }
        dir_plain.extend_from_slice(&1u32.to_le_bytes());
        for v in [0u32, u32::MAX, 0u32] {
            dir_plain.extend_from_slice(&v.to_le_bytes());
        }
        dir_plain.extend_from_slice(&1u32.to_le_bytes());
        push_fstring(&mut dir_plain, "Empty.bin");
        let mut dir_ctr = dir_plain.clone();
        key.decrypt_ctr(&iv_index, &mut dir_ctr);

        let empty_cid = ChunkId {
            id: 0x7002,
            index: 0,
            kind: ChunkId::BULK_DATA,
        };
        let mut toc_zero_blocks = minimal_toc_header(HeaderSpec {
            entry_count: 1,
            directory_index_size: dir_ctr.len() as u32,
            flags: FLAG_INDEXED | FLAG_ENCRYPTED,
            encryption_method: ENC_AES_CTR,
            header_iv_count: 1,
            ..Default::default()
        });
        toc_zero_blocks.extend_from_slice(&empty_cid.id.to_le_bytes());
        toc_zero_blocks.extend_from_slice(&empty_cid.index.to_be_bytes());
        toc_zero_blocks.push(0);
        toc_zero_blocks.push(empty_cid.kind);
        toc_zero_blocks.extend_from_slice(&0u64.to_be_bytes()[3..8]);
        toc_zero_blocks.extend_from_slice(&0u64.to_be_bytes()[3..8]);
        toc_zero_blocks.extend_from_slice(&iv_index);
        toc_zero_blocks.extend_from_slice(&dir_ctr);

        let zero_block_store = IoStore::from_parts(
            "zero_blocks.utoc".into(),
            &toc_zero_blocks,
            vec![],
            Some(key.clone()),
        )
        .unwrap();
        assert_eq!(zero_block_store.ivs.len(), 1);
        assert_eq!(zero_block_store.entries.len(), 1);
        assert_eq!(zero_block_store.entries[0].name, "Game/Content/Empty.bin");
        assert_eq!(
            zero_block_store.read_chunk(&empty_cid).unwrap(),
            Vec::<u8>::new()
        );
        assert!(matches!(
            zero_block_store.read_range(0, 10).unwrap_err(),
            ParseError::IndexOutOfRange { .. }
        ));

        // 3. AES-ECB with unaligned directory_index_size (% 16 != 0)
        // 3a. Aligned ECB ciphertext + 3 unaligned trailing bytes: decrypts ..n cleanly without panic.
        let mut dir_ecb_unaligned = dir_plain;
        let aligned = align16(dir_ecb_unaligned.len() as u64).unwrap() as usize;
        dir_ecb_unaligned.resize(aligned, 0);
        aes256_encrypt_ecb(&key_bytes, &mut dir_ecb_unaligned);
        dir_ecb_unaligned.extend_from_slice(&[0xDE, 0xAD, 0xBF]);
        assert_ne!(dir_ecb_unaligned.len() % 16, 0);

        let mut toc_ecb_unaligned = minimal_toc_header(HeaderSpec {
            entry_count: 1,
            directory_index_size: dir_ecb_unaligned.len() as u32,
            flags: FLAG_INDEXED | FLAG_ENCRYPTED,
            encryption_method: ENC_AES_ECB,
            ..Default::default()
        });
        toc_ecb_unaligned.extend_from_slice(&empty_cid.id.to_le_bytes());
        toc_ecb_unaligned.extend_from_slice(&empty_cid.index.to_be_bytes());
        toc_ecb_unaligned.push(0);
        toc_ecb_unaligned.push(empty_cid.kind);
        toc_ecb_unaligned.extend_from_slice(&0u64.to_be_bytes()[3..8]);
        toc_ecb_unaligned.extend_from_slice(&0u64.to_be_bytes()[3..8]);
        toc_ecb_unaligned.extend_from_slice(&dir_ecb_unaligned);

        let ecb_store = IoStore::from_parts(
            "ecb_unaligned_tail.utoc".into(),
            &toc_ecb_unaligned,
            vec![],
            Some(key.clone()),
        )
        .unwrap();
        assert_eq!(ecb_store.entries.len(), 1);
        assert_eq!(ecb_store.entries[0].name, "Game/Content/Empty.bin");

        // 3b. Sub-16-byte AES-ECB directory index (15 bytes): no panic, returns InvalidData.
        let mut toc_ecb_15 = minimal_toc_header(HeaderSpec {
            directory_index_size: 15,
            flags: FLAG_INDEXED | FLAG_ENCRYPTED,
            encryption_method: ENC_AES_ECB,
            ..Default::default()
        });
        toc_ecb_15.extend_from_slice(&[0x42u8; 15]);
        let err =
            IoStore::from_parts("ecb_15.utoc".into(), &toc_ecb_15, vec![], Some(key)).unwrap_err();
        assert!(matches!(err, ParseError::InvalidData { .. }), "got: {err}");
    }
}
