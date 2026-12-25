// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! UE4/UE5 `FByteBulkData`: a header, then the payload inline, later in
//! the same file, or in the package's `.ubulk` (CUE4Parse
//! `FByteBulkDataHeader.cs`, `TBulkData.cs`).

use crate::binary::BinaryReader;
use crate::error::{ParseError, Result};
use crate::package::PACKAGE_FILE_TAG;

const MAX_EDITOR_BULK_BYTES: u64 = 512 * 1024 * 1024;

// `FEditorBulkData::EFlags`
const EBD_IS_VIRTUALIZED: u32 = 1 << 0;
const EBD_HAS_PAYLOAD_SIDECAR_FILE: u32 = 1 << 1;
const EBD_REFERENCES_LEGACY_FILE: u32 = 1 << 2;
const EBD_LEGACY_FILE_IS_COMPRESSED: u32 = 1 << 3;
const EBD_STORED_IN_PACKAGE_TRAILER: u32 = 1 << 9;
const EBD_IS_COOKED: u32 = 1 << 10;
const EBD_WAS_DETACHED: u32 = 1 << 11;

// `FPackageTrailer` tags
const TRAILER_HEADER_TAG: u64 = 0xD1C4_3B2E_80A5_F697;
const TRAILER_FOOTER_TAG: u64 = 0x29BF_CA04_5138_DE76;
const COMPRESSED_BUFFER_MAGIC: u32 = 0xB775_6362;

const PAYLOAD_AT_END_OF_FILE: u32 = 1 << 0;
const COMPRESSED_ZLIB: u32 = 1 << 1;
const COMPRESSED_LZO: u32 = 1 << 4;
const UNUSED: u32 = 1 << 5;
const FORCE_INLINE: u32 = 1 << 6;
const IN_SEPARATE_FILE: u32 = 1 << 8;
const OPTIONAL_PAYLOAD: u32 = 1 << 11;
const SIZE_64BIT: u32 = 1 << 13;
const DUPLICATE_NON_OPTIONAL: u32 = 1 << 14;
const BAD_DATA_VERSION: u32 = 1 << 15;
const NO_OFFSET_FIX_UP: u32 = 1 << 16;
const VER_UE4_BULKDATA_AT_LARGE_OFFSETS: i32 = 198;

/// Where a package's bulk payloads can live.
#[derive(Clone, Copy)]
pub struct BulkFiles<'a> {
    /// `.uasset` (+ `.uexp`) bytes.
    pub data: &'a [u8],
    pub ubulk: Option<&'a [u8]>,
    /// Optional payloads, such as a texture's top mips.
    pub uptnl: Option<&'a [u8]>,
    /// The summary's `BulkDataStartOffset`.
    pub start: i64,
    pub ue4: i32,
}

/// Outcome of reading a `FByteBulkData` header: inline/end-of-file/external
/// bytes, an explicitly empty/unused/optional bulk slot, or a non-empty external
/// `.ubulk` reference when no `.ubulk` buffer was supplied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BulkPayload<'a> {
    Bytes(&'a [u8]),
    Empty,
    MissingExternalFile,
}

/// Reads one bulk data header at `r` and returns its payload. `Ok(None)`
/// means the payload lives in a file we were not given (`.ubulk` /
/// `.uptnl`) or is empty.
pub fn read_bulk<'a>(r: &mut BinaryReader<'a>, f: &BulkFiles<'a>) -> Result<Option<&'a [u8]>> {
    match read_bulk_status(r, f)? {
        BulkPayload::Bytes(b) => Ok(Some(b)),
        BulkPayload::Empty | BulkPayload::MissingExternalFile => Ok(None),
    }
}

/// Reads one bulk data header at `r` and distinguishes an intentionally empty /
/// unused / optional slot from an external `.ubulk` reference missing its file.
pub fn read_bulk_status<'a>(
    r: &mut BinaryReader<'a>,
    f: &BulkFiles<'a>,
) -> Result<BulkPayload<'a>> {
    match read_bulk_raw(r, f)? {
        (BulkPayload::Bytes(_), true) => Err(ParseError::UnsupportedCompression {
            codec: "UE4/5 compressed bulk data (ZLIB/LZO)",
        }),
        (p, _) => Ok(p),
    }
}

