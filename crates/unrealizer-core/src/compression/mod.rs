// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! UE3 chunk decompression: zlib, LZO1X, and LZX (`ECompressionFlags`).
//!
//! Zlib, LZO1X, and LZX (`COMPRESS_ZLIB`, `COMPRESS_LZO`, `COMPRESS_LZX`) have
//! all been validated against real UT3 packages (PC, PS3, and Xbox 360).

mod flags;
mod lzo;
mod lzx;
mod lzxd;
pub mod named;
pub mod uz2;
mod zlib;

pub use flags::CompressionCodec;
pub use named::decompress_named;

use crate::binary::{BinaryReader, Endianness};
use crate::error::{ParseError, Result};
use crate::package::PACKAGE_FILE_TAG;

/// Maximum decompressed size permitted for a single UE3 compressed chunk (256 MiB).
const MAX_UE3_CHUNK_UNCOMPRESSED: usize = 256 << 20;

// Reading past the advertised output also makes streaming decoders check their trailers.
fn check_eof(mut decoder: impl std::io::Read) -> std::io::Result<()> {
    if decoder.read(&mut [0])? != 0 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "decoded data exceeds the declared size",
        ));
    }
    Ok(())
}

/// Decompresses a UE3 `FCompressedChunkHeader` block stream (`tag`, `block_size`,
/// summed sizes, `(compressed, uncompressed)` size pairs per block, then the
/// compressed sub-blocks back to back) in the caller's byte order. Falls back
/// to a raw single-stream decompress if `tag != PACKAGE_FILE_TAG`.
pub fn decompress_ue3_chunk(
    data: &[u8],
    expected: usize,
    codec: CompressionCodec,
    endianness: Endianness,
) -> Result<Vec<u8>> {
    let mut r = BinaryReader::with_endianness(data, endianness);
    let tag = r.read_u32()?;
    if tag != PACKAGE_FILE_TAG {
        return decompress(codec, data, expected);
    }
    let block_size_raw = r.read_u32()?;
    // Early UE3 (Xbox 360 v373..=374) writes `PACKAGE_FILE_TAG` a
    // second time instead of an explicit chunk size; the default is 128 KiB.
    let block_size_i32 = if block_size_raw == PACKAGE_FILE_TAG {
        0x20000
    } else {
        block_size_raw as i32
    };
    if block_size_i32 <= 0 || block_size_i32 > (16 << 20) {
        return Err(ParseError::InvalidData {
            offset: r.position(),
            message: format!("implausible UE3 chunk block_size {block_size_i32}"),
        });
    }
    let block_size = block_size_i32 as usize;
    let sum_c = r.read_i32()?;
    let sum_u_i32 = r.read_i32()?;
    if sum_c < 0 || sum_u_i32 < 0 || (sum_u_i32 as usize) > MAX_UE3_CHUNK_UNCOMPRESSED {
        return Err(ParseError::InvalidData {
            offset: r.position(),
            message: format!("implausible UE3 chunk summary sizes ({sum_c} / {sum_u_i32})"),
        });
    }
    let sum_u = sum_u_i32 as usize;
    if sum_u != expected {
        return Err(ParseError::InvalidData {
            offset: r.position() - 4,
            message: format!("UE3 chunk declares {sum_u} bytes, expected {expected}"),
        });
    }
    let blocks = sum_u.div_ceil(block_size).max(1);
    if r.remaining() < blocks.saturating_mul(8) {
        return Err(ParseError::UnexpectedEof {
            offset: r.position(),
            needed: blocks.saturating_mul(8),
            available: r.remaining(),
        });
    }
    let mut sizes = Vec::with_capacity(blocks);
    let mut running_u = 0usize;
    for _ in 0..blocks {
        let c = r.read_i32()?;
        let u = r.read_i32()?;
        if c < 0 || u < 0 || (u as usize) > MAX_UE3_CHUNK_UNCOMPRESSED {
            return Err(ParseError::InvalidData {
                offset: r.position(),
                message: format!("implausible UE3 sub-block size ({c} / {u})"),
            });
        }
        running_u = running_u
            .checked_add(u as usize)
            .filter(|&tot| tot <= sum_u)
            .ok_or(ParseError::InvalidData {
                offset: r.position(),
                message: format!("UE3 sub-block uncompressed sizes exceed summary {sum_u}"),
            })?;
        sizes.push((c as usize, u as usize));
    }
    let mut out = Vec::with_capacity(sum_u.min(16 << 20));
    for (c, u) in sizes {
        let payload = r.read_bytes(c)?;
        out.extend(decompress(codec, payload, u)?);
    }
    if out.len() != sum_u {
        return Err(ParseError::InvalidData {
            offset: r.position(),
            message: format!("UE3 chunk decoded {} bytes, expected {sum_u}", out.len()),
        });
    }
    Ok(out)
}

