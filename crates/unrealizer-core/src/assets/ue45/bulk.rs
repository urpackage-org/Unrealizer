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
        return Ok(BulkPayload::Empty);
    }
    if flags & (COMPRESSED_ZLIB | COMPRESSED_LZO) != 0 {
        return Err(ParseError::UnsupportedCompression {
            codec: "UE4/5 compressed bulk data (ZLIB/LZO)",
        });
    }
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
        return Ok(BulkPayload::Empty);
    }
    if flags & IN_SEPARATE_FILE != 0 {
        let Some(ub) = f.ubulk else {
            return Ok(BulkPayload::MissingExternalFile);
        };
        let pos = if ub.len() == size { 0 } else { offset };
        return slice(ub, pos).map(BulkPayload::Bytes);
    }
    if flags & FORCE_INLINE == 0 && flags & PAYLOAD_AT_END_OF_FILE != 0 {
        return slice(f.data, offset).map(BulkPayload::Bytes);
    }
    // Inline: the payload follows the header.
    r.read_bytes(size).map(BulkPayload::Bytes)
}