/// The payload as stored, and whether it is ZLIB-compressed.
fn read_bulk_raw<'a>(
    r: &mut BinaryReader<'a>,
    f: &BulkFiles<'a>,
) -> Result<(BulkPayload<'a>, bool)> {
    let at = r.position();
    let flags = r.read_u32()?;
    let wide = flags & SIZE_64BIT != 0;
    let _count = if wide {
        r.read_i64()?
    } else {
        r.read_i32()? as i64
    };
    let size = if wide {
        r.read_i64()?
    } else {
        r.read_u32()? as i64
    };
    let mut offset = if f.ue4 >= VER_UE4_BULKDATA_AT_LARGE_OFFSETS {
        r.read_i64()?
    } else {
        r.read_i32()? as i64
    };
    if flags & NO_OFFSET_FIX_UP == 0 {
        offset += f.start;
    }
    if flags & BAD_DATA_VERSION != 0 {
        r.skip(2)?;
    }
    if flags & DUPLICATE_NON_OPTIONAL != 0 {
        r.skip(4 + if wide { 8 } else { 4 } + 8)?;
    }
    if size == 0 || flags & UNUSED != 0 {
        return Ok((BulkPayload::Empty, false));
    }
    if flags & COMPRESSED_LZO != 0 {
        return Err(ParseError::UnsupportedCompression {
            codec: "UE4/5 compressed bulk data (LZO)",
        });
    }
    let wrap = |b: &'a [u8]| (BulkPayload::Bytes(b), flags & COMPRESSED_ZLIB != 0);
    let size = size as usize;
    let slice = |buf: &'a [u8], pos: i64| -> Result<&'a [u8]> {
        usize::try_from(pos)
            .ok()
            .and_then(|p| buf.get(p..p.checked_add(size)?))
            .ok_or(ParseError::InvalidData {
                offset: at,
                message: format!(
                    "bulk payload {pos}+{size} is outside its file ({} bytes)",
                    buf.len()
                ),
            })
    };
    if flags & OPTIONAL_PAYLOAD != 0 {
        // Leaving it out is normal, so a missing or short file is not an error.
        let found = f.uptnl.and_then(|up| {
            let pos = if up.len() == size { 0 } else { offset };
            slice(up, pos).ok()
        });
        return Ok(found.map_or((BulkPayload::Empty, false), wrap));
    }
    if flags & IN_SEPARATE_FILE != 0 {
        let Some(ub) = f.ubulk else {
            return Ok((BulkPayload::MissingExternalFile, false));
        };
        let pos = if ub.len() == size { 0 } else { offset };
        return slice(ub, pos).map(wrap);
    }
    if flags & FORCE_INLINE == 0 && flags & PAYLOAD_AT_END_OF_FILE != 0 {
        return slice(f.data, offset).map(wrap);
    }
    // Inline: the payload follows the header.
    r.read_bytes(size).map(wrap)
}

/// Like [`read_bulk`], but also inflates a ZLIB-compressed payload.
pub fn read_bulk_inflated<'a>(
    r: &mut BinaryReader<'a>,
    f: &BulkFiles<'a>,
) -> Result<Option<Vec<u8>>> {
    match read_bulk_raw(r, f)? {
        (BulkPayload::Bytes(b), false) => Ok(Some(b.to_vec())),
        (BulkPayload::Bytes(b), true) => inflate_chunks(b).map(Some),
        _ => Ok(None),
    }
}

