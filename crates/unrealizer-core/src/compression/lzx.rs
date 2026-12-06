// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
use super::lzxd::{Lzxd, WindowSize, MAX_CHUNK_SIZE};

use crate::error::{ParseError, Result};

/// Decompresses UE3 `COMPRESS_LZX` data (used by Xbox 360 cooked builds)
/// using the Microsoft LZXD algorithm.
///
/// Xbox 360 `XMemCompress` frames each compressed sub-chunk with a big-endian
/// header: normally a 2-byte `u16` compressed length assuming an uncompressed
/// size of `min(remaining, 32 KB)`, or a 5-byte header starting with `0xFF`
/// followed by big-endian `u16` uncompressed and `u16` compressed lengths.
pub fn decompress(data: &[u8], expected_size: usize, window_size: WindowSize) -> Result<Vec<u8>> {
    match decompress_stream(data, expected_size, window_size, false) {
        Ok(out) => Ok(out),
        Err(first_err) => {
            decompress_stream(data, expected_size, window_size, true).or(Err(first_err))
        }
    }
}

fn decompress_stream(
    data: &[u8],
    expected_size: usize,
    window_size: WindowSize,
    pad_odd_uncompressed: bool,
) -> Result<Vec<u8>> {
    let mut lzxd = if pad_odd_uncompressed {
        Lzxd::new(window_size)
    } else {
        Lzxd::new_xbox360(window_size)
    };
    let mut out = Vec::with_capacity(expected_size.min(64 << 20));
    let mut pos = 0usize;

    while out.len() < expected_size {
        if pos + 2 > data.len() {
            return Err(ParseError::DecompressionFailed {
                offset: pos as u64,
                message: "lzx: truncated chunk-size prefix".into(),
            });
        }
        let remaining = expected_size - out.len();
        let (chunk_comp, chunk_uncomp) = if data[pos] == 0xFF {
            if pos + 5 > data.len() {
                return Err(ParseError::DecompressionFailed {
                    offset: pos as u64,
                    message: "lzx: truncated extended chunk header".into(),
                });
            }
            let uncomp = u16::from_be_bytes([data[pos + 1], data[pos + 2]]) as usize;
            let comp = u16::from_be_bytes([data[pos + 3], data[pos + 4]]) as usize;
            pos += 5;
            if uncomp == 0 || uncomp > MAX_CHUNK_SIZE {
                return Err(ParseError::DecompressionFailed {
                    offset: pos as u64,
                    message: format!("lzx: implausible extended uncompressed size {uncomp}"),
                });
            }
            (comp, uncomp)
        } else {
            let comp = u16::from_be_bytes([data[pos], data[pos + 1]]) as usize;
            pos += 2;
            (comp, remaining.min(MAX_CHUNK_SIZE))
        };
        if chunk_comp == 0 {
            return Err(ParseError::DecompressionFailed {
                offset: pos as u64,
                message: format!(
                    "lzx: unexpected zero-length chunk at {}/{} bytes",
                    out.len(),
                    expected_size
                ),
            });
        }
        if pos + chunk_comp > data.len() {
            return Err(ParseError::DecompressionFailed {
                offset: pos as u64,
                message: "lzx: chunk length exceeds remaining input".into(),
            });
        }
        let chunk = &data[pos..pos + chunk_comp];
        pos += chunk_comp;

        let output_len = chunk_uncomp.min(remaining).min(MAX_CHUNK_SIZE);
        let decoded = lzxd.decompress_next(chunk, output_len).map_err(|e| {
            ParseError::DecompressionFailed {
                offset: pos as u64,
                message: format!("lzx: {e}"),
            }
        })?;
        out.extend_from_slice(decoded);
    }

    out.truncate(expected_size);
    Ok(out)
}

pub fn default_window_size() -> WindowSize {
    WindowSize::KB128
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncated_prefix_errors_without_panic() {
        let data = [0x01u8];
        assert!(decompress(&data, 100, default_window_size()).is_err());
    }

    #[test]
    fn truncated_extended_header_errors_without_panic() {
        let data = [0xFFu8, 0x80, 0x00, 0x00];
        assert!(decompress(&data, 100, default_window_size()).is_err());
    }

    #[test]
    fn chunk_length_past_end_errors_without_panic() {
        let data = [0x0F, 0xFF]; // claims 4095 bytes with none following
        assert!(decompress(&data, 100, default_window_size()).is_err());
    }

    #[test]
    fn odd_uncompressed_block_decodes_with_and_without_xbox360_no_pad() {
        // First chunk: e8=0, kind=Uncompressed(3), size=3, R=(1,1,1), payload="abc" (no pad!).
        // Second block in same chunk: kind=Uncompressed(3), size=3, R=(1,1,1), payload="def".
        let mut unpadded = vec![
            0x00, 0x30, 0x30, 0x00, 1, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, b'a', b'b', b'c', 0x00,
            0x60, 0x60, 0x00, 1, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, b'd', b'e', b'f',
        ];
        let mut framed_unpadded = (unpadded.len() as u16).to_be_bytes().to_vec();
        framed_unpadded.append(&mut unpadded);
        assert_eq!(
            decompress(&framed_unpadded, 6, default_window_size()).unwrap(),
            b"abcdef"
        );

        // Same stream with CAB-style 1-byte pad after odd uncompressed block also succeeds via fallback.
        let mut padded = vec![
            0x00, 0x30, 0x30, 0x00, 1, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, b'a', b'b', b'c', 0x00,
            0x00, 0x60, 0x60, 0x00, 1, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, b'd', b'e', b'f', 0x00,
        ];
        let mut framed_padded = (padded.len() as u16).to_be_bytes().to_vec();
        framed_padded.append(&mut padded);
        assert_eq!(
            decompress(&framed_padded, 6, default_window_size()).unwrap(),
            b"abcdef"
        );
    }
}