/// Decompresses one block of data using the codec selected by UE3
/// `ECompressionFlags` bits. `expected_size` is the known decompressed
/// size (from the package's compressed-chunk table).
pub fn decompress(codec: CompressionCodec, data: &[u8], expected_size: usize) -> Result<Vec<u8>> {
    match codec {
        CompressionCodec::None => Ok(data[..expected_size.min(data.len())].to_vec()),
        CompressionCodec::Zlib => zlib::decompress(data, expected_size),
        CompressionCodec::Lzo => lzo::decompress(data, expected_size),
        CompressionCodec::Lzx => lzx::decompress(data, expected_size, lzx::default_window_size()),
    }
}

pub fn decompress_flags(flags: u32, data: &[u8], expected_size: usize) -> Result<Vec<u8>> {
    let codec = CompressionCodec::from_flags(flags);
    if codec == CompressionCodec::None && flags != 0 {
        return Err(ParseError::UnsupportedCompression {
            codec: "unknown (non-zero flags, no recognized codec bit)",
        });
    }
    decompress(codec, data, expected_size)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn none_codec_truncates_to_expected_size() {
        let data = b"hello world".to_vec();
        let out = decompress(CompressionCodec::None, &data, 5).unwrap();
        assert_eq!(out, b"hello");
    }

    #[test]
    fn tagged_chunk_checks_outer_size_before_reading_blocks() {
        let header = [PACKAGE_FILE_TAG, 65536, 4, 4]
            .map(u32::to_le_bytes)
            .concat();
        let result = decompress_ue3_chunk(&header, 2, CompressionCodec::Zlib, Endianness::Little);
        assert!(matches!(result, Err(ParseError::InvalidData { .. })));
    }

    #[test]
    fn inline_bulk_rejects_mismatched_chunk_size() {
        use crate::assets::ue3::texture::read_bulk_payload;
        let packed = uz2::compress(b"abcd");
        let size = (packed.len() - 8) as u32;
        let mut bulk = [
            2,
            2,
            24 + size,
            0,
            PACKAGE_FILE_TAG,
            65536,
            size,
            4,
            size,
            4,
        ]
        .map(u32::to_le_bytes)
        .concat();
        bulk.extend_from_slice(&packed[8..]);
        assert!(read_bulk_payload(&mut BinaryReader::new(&bulk)).is_err());
        bulk[4..8].copy_from_slice(&4u32.to_le_bytes());
        assert_eq!(
            read_bulk_payload(&mut BinaryReader::new(&bulk))
                .unwrap()
                .unwrap(),
            b"abcd"
        );
    }

    #[test]
    fn ue3_chunk_header_accepts_tag_as_default_block_size() {
        for endianness in [Endianness::Big, Endianness::Little] {
            let write_u32 = |buf: &mut Vec<u8>, v: u32| match endianness {
                Endianness::Big => buf.extend_from_slice(&v.to_be_bytes()),
                Endianness::Little => buf.extend_from_slice(&v.to_le_bytes()),
            };
            let payload = vec![0xABu8; 64];
            let mut stream = Vec::new();
            write_u32(&mut stream, PACKAGE_FILE_TAG);
            write_u32(&mut stream, PACKAGE_FILE_TAG); // legacy default 0x20000 block size
            write_u32(&mut stream, payload.len() as u32);
            write_u32(&mut stream, payload.len() as u32);
            write_u32(&mut stream, payload.len() as u32);
            write_u32(&mut stream, payload.len() as u32);
            stream.extend_from_slice(&payload);

            let out =
                decompress_ue3_chunk(&stream, payload.len(), CompressionCodec::None, endianness)
                    .unwrap();
            assert_eq!(out, payload);
        }
    }
}