/// UE4 `FCompressedChunkInfo` stream: tag, block size, summed sizes, a
/// (compressed, uncompressed) pair per block (all `i64`), then the blocks.
fn inflate_chunks(data: &[u8]) -> Result<Vec<u8>> {
    const MAX_OUT: i64 = 512 << 20;
    let mut r = BinaryReader::new(data);
    let bad = |r: &BinaryReader, m: String| ParseError::InvalidData {
        offset: r.position(),
        message: m,
    };
    let tag = r.read_i64()?;
    let block = r.read_i64()?;
    r.skip(8)?; // summed compressed size
    let total = r.read_i64()?;
    if tag as u32 != crate::package::PACKAGE_FILE_TAG
        || block <= 0
        || !(0..=MAX_OUT).contains(&total)
    {
        return Err(bad(
            &r,
            format!("bad compressed bulk header (block {block}, size {total})"),
        ));
    }
    let blocks = (total as u64).div_ceil(block as u64) as usize;
    if blocks > r.remaining() / 16 {
        return Err(bad(
            &r,
            format!("compressed bulk table of {blocks} blocks is truncated"),
        ));
    }
    let mut sizes = Vec::with_capacity(blocks);
    for _ in 0..blocks {
        let (c, u) = (r.read_i64()?, r.read_i64()?);
        if c < 0 || !(0..=block).contains(&u) {
            return Err(bad(&r, format!("bad compressed bulk block ({c} / {u})")));
        }
        sizes.push((c as usize, u as usize));
    }
    let mut out = Vec::with_capacity(total as usize);
    for (c, u) in sizes {
        out.extend(crate::compression::decompress(
            crate::compression::CompressionCodec::Zlib,
            r.read_bytes(c)?,
            u,
        )?);
    }
    if out.len() != total as usize {
        return Err(bad(
            &r,
            format!("inflated {} bytes, expected {total}", out.len()),
        ));
    }
    Ok(out)
}

/// Read UE5.1+ `FEditorBulkData` and decompress its `FCompressedBuffer`
/// (either inline at `OffsetInFile` or via `FPackageTrailer` at EOF).
pub(crate) fn read_editor_bulk(r: &mut BinaryReader, data: &[u8]) -> Result<Option<Vec<u8>>> {
    let at = r.position();
    let flags = r.read_u32()?;
    r.skip(16)?; // BulkDataId: FGuid
    let payload_id_slice = r.read_bytes(20)?;
    let mut payload_id = [0u8; 20];
    payload_id.copy_from_slice(payload_id_slice);
    let payload_size = r.read_i64()?;

    let offset_in_file = if (flags & EBD_STORED_IN_PACKAGE_TRAILER) == 0
        && (flags & EBD_IS_VIRTUALIZED) == 0
        && (flags & EBD_IS_COOKED) == 0
    {
        Some(r.read_i64()?)
    } else {
        None
    };

    if payload_size == 0 || (flags & EBD_WAS_DETACHED) != 0 {
        return Ok(None);
    }

    if (flags & EBD_STORED_IN_PACKAGE_TRAILER) != 0 {
        if let Some(payload) = find_payload_in_package_trailer(data, &payload_id)? {
            return Ok(Some(payload));
        }
        if (flags & EBD_HAS_PAYLOAD_SIDECAR_FILE) != 0 {
            return Err(ParseError::Unsupported(
                "editor bulk data payload is stored in an external .upayload sidecar file".into(),
            ));
        }
        return Ok(None);
    }

    if (flags & EBD_HAS_PAYLOAD_SIDECAR_FILE) != 0 {
        return Err(ParseError::Unsupported(
            "editor bulk data payload is stored in an external .upayload sidecar file".into(),
        ));
    }

    if (flags & EBD_IS_VIRTUALIZED) != 0 {
        return Ok(None);
    }

    let Some(off) = offset_in_file else {
        return Ok(None);
    };
    if off < 0 {
        return Ok(None);
    }
    let off_usize = usize::try_from(off).map_err(|_| ParseError::InvalidData {
        offset: at,
        message: format!("invalid FEditorBulkData OffsetInFile {off}"),
    })?;

    if (flags & EBD_REFERENCES_LEGACY_FILE) != 0 {
        let len = usize::try_from(payload_size).map_err(|_| ParseError::InvalidData {
            offset: at,
            message: format!("invalid legacy bulk payload size {payload_size}"),
        })?;
        if (flags & EBD_LEGACY_FILE_IS_COMPRESSED) != 0 {
            let compressed = data
                .get(off_usize..)
                .ok_or_else(|| ParseError::InvalidData {
                    offset: at,
                    message: format!("legacy bulk offset {off_usize} out of range"),
                })?;
            let out = inflate_chunks(compressed)?;
            if out.len() != len {
                return Err(ParseError::InvalidData {
                    offset: at,
                    message: format!("inflated legacy bulk {} bytes, expected {len}", out.len()),
                });
            }
            return Ok(Some(out));
        }
        let end = off_usize
            .checked_add(len)
            .ok_or_else(|| ParseError::InvalidData {
                offset: at,
                message: "legacy bulk range overflow".into(),
            })?;
        let slice = data
            .get(off_usize..end)
            .ok_or_else(|| ParseError::InvalidData {
                offset: at,
                message: format!(
                    "legacy bulk payload {off_usize}..{end} out of bounds ({})",
                    data.len()
                ),
            })?;
        return Ok(Some(slice.to_vec()));
    }

    decompress_compressed_buffer(data, off_usize).map(Some)
}

