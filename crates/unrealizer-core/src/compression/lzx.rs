use lzxd::{Lzxd, WindowSize, MAX_CHUNK_SIZE};

use crate::error::{ParseError, Result};

/// Decompresses UE3 `COMPRESS_LZX` data (used by Xbox 360 cooked builds)
/// using the Microsoft LZXD algorithm.
///
/// LZXD decodes in fixed 32 KB (uncompressed) chunks with decoder state
/// (window contents, Huffman trees, repeat-offset cache) carried across
/// chunks, each sub-chunk's compressed bytes prefixed by a little-endian
/// `u16` length — the framing documented for the CAB/XNB family this crate
/// targets. UE3's own Xbox 360 chunk framing has not been verified against
/// real console-cooked packages (none are available in `test-assets/`), so
/// this assumes that same framing; it's the best-effort documented in the
/// `header.rs` module doc comment, flagged as a follow-up once real
/// Xbox 360 UE3 samples are available. The window size likewise defaults to
/// 128 KB, a commonly-cited UE3 value rather than one read from the file
/// (UE3's compressed-chunk table doesn't carry it).
pub fn decompress(data: &[u8], expected_size: usize, window_size: WindowSize) -> Result<Vec<u8>> {
    let mut lzxd = Lzxd::new(window_size);
    let mut out = Vec::with_capacity(expected_size.min(64 << 20));
    let mut pos = 0usize;

    while out.len() < expected_size {
        if pos + 2 > data.len() {
            return Err(ParseError::DecompressionFailed {
                offset: pos as u64,
                message: "lzx: truncated chunk-size prefix".into(),
            });
        }
        let chunk_len = u16::from_le_bytes([data[pos], data[pos + 1]]) as usize;
        pos += 2;
        if pos + chunk_len > data.len() {
            return Err(ParseError::DecompressionFailed {
                offset: pos as u64,
                message: "lzx: chunk length exceeds remaining input".into(),
            });
        }
        let chunk = &data[pos..pos + chunk_len];
        pos += chunk_len;

        let remaining = expected_size - out.len();
        let output_len = remaining.min(MAX_CHUNK_SIZE);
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
    fn chunk_length_past_end_errors_without_panic() {
        let data = [0xFFu8, 0xFF]; // claims a 65535-byte chunk with no data
        assert!(decompress(&data, 100, default_window_size()).is_err());
    }
}
