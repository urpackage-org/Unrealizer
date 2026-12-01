//! UE3 chunk decompression: zlib, LZO1X, and LZX (`ECompressionFlags`).
//!
//! Zlib and LZO1X are implemented against well-tested crates (`flate2`,
//! `lzo`) and are high-confidence. LZX support (`lzx.rs`) layers UE3's
//! chunk framing on top of the `lzxd` crate's Microsoft LZXD decoder; that
//! framing is a documented best-effort assumption, not yet validated
//! against real Xbox 360 UE3 packages — see `lzx.rs`.

mod flags;
mod lzo;
mod lzx;
pub mod named;
pub mod uz2;
mod zlib;

pub use flags::CompressionCodec;
pub use named::decompress_named;

use crate::error::{ParseError, Result};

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
}
