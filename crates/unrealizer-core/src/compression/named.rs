// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! UE4/UE5 archive codecs, selected by the method name a `.pak` footer or a
//! `.utoc` header lists ("Zlib", "Gzip", "Oodle", "Zstd", "LZ4").
//!
//! Every codec is pure Rust: `flate2` (zlib/gzip), `oozextract` (Oodle
//! Kraken/Mermaid/Selkie/Leviathan, so no `oo2core` DLL is needed),
//! `ruzstd` and `lz4_flex`.

use crate::error::{ParseError, Result};
use std::io::Read;

/// Decompresses one archive block to exactly `out_len` bytes.
pub fn decompress_named(method: &str, data: &[u8], out_len: usize) -> Result<Vec<u8>> {
    const MAX_DECOMPRESSED_BLOCK: usize = 64 * 1024 * 1024;
    let fail = |message: String| ParseError::DecompressionFailed { offset: 0, message };
    if out_len > MAX_DECOMPRESSED_BLOCK {
        return Err(fail(format!(
            "decompressed block size {out_len} exceeds limit ({MAX_DECOMPRESSED_BLOCK})"
        )));
    }
    let mut out = vec![0u8; out_len];
    let read_stream = |decoder: &mut dyn Read, out: &mut [u8]| {
        decoder
            .read_exact(out)
            .and_then(|_| super::check_eof(decoder))
            .map_err(|e| fail(format!("{method}: {e}")))
    };
    match method.to_ascii_lowercase().as_str() {
        "" | "none" => {
            let bytes = data.get(..out_len).ok_or_else(|| {
                fail(format!(
                    "stored block has {} of {out_len} bytes",
                    data.len()
                ))
            })?;
            out.copy_from_slice(bytes);
        }
        "zlib" => read_stream(&mut flate2::read::ZlibDecoder::new(data), &mut out)?,
        "gzip" => read_stream(&mut flate2::read::GzDecoder::new(data), &mut out)?,
        "oodle" => {
            let n = oozextract::Extractor::new()
                .read_from_slice(data, &mut out)
                .map_err(|e| fail(format!("oodle: {e}")))?;
            if n != out_len {
                return Err(fail(format!("oodle: produced {n} of {out_len} bytes")));
            }
        }
        "zstd" => {
            let mut d = ruzstd::decoding::StreamingDecoder::new(data)
                .map_err(|e| fail(format!("zstd: {e}")))?;
            read_stream(&mut d, &mut out)?;
        }
        "lz4" => {
            let n = lz4_flex::block::decompress_into(data, &mut out)
                .map_err(|e| fail(format!("lz4: {e}")))?;
            if n != out_len {
                return Err(fail(format!("lz4: produced {n} of {out_len} bytes")));
            }
        }
        other => {
            return Err(ParseError::Unsupported(format!(
                "compression method `{other}`"
            )))
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn streaming_codecs_require_exact_output_and_valid_trailers() {
        let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        gzip.write_all(b"abc").unwrap();
        let mut gzip = gzip.finish().unwrap();
        let zlib = crate::compression::uz2::compress(b"abc");
        let zstd = b"\x28\xb5\x2f\xfd\x20\x03\x19\0\0abc"; // one raw block
        for (method, data) in [
            ("Zlib", &zlib[8..]),
            ("Gzip", &gzip[..]),
            ("Zstd", &zstd[..]),
        ] {
            assert_eq!(decompress_named(method, data, 3).unwrap(), b"abc");
            assert!(decompress_named(method, data, 2).is_err(), "{method}");
            assert!(decompress_named(method, data, 4).is_err(), "{method}");
        }
        let crc = gzip.len() - 8;
        gzip[crc] ^= 1;
        assert!(decompress_named("Gzip", &gzip, 3).is_err());
    }

    #[test]
    fn stored_blocks_allow_padding_but_not_missing_bytes() {
        for method in ["", "None"] {
            assert!(decompress_named(method, b"ab", 3).is_err());
            assert_eq!(decompress_named(method, b"abc", 3).unwrap(), b"abc");
            assert_eq!(decompress_named(method, b"abc\0", 3).unwrap(), b"abc");
        }
    }

    #[test]
    fn zlib_round_trip() {
        let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        e.write_all(b"unrealizer unrealizer unrealizer").unwrap();
        let packed = e.finish().unwrap();
        assert_eq!(
            decompress_named("Zlib", &packed, 32).unwrap(),
            b"unrealizer unrealizer unrealizer"
        );
    }

    #[test]
    fn lz4_round_trip() {
        let packed = lz4_flex::block::compress(b"abcabcabcabcabc");
        assert_eq!(
            decompress_named("LZ4", &packed, 15).unwrap(),
            b"abcabcabcabcabc"
        );
    }

    #[test]
    fn unknown_method_is_an_error() {
        assert!(decompress_named("Bink", b"x", 1).is_err());
    }

    #[test]
    fn rejects_oversized_decompression_output() {
        assert!(decompress_named("Zlib", b"", 128 * 1024 * 1024).is_err());
    }
}
