// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! UE4/UE5 `FByteBulkData`: a header, then the payload inline, later in
//! the same file, or in the package's `.ubulk` (CUE4Parse
//! `FByteBulkDataHeader.cs`, `TBulkData.cs`).

use crate::binary::BinaryReader;
use crate::error::{ParseError, Result};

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
        return Ok((BulkPayload::Empty, false));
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::binary::BinaryWriter;
    use std::io::Write;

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
            start,
            ue4: 504,
        };
        let got = read_bulk_inflated(&mut BinaryReader::new(&data), &f).unwrap();
        assert_eq!(got.as_deref(), Some(payload.as_slice()));
        assert!(read_bulk(&mut BinaryReader::new(&data), &f).is_err());
    }
}