/// Read a local payload from the package's EOF `FPackageTrailer`.
/// Returns `Ok(None)` if the entry is virtualized or not found locally.
fn find_payload_in_package_trailer(data: &[u8], id: &[u8; 20]) -> Result<Option<Vec<u8>>> {
    if data.len() < 20 {
        return Err(ParseError::InvalidData {
            offset: 0,
            message: "package too small for FPackageTrailer footer".into(),
        });
    }
    let footer_pos = data.len() - 20;
    let mut fr = BinaryReader::new(data);
    fr.seek(footer_pos as u64);
    let footer_tag = fr.read_u64()?;
    let trailer_len = fr.read_u64()?;
    let package_tag = fr.read_u32()?;
    if package_tag != PACKAGE_FILE_TAG || footer_tag != TRAILER_FOOTER_TAG {
        return Err(ParseError::InvalidData {
            offset: footer_pos as u64,
            message: format!(
                "invalid FPackageTrailer footer (tag=0x{footer_tag:016X}, pkg=0x{package_tag:08X})"
            ),
        });
    }
    let trailer_len_usize = usize::try_from(trailer_len)
        .ok()
        .filter(|&l| l >= 28 && l <= data.len())
        .ok_or_else(|| ParseError::InvalidData {
            offset: footer_pos as u64,
            message: format!("implausible FPackageTrailer length {trailer_len}"),
        })?;
    let trailer_pos = data.len() - trailer_len_usize;
    let mut tr = BinaryReader::new(data);
    tr.seek(trailer_pos as u64);
    let header_tag = tr.read_u64()?;
    if header_tag != TRAILER_HEADER_TAG {
        return Err(ParseError::InvalidData {
            offset: trailer_pos as u64,
            message: format!("invalid FPackageTrailer header tag 0x{header_tag:016X}"),
        });
    }
    let version = tr.read_u32()?;
    if version > 2 {
        return Err(ParseError::Unsupported(format!(
            "unsupported FPackageTrailer version {version}"
        )));
    }
    let header_len = tr.read_u32()? as usize;
    let payloads_data_len = tr.read_u64()?;
    let legacy_access_mode = if version < 1 {
        Some(tr.read_u8()?)
    } else {
        None
    };
    let num_payloads = tr.read_i32()?;
    if num_payloads < 0 {
        return Err(ParseError::InvalidData {
            offset: trailer_pos as u64,
            message: format!("negative FPackageTrailer NumPayloads {num_payloads}"),
        });
    }
    let payloads_base =
        trailer_pos
            .checked_add(header_len)
            .ok_or_else(|| ParseError::InvalidData {
                offset: trailer_pos as u64,
                message: "FPackageTrailer header overflow".into(),
            })?;
    let payloads_end = payloads_base
        .checked_add(usize::try_from(payloads_data_len).unwrap_or(usize::MAX))
        .ok_or_else(|| ParseError::InvalidData {
            offset: trailer_pos as u64,
            message: "FPackageTrailer payload region overflow".into(),
        })?;
    if payloads_end > data.len() {
        return Err(ParseError::InvalidData {
            offset: trailer_pos as u64,
            message: format!(
                "FPackageTrailer payloads exceed file size ({payloads_end} > {})",
                data.len()
            ),
        });
    }

    for _ in 0..num_payloads {
        let entry_id = tr.read_bytes(20)?;
        let entry_offset = tr.read_i64()?;
        let compressed_size = tr.read_u64()?;
        let raw_size = tr.read_u64()?;
        if version >= 2 {
            let _flags = tr.read_u16()?;
            let _filter_flags = tr.read_u16()?;
        }
        let access_mode = if version >= 1 {
            tr.read_u8()?
        } else if entry_offset != -1 {
            legacy_access_mode.unwrap_or(0)
        } else {
            2
        };

        if entry_id == id {
            return match access_mode {
                0 => {
                    if entry_offset < 0 {
                        return Ok(None);
                    }
                    let abs = payloads_base
                        .checked_add(usize::try_from(entry_offset).unwrap_or(usize::MAX))
                        .filter(|&p| p < payloads_end)
                        .ok_or_else(|| ParseError::InvalidData {
                            offset: trailer_pos as u64,
                            message: format!(
                                "FPackageTrailer local payload offset {entry_offset} out of bounds"
                            ),
                        })?;
                    decode_trailer_payload(
                        &data[..payloads_end],
                        abs,
                        compressed_size,
                        raw_size,
                        decompress_compressed_buffer,
                    )
                    .map(Some)
                }
                1 => Err(ParseError::Unsupported(
                    "FPackageTrailer payload is referenced in an external workspace domain file"
                        .into(),
                )),
                2 => Ok(None),
                other => Err(ParseError::InvalidData {
                    offset: tr.position(),
                    message: format!("unknown FPackageTrailer access mode {other}"),
                }),
            };
        }
    }
    Ok(None)
}

pub(super) fn decode_trailer_payload(
    data: &[u8],
    pos: usize,
    compressed_size: u64,
    raw_size: u64,
    decode: fn(&[u8], usize) -> Result<Vec<u8>>,
) -> Result<Vec<u8>> {
    let data = if compressed_size == 0 {
        data
    } else {
        usize::try_from(compressed_size)
            .ok()
            .and_then(|size| data.get(..pos.checked_add(size)?))
            .ok_or_else(|| ParseError::InvalidData {
                offset: pos as u64,
                message: "payload extends past the trailer data".into(),
            })?
    };
    let bytes = decode(data, pos)?;
    if raw_size != 0 && bytes.len() as u64 != raw_size {
        return Err(ParseError::InvalidData {
            offset: pos as u64,
            message: format!(
                "trailer payload decoded {} bytes, expected {raw_size}",
                bytes.len()
            ),
        });
    }
    Ok(bytes)
}

/// Decompress a UE5 `FCompressedBuffer` starting at `offset` inside `data`.
fn decompress_compressed_buffer(data: &[u8], offset: usize) -> Result<Vec<u8>> {
    let hdr = offset
        .checked_add(64)
        .and_then(|hdr_end| data.get(offset..hdr_end))
        .ok_or_else(|| ParseError::InvalidData {
            offset: offset as u64,
            message: format!(
                "truncated FCompressedBuffer header at {offset} (file len {})",
                data.len()
            ),
        })?;
    let magic = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
    if magic != COMPRESSED_BUFFER_MAGIC {
        return Err(ParseError::InvalidData {
            offset: offset as u64,
            message: format!("bad FCompressedBuffer magic 0x{magic:08X}"),
        });
    }
    let method = hdr[8];
    let block_size_exp = hdr[11];
    let block_count = u32::from_be_bytes([hdr[12], hdr[13], hdr[14], hdr[15]]) as usize;
    let total_raw_size = u64::from_be_bytes([
        hdr[16], hdr[17], hdr[18], hdr[19], hdr[20], hdr[21], hdr[22], hdr[23],
    ]);
    let total_compressed_size = u64::from_be_bytes([
        hdr[24], hdr[25], hdr[26], hdr[27], hdr[28], hdr[29], hdr[30], hdr[31],
    ]);

    if total_compressed_size < 64 || total_raw_size > MAX_EDITOR_BULK_BYTES {
        return Err(ParseError::InvalidData {
            offset: offset as u64,
            message: format!(
                "implausible FCompressedBuffer sizes (raw={total_raw_size}, compressed={total_compressed_size})"
            ),
        });
    }
    let comp_len = usize::try_from(total_compressed_size).map_err(|_| ParseError::InvalidData {
        offset: offset as u64,
        message: "FCompressedBuffer compressed size overflow".into(),
    })?;
    let end = offset
        .checked_add(comp_len)
        .ok_or_else(|| ParseError::InvalidData {
            offset: offset as u64,
            message: "FCompressedBuffer end offset overflow".into(),
        })?;
    let body = data
        .get(offset + 64..end)
        .ok_or_else(|| ParseError::InvalidData {
            offset: offset as u64,
            message: format!(
                "FCompressedBuffer {offset}..{end} exceeds buffer length {}",
                data.len()
            ),
        })?;

    let raw_len = total_raw_size as usize;
    if raw_len == 0 {
        return Ok(Vec::new());
    }

    match method {
        0 => {
            if body.len() < raw_len {
                return Err(ParseError::InvalidData {
                    offset: offset as u64,
                    message: format!(
                        "uncompressed FCompressedBuffer has {} bytes, expected {raw_len}",
                        body.len()
                    ),
                });
            }
            Ok(body[..raw_len].to_vec())
        }
        3 | 4 => {
            let codec = if method == 3 { "Oodle" } else { "LZ4" };
            if block_size_exp >= 31 {
                return Err(ParseError::InvalidData {
                    offset: offset as u64,
                    message: format!(
                        "implausible FCompressedBuffer block exponent {block_size_exp}"
                    ),
                });
            }
            let block_max = 1usize << block_size_exp;
            let meta_bytes = block_count
                .checked_mul(4)
                .ok_or_else(|| ParseError::InvalidData {
                    offset: offset as u64,
                    message: "FCompressedBuffer block table overflow".into(),
                })?;
            if body.len() < meta_bytes {
                return Err(ParseError::InvalidData {
                    offset: offset as u64,
                    message: "FCompressedBuffer truncated block size table".into(),
                });
            }
            if block_count == 0 && raw_len > 0 {
                return Err(ParseError::InvalidData {
                    offset: offset as u64,
                    message: format!("FCompressedBuffer has 0 blocks for raw size {raw_len}"),
                });
            }
            let mut pos = meta_bytes;
            let initial_cap = raw_len.min(body.len().saturating_mul(64).max(4096));
            let mut out = Vec::with_capacity(initial_cap);
            for i in 0..block_count {
                let c_size = u32::from_be_bytes([
                    body[i * 4],
                    body[i * 4 + 1],
                    body[i * 4 + 2],
                    body[i * 4 + 3],
                ]) as usize;
                let remaining = raw_len.saturating_sub(out.len());
                let raw_block = remaining.min(block_max);
                let chunk_end = pos
                    .checked_add(c_size)
                    .ok_or_else(|| ParseError::InvalidData {
                        offset: offset as u64,
                        message: "FCompressedBuffer block offset overflow".into(),
                    })?;
                let chunk = body
                    .get(pos..chunk_end)
                    .ok_or_else(|| ParseError::InvalidData {
                        offset: offset as u64,
                        message: format!(
                            "FCompressedBuffer block {i} ({pos}..{chunk_end}) truncated"
                        ),
                    })?;
                pos = chunk_end;
                if c_size >= raw_block {
                    out.extend_from_slice(&chunk[..raw_block]);
                } else {
                    let dec = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        crate::compression::decompress_named(codec, chunk, raw_block)
                    }))
                    .map_err(|_| ParseError::InvalidData {
                        offset: offset as u64,
                        message: format!(
                            "{codec} decompressor panicked on FCompressedBuffer block {i}"
                        ),
                    })??;
                    out.extend_from_slice(&dec);
                }
            }
            if out.len() != raw_len {
                return Err(ParseError::InvalidData {
                    offset: offset as u64,
                    message: format!(
                        "FCompressedBuffer decoded {} bytes, expected {raw_len}",
                        out.len()
                    ),
                });
            }
            Ok(out)
        }
        other => Err(ParseError::Unsupported(format!(
            "unsupported FCompressedBuffer compression method {other}"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::binary::BinaryWriter;
    use std::io::Write;

    #[test]
    fn truncated_block_table_is_rejected_before_allocation() {
        let data = [PACKAGE_FILE_TAG as i64, 1, 0, 2]
            .map(i64::to_le_bytes)
            .concat();
        assert!(
            matches!(inflate_chunks(&data), Err(ParseError::InvalidData {message,..}) if message.contains("table"))
        );
    }

    #[test]
    fn trailer_payload_cannot_read_next_entry() {
        let mut w = BinaryWriter::new();
        w.write_u64(TRAILER_HEADER_TAG);
        w.write_u32(1);
        let header_len = 28 + 2 * 45;
        w.write_u32(header_len);
        w.write_u64(130);
        w.write_i32(2);
        for id in 0..2 {
            w.write_bytes(&[id; 20]);
            w.write_i64(65 * i64::from(id));
            w.write_u64(65);
            w.write_u64(1);
            w.write_u8(0);
        }
        for byte in [7, 9] {
            let mut header = [0; 64];
            header[..4].copy_from_slice(&COMPRESSED_BUFFER_MAGIC.to_be_bytes());
            header[16..24].copy_from_slice(&1u64.to_be_bytes());
            header[24..32].copy_from_slice(&65u64.to_be_bytes());
            w.write_bytes(&header);
            w.write_u8(byte);
        }
        w.write_u64(TRAILER_FOOTER_TAG);
        w.write_u64(u64::from(header_len) + 130 + 20);
        w.write_u32(PACKAGE_FILE_TAG);
        let data = w.into_bytes();
        let mut wrong_size = data.clone();
        wrong_size[28 + 36] = 2; // first entry's raw size
        let mut bad = wrong_size.clone();
        bad[header_len as usize + 23] = 2;
        bad[header_len as usize + 31] = 66;
        for read in [
            read_editor_bulk,
            super::super::texture::read_editor_bulk,
            super::super::sound::read_editor_bulk,
        ] {
            let mut meta = [0; 48];
            meta[..4].copy_from_slice(&EBD_STORED_IN_PACKAGE_TRAILER.to_le_bytes());
            meta[40] = 1;
            assert!(read(&mut BinaryReader::new(&meta), &bad).is_err());
            assert!(read(&mut BinaryReader::new(&meta), &wrong_size).is_err());
            for (id, byte) in [(0, 7), (1, 9)] {
                meta[20..40].fill(id);
                assert_eq!(
                    read(&mut BinaryReader::new(&meta), &data).unwrap(),
                    Some(vec![byte])
                );
            }
        }
    }

    fn zlib(b: &[u8]) -> Vec<u8> {
        let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        e.write_all(b).unwrap();
        e.finish().unwrap()
    }

    /// A payload-at-end-of-file ZLIB bulk (uncooked texture source) inflates
    /// across blocks; the plain reader still refuses it.
    #[test]
    fn zlib_bulk_inflates_block_stream() {
        let payload: Vec<u8> = (0..300u32).map(|i| (i * 7) as u8).collect();
        let blocks: Vec<&[u8]> = payload.chunks(128).collect();
        let packed: Vec<Vec<u8>> = blocks.iter().map(|b| zlib(b)).collect();
        let mut chunk = BinaryWriter::new();
        chunk.write_i64(crate::package::PACKAGE_FILE_TAG as i64);
        chunk.write_i64(128);
        chunk.write_i64(packed.iter().map(Vec::len).sum::<usize>() as i64);
        chunk.write_i64(payload.len() as i64);
        for (p, b) in packed.iter().zip(&blocks) {
            chunk.write_i64(p.len() as i64);
            chunk.write_i64(b.len() as i64);
        }
        for p in &packed {
            chunk.write_bytes(p);
        }
        let chunk = chunk.into_bytes();
        let mut w = BinaryWriter::new();
        w.write_u32(PAYLOAD_AT_END_OF_FILE | COMPRESSED_ZLIB);
        w.write_i32(payload.len() as i32);
        w.write_i32(chunk.len() as i32);
        w.write_i64(0); // offset from BulkDataStartOffset
        let start = 20; // header bytes above
        w.write_bytes(&chunk);
        let data = w.into_bytes();
        let f = BulkFiles {
            data: &data,
            ubulk: None,
            uptnl: None,
            start,
            ue4: 504,
        };
        let got = read_bulk_inflated(&mut BinaryReader::new(&data), &f).unwrap();
        assert_eq!(got.as_deref(), Some(payload.as_slice()));
        assert!(read_bulk(&mut BinaryReader::new(&data), &f).is_err());
    }
}
