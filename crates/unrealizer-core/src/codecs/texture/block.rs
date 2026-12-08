// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Block-compressed codec dispatch. Decode wraps `super::bc6h` (pure-Rust
//! BC6H), `texture2ddecoder` (BC7, ETC1/2, EAC, ASTC, PVRTC — decode-only), and
//! `texpresso` (BC1-5, decode and encode). Both are real, independently-maintained crates
//! rather than hand-rolled decoders, since these formats (particularly
//! ASTC and PVRTC) are intricate enough that a hand-rolled implementation
//! without real test vectors would be a substantial correctness risk.
//!
//! Every function here validates buffer sizes against `width`/`height`
//! before indexing into third-party decoder internals, since `texpresso`'s
//! `decompress`/`compress` slice math isn't itself bounds-checked against
//! malformed input — the validation here is what keeps a corrupt package's
//! declared dimensions from turning into a panic instead of a `ParseError`.

use texpresso::Format as TexpressoFormat;

use crate::error::{ParseError, Result};

use super::format::TextureFormat;

/// Upper bound on texture dimensions accepted anywhere in this module,
/// guarding against a corrupt/hostile width or height causing an
/// out-of-memory allocation or a `usize` overflow computing buffer sizes.
/// Far beyond anything a real GPU texture (even 8K cubemaps) would use.
const MAX_DIMENSION: u32 = 16384;

fn check_dimensions(width: u32, height: u32) -> Result<()> {
    if width == 0 || height == 0 || width > MAX_DIMENSION || height > MAX_DIMENSION {
        return Err(ParseError::InvalidData {
            offset: 0,
            message: format!("implausible texture dimensions {width}x{height}"),
        });
    }
    Ok(())
}

/// Unpacks `texture2ddecoder`'s `u32` pixels (byte order `[B,G,R,A]`, per
/// its `color()` helper) into a flat RGBA8 buffer.
fn unpack_bgra_u32(pixels: &[u32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(pixels.len() * 4);
    for &p in pixels {
        let [b, g, r, a] = p.to_le_bytes();
        out.extend_from_slice(&[r, g, b, a]);
    }
    out
}

fn texture2ddecoder_err(e: &'static str) -> ParseError {
    ParseError::DecompressionFailed {
        offset: 0,
        message: e.to_string(),
    }
}

fn decode_t2d<F>(w: usize, h: usize, needed: usize, data: &[u8], decoder: F) -> Result<Vec<u8>>
where
    F: FnOnce(&[u8], usize, usize, &mut [u32]) -> std::result::Result<(), &'static str>,
{
    if data.len() < needed {
        return Err(ParseError::UnexpectedEof {
            offset: 0,
            needed,
            available: data.len(),
        });
    }
    let pixels = w.checked_mul(h).ok_or(ParseError::InvalidData {
        offset: 0,
        message: format!("texture dimensions overflow {w}x{h}"),
    })?;
    let mut px = vec![0u32; pixels];
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        decoder(data, w, h, &mut px)
    })) {
        Ok(res) => res.map_err(texture2ddecoder_err)?,
        Err(_) => {
            return Err(ParseError::DecompressionFailed {
                offset: 0,
                message: "texture2ddecoder panicked on corrupt block data".into(),
            });
        }
    }
    Ok(unpack_bgra_u32(&px))
}

pub fn decode(format: TextureFormat, data: &[u8], width: u32, height: u32) -> Result<Vec<u8>> {
    check_dimensions(width, height)?;
    let (w, h) = (width as usize, height as usize);

    match format {
        TextureFormat::Dxt1 => decode_texpresso(TexpressoFormat::Bc1, data, w, h),
        TextureFormat::Dxt3 => decode_texpresso(TexpressoFormat::Bc2, data, w, h),
        TextureFormat::Dxt5 => decode_texpresso(TexpressoFormat::Bc3, data, w, h),
        TextureFormat::Bc4 => decode_texpresso(TexpressoFormat::Bc4, data, w, h),
        TextureFormat::Bc5 => decode_texpresso(TexpressoFormat::Bc5, data, w, h),

        TextureFormat::Bc6h { signed } => super::bc6h::decode(data, w, h, signed),
        TextureFormat::Bc7 => {
            let needed = w.div_ceil(4) * h.div_ceil(4) * 16;
            decode_t2d(w, h, needed, data, texture2ddecoder::decode_bc7)
        }
        TextureFormat::Etc1 => {
            let needed = w.div_ceil(4) * h.div_ceil(4) * 8;
            decode_t2d(w, h, needed, data, texture2ddecoder::decode_etc1)
        }
        TextureFormat::Etc2Rgb => {
            let needed = w.div_ceil(4) * h.div_ceil(4) * 8;
            decode_t2d(w, h, needed, data, texture2ddecoder::decode_etc2_rgb)
        }
        TextureFormat::Etc2Rgba1 => {
            let needed = w.div_ceil(4) * h.div_ceil(4) * 8;
            decode_t2d(w, h, needed, data, texture2ddecoder::decode_etc2_rgba1)
        }
        TextureFormat::Etc2Rgba8 => {
            let needed = w.div_ceil(4) * h.div_ceil(4) * 16;
            decode_t2d(w, h, needed, data, texture2ddecoder::decode_etc2_rgba8)
        }
        TextureFormat::Astc {
            block_width,
            block_height,
        } => {
            if !(4..=12).contains(&block_width) || !(4..=12).contains(&block_height) {
                return Err(ParseError::InvalidData {
                    offset: 0,
                    message: format!("invalid ASTC block size {block_width}x{block_height}"),
                });
            }
            let (bw, bh) = (block_width as usize, block_height as usize);
            let needed = w.div_ceil(bw) * h.div_ceil(bh) * 16;
            if data.len() < needed {
                return Err(ParseError::UnexpectedEof {
                    offset: 0,
                    needed,
                    available: data.len(),
                });
            }
            validate_astc_blocks(&data[..needed], bw, bh)?;
            decode_t2d(w, h, needed, data, |d, w, h, px| {
                texture2ddecoder::decode_astc(d, w, h, bw, bh, px)
            })
        }
        TextureFormat::Pvrtc2Bpp => {
            let needed = (w * h).div_ceil(4).max(8);
            decode_t2d(w, h, needed, data, |d, w, h, px| {
                texture2ddecoder::decode_pvrtc(d, w, h, px, true)
            })
        }
        TextureFormat::Pvrtc4Bpp => {
            let needed = (w * h).div_ceil(2).max(8);
            decode_t2d(w, h, needed, data, |d, w, h, px| {
                texture2ddecoder::decode_pvrtc(d, w, h, px, false)
            })
        }

        TextureFormat::P8
        | TextureFormat::G8
        | TextureFormat::Rgb8
        | TextureFormat::Rgba8
        | TextureFormat::Bgra8
        | TextureFormat::V8U8
        | TextureFormat::FloatRgba => Err(ParseError::UnsupportedCompression {
            codec: "not a block format; use codecs::texture::decode instead",
        }),
    }
}

fn decode_texpresso(
    format: TexpressoFormat,
    data: &[u8],
    width: usize,
    height: usize,
) -> Result<Vec<u8>> {
    let needed = format.compressed_size(width, height);
    if data.len() < needed {
        return Err(ParseError::UnexpectedEof {
            offset: 0,
            needed,
            available: data.len(),
        });
    }
    let mut out = vec![0u8; width * height * 4];
    format.decompress(data, width, height, &mut out);
    Ok(out)
}

/// Validates ASTC 16-byte block headers per the Khronos ASTC spec (§C.2.24)
/// before calling `texture2ddecoder::decode_astc`, which otherwise panics on
/// illegal weight-grid sizes or >96 weight bits (`120 - weight_bits` underflow).
fn validate_astc_blocks(data: &[u8], bw: usize, bh: usize) -> Result<()> {
    const WEIGHT_PREC_A: [usize; 16] = [0, 0, 0, 3, 0, 5, 3, 0, 0, 0, 5, 3, 0, 5, 3, 0];
    const WEIGHT_PREC_B: [usize; 16] = [0, 0, 1, 0, 2, 0, 1, 3, 0, 0, 1, 2, 4, 2, 3, 5];
    const CEM_A: [usize; 19] = [0, 3, 5, 0, 3, 5, 0, 3, 5, 0, 3, 5, 0, 3, 5, 0, 3, 0, 0];
    const CEM_B: [usize; 19] = [8, 6, 5, 7, 5, 4, 6, 4, 3, 5, 3, 2, 4, 2, 1, 3, 1, 2, 1];

    let invalid = |msg: &str| ParseError::DecompressionFailed {
        offset: 0,
        message: format!("invalid ASTC block: {msg}"),
    };

    for buf in data.as_chunks::<16>().0 {
        // Void-extent block (HDR or LDR). Reject HDR void-extent blocks with
        // NaN/Inf half-float color channels (illegal per ASTC §C.2.23), which
        // otherwise trigger an `i32::MIN - 1` subtraction overflow in
        // `texture2ddecoder`'s `floor()` helper.
        if buf[0] == 0xFC && (buf[1] & 1) == 1 {
            if (buf[1] & 2) != 0 {
                for ch in buf[8..16].as_chunks::<2>().0 {
                    let h = u16::from_le_bytes(*ch);
                    if (h & 0x7C00) == 0x7C00 {
                        return Err(invalid("void-extent HDR color contains Inf/NaN"));
                    }
                }
            }
            continue;
        }
        // Reserved/error block (handled directly by `decode_astc_block`).
        if ((buf[0] & 0xC3) == 0xC0 && (buf[1] & 1) == 1) || (buf[0] & 0x0F) == 0 {
            continue;
        }

        let low16 = u16::from_le_bytes([buf[0], buf[1]]);
        let dual_plane = (buf[1] & 4) != 0;
        let mut weight_range = (((buf[0] >> 4) & 1) | ((buf[1] << 2) & 8)) as usize;
        let (width, height) = if (buf[0] & 3) != 0 {
            weight_range |= ((buf[0] << 1) & 6) as usize;
            match buf[0] & 0x0C {
                0 => (
                    ((low16 >> 7) & 3) as usize + 4,
                    ((buf[0] >> 5) & 3) as usize + 2,
                ),
                4 => (
                    ((low16 >> 7) & 3) as usize + 8,
                    ((buf[0] >> 5) & 3) as usize + 2,
                ),
                8 => (
                    ((buf[0] >> 5) & 3) as usize + 2,
                    ((low16 >> 7) & 3) as usize + 8,
                ),
                12 => {
                    if (buf[1] & 1) != 0 {
                        (
                            ((buf[0] >> 7) & 1) as usize + 2,
                            ((buf[0] >> 5) & 3) as usize + 2,
                        )
                    } else {
                        (
                            ((buf[0] >> 5) & 3) as usize + 2,
                            ((buf[0] >> 7) & 1) as usize + 6,
                        )
                    }
                }
                _ => return Err(invalid("bad block mode")),
            }
        } else {
            weight_range |= ((buf[0] >> 1) & 6) as usize;
            match low16 & 0x180 {
                0 => (12, ((buf[0] >> 5) & 3) as usize + 2),
                0x80 => (((buf[0] >> 5) & 3) as usize + 2, 12),
                0x100 => {
                    weight_range &= 7;
                    (
                        ((buf[0] >> 5) & 3) as usize + 6,
                        ((buf[1] >> 1) & 3) as usize + 6,
                    )
                }
                _ => {
                    if (buf[0] & 0x20) != 0 {
                        (10, 6)
                    } else {
                        (6, 10)
                    }
                }
            }
        };

        // Mode 0x100 clears dual_plane inside `decode_block_params`.
        let effective_dual_plane = dual_plane && ((buf[0] & 3) != 0 || (low16 & 0x180) != 0x100);
        if width == 0 || height == 0 || width > bw || height > bh {
            return Err(invalid("weight grid exceeds block dimensions"));
        }
        if WEIGHT_PREC_A[weight_range] == 0 && WEIGHT_PREC_B[weight_range] == 0 {
            return Err(invalid("reserved weight range"));
        }

        let part_num = ((buf[1] >> 3) & 3) as usize + 1;
        if part_num == 4 && effective_dual_plane {
            return Err(invalid("4 partitions with dual-plane weights"));
        }

        let mut weight_num = width * height;
        if effective_dual_plane {
            weight_num *= 2;
        }
        if weight_num == 0 || weight_num > 64 {
            return Err(invalid("weight count out of range"));
        }

        let weight_bits = match WEIGHT_PREC_A[weight_range] {
            3 => weight_num * WEIGHT_PREC_B[weight_range] + (weight_num * 8).div_ceil(5),
            5 => weight_num * WEIGHT_PREC_B[weight_range] + (weight_num * 7).div_ceil(3),
            _ => weight_num * WEIGHT_PREC_B[weight_range],
        };
        if !(24..=96).contains(&weight_bits) {
            return Err(invalid("weight bit count out of [24, 96]"));
        }

        let read_bits = |bit_off: usize| -> usize {
            let byte = bit_off / 8;
            let shift = bit_off % 8;
            let raw = u16::from_le_bytes([buf[byte], buf.get(byte + 1).copied().unwrap_or(0)]);
            ((raw >> shift) & 3) as usize
        };

        let mut cem = [0usize; 4];
        let mut config_bits;
        let mut cem_base = 0usize;
        if part_num == 1 {
            let p1 = u16::from_le_bytes([buf[1], buf[2]]);
            cem[0] = ((p1 >> 5) & 0x0F) as usize;
            config_bits = 17;
        } else {
            let p2 = u16::from_le_bytes([buf[2], buf[3]]);
            cem_base = ((p2 >> 7) & 3) as usize;
            if cem_base == 0 {
                let c = ((buf[3] >> 1) & 0x0F) as usize;
                cem[..part_num].fill(c);
                config_bits = 29;
            } else {
                for (i, c) in cem.iter_mut().enumerate().take(part_num) {
                    *c = ((((buf[3] >> (i + 1)) & 1) as usize) + cem_base - 1) << 2;
                }
                match part_num {
                    2 => {
                        cem[0] |= ((buf[3] >> 3) & 3) as usize;
                        cem[1] |= read_bits(126 - weight_bits);
                    }
                    3 => {
                        cem[0] |= ((buf[3] >> 4) & 1) as usize;
                        cem[0] |= read_bits(122 - weight_bits) & 2;
                        cem[1] |= read_bits(124 - weight_bits);
                        cem[2] |= read_bits(126 - weight_bits);
                    }
                    4 => {
                        for (i, c) in cem.iter_mut().enumerate() {
                            *c |= read_bits(120 + i * 2 - weight_bits);
                        }
                    }
                    _ => unreachable!(),
                }
                config_bits = 25 + part_num * 3;
            }
        }
        if effective_dual_plane {
            config_bits += 2;
            let plane_off = if cem_base != 0 {
                130 - weight_bits - part_num * 3
            } else {
                126 - weight_bits
            };
            let _ = read_bits(plane_off);
        }

        let Some(remain_bits) = 128usize.checked_sub(config_bits + weight_bits) else {
            return Err(invalid("configuration exceeds 128 bits"));
        };
        let endpoint_value_num: usize = cem[..part_num].iter().map(|&c| ((c >> 1) & 6) + 2).sum();
        if endpoint_value_num > 18 {
            return Err(invalid("too many color endpoint values"));
        }
        let has_cem_range = (0..CEM_A.len()).any(|i| {
            let bits = match CEM_A[i] {
                3 => endpoint_value_num * CEM_B[i] + (endpoint_value_num * 8).div_ceil(5),
                5 => endpoint_value_num * CEM_B[i] + (endpoint_value_num * 7).div_ceil(3),
                _ => endpoint_value_num * CEM_B[i],
            };
            bits <= remain_bits
        });
        if !has_cem_range {
            return Err(invalid("insufficient bits for color endpoints"));
        }
    }
    Ok(())
}

/// Encodes RGBA8 pixels to a block-compressed format. Only BC1-5 (DXT1/3/5,
/// BC4/5) are supported — BC6H/BC7 and the mobile formats (ETC/ASTC/PVRTC)
/// have no pure-Rust encoder available and are intentionally out of scope
/// here (see the module doc comment on `mod.rs`).
pub fn encode(format: TextureFormat, rgba8: &[u8], width: u32, height: u32) -> Result<Vec<u8>> {
    check_dimensions(width, height)?;
    let (w, h) = (width as usize, height as usize);
    let expected = w * h * 4;
    if rgba8.len() != expected {
        return Err(ParseError::InvalidData {
            offset: 0,
            message: format!(
                "expected {expected} RGBA8 bytes for {w}x{h}, got {}",
                rgba8.len()
            ),
        });
    }

    let tex_format = match format {
        TextureFormat::Dxt1 => TexpressoFormat::Bc1,
        TextureFormat::Dxt3 => TexpressoFormat::Bc2,
        TextureFormat::Dxt5 => TexpressoFormat::Bc3,
        TextureFormat::Bc4 => TexpressoFormat::Bc4,
        TextureFormat::Bc5 => TexpressoFormat::Bc5,
        other => {
            return Err(ParseError::UnsupportedCompression {
                codec: match other {
                    TextureFormat::Bc6h { .. } => "BC6H encode",
                    TextureFormat::Bc7 => "BC7 encode",
                    TextureFormat::Etc1
                    | TextureFormat::Etc2Rgb
                    | TextureFormat::Etc2Rgba1
                    | TextureFormat::Etc2Rgba8 => "ETC encode",
                    TextureFormat::Astc { .. } => "ASTC encode",
                    TextureFormat::Pvrtc2Bpp | TextureFormat::Pvrtc4Bpp => "PVRTC encode",
                    _ => "encode",
                },
            })
        }
    };

    let mut out = vec![0u8; tex_format.compressed_size(w, h)];
    tex_format.compress(rgba8, w, h, texpresso::Params::default(), &mut out);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid_rgba(width: u32, height: u32, color: [u8; 4]) -> Vec<u8> {
        let mut v = Vec::with_capacity(width as usize * height as usize * 4);
        for _ in 0..(width * height) {
            v.extend_from_slice(&color);
        }
        v
    }

    #[test]
    fn dxt1_round_trips_a_solid_color_block() {
        let rgba = solid_rgba(4, 4, [200, 100, 50, 255]);
        let encoded = encode(TextureFormat::Dxt1, &rgba, 4, 4).unwrap();
        let decoded = decode(TextureFormat::Dxt1, &encoded, 4, 4).unwrap();
        // BC1 is lossy even on solid colors due to 5/6/5 quantization, but
        // should be very close.
        for &chunk in decoded.as_chunks::<4>().0 {
            assert!((chunk[0] as i32 - 200).abs() <= 8);
            assert!((chunk[1] as i32 - 100).abs() <= 4);
            assert!((chunk[2] as i32 - 50).abs() <= 8);
            assert_eq!(chunk[3], 255);
        }
    }

    #[test]
    fn dxt5_preserves_alpha_gradient_reasonably() {
        let mut rgba = Vec::new();
        for a in [
            0u8, 64, 128, 192, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255,
        ] {
            rgba.extend_from_slice(&[255, 255, 255, a]);
        }
        let encoded = encode(TextureFormat::Dxt5, &rgba, 4, 4).unwrap();
        let decoded = decode(TextureFormat::Dxt5, &encoded, 4, 4).unwrap();
        assert!((decoded[3] as i32).abs() <= 16);
        assert!((decoded[4 * 4 + 3] as i32 - 255).abs() <= 8);
    }

    #[test]
    fn truncated_compressed_data_errors_without_panic() {
        let short = [0u8; 2];
        assert!(decode(TextureFormat::Dxt1, &short, 64, 64).is_err());
    }

    #[test]
    fn implausible_dimensions_are_rejected() {
        assert!(decode(TextureFormat::Dxt1, &[0u8; 8], 0, 4).is_err());
        assert!(decode(TextureFormat::Dxt1, &[0u8; 8], 1_000_000, 4).is_err());
    }

    #[test]
    fn unsupported_encode_target_reports_clear_error() {
        let rgba = solid_rgba(4, 4, [1, 2, 3, 4]);
        assert!(encode(TextureFormat::Bc7, &rgba, 4, 4).is_err());
    }

    #[test]
    fn truncated_texture2ddecoder_and_zero_astc_block_fail_fast_without_oom() {
        assert!(decode(TextureFormat::Bc7, &[0u8; 4], 16384, 16384).is_err());
        assert!(decode(
            TextureFormat::Astc {
                block_width: 0,
                block_height: 4,
            },
            &[0u8; 16],
            4,
            4,
        )
        .is_err());
        // Third-party decoder panics on corrupt blocks must convert to Err, not unwind.
        assert!(decode_t2d(4, 4, 0, &[0u8; 4], |_, _, _, _| panic!("corrupt block")).is_err());

        // Illegal ASTC block discovered by fuzz_texture (3x5 weight grid exceeds 4x4 block)
        // must be rejected before calling `texture2ddecoder`.
        let astc_crash: [u8; 16] = [
            0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x16, 0x16,
            0x16, 0x00,
        ];
        assert!(decode(
            TextureFormat::Astc {
                block_width: 4,
                block_height: 4,
            },
            &astc_crash,
            4,
            4,
        )
        .is_err());
    }

    #[test]
    fn astc_void_extent_hdr_rejects_inf_nan_and_allows_finite() {
        // Void-extent HDR block discovered by fuzz_texture containing 0xFC00 (-inf),
        // which triggers i32::MIN - 1 overflow inside texture2ddecoder's floor().
        let inf_block: [u8; 16] = [
            0xFC, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00, 0x00, 0x00, 0xFC, 0xFF, 0xFF,
            0xFF, 0x02,
        ];
        assert!(matches!(
            decode(
                TextureFormat::Astc {
                    block_width: 4,
                    block_height: 4,
                },
                &inf_block,
                4,
                4,
            ),
            Err(ParseError::DecompressionFailed { .. })
        ));

        // Finite HDR void-extent block (0x3C00 = 1.0 in all channels) decodes cleanly.
        let valid_block: [u8; 16] = [
            0xFC, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00, 0x3C, 0x00, 0x3C, 0x00, 0x3C,
            0x00, 0x3C,
        ];
        let rgba = decode(
            TextureFormat::Astc {
                block_width: 4,
                block_height: 4,
            },
            &valid_block,
            4,
            4,
        )
        .unwrap();
        assert_eq!(rgba.len(), 4 * 4 * 4);
        assert_eq!(&rgba[..4], &[255, 255, 255, 255]);
    }

    #[test]
    fn astc_validates_branches_valid_blocks_and_matches_decoder_without_panics() {
        // Valid LDR void-extent block (magenta-free, solid RGBA (16, 32, 64, 255)) at 4x4 and 8x8.
        let ldr_void: [u8; 16] = [
            0xFC, 0xFD, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 16, 16, 32, 32, 64, 64, 255, 255,
        ];
        for (bw, bh) in [(4u32, 4u32), (8, 8)] {
            let rgba = decode(
                TextureFormat::Astc {
                    block_width: bw,
                    block_height: bh,
                },
                &ldr_void,
                bw,
                bh,
            )
            .unwrap();
            assert_eq!(rgba.len(), (bw * bh * 4) as usize);
            assert_eq!(&rgba[..4], &[16, 32, 64, 255]);
        }

        // Valid non-void-extent LDR 4x4 block (weight grid 4x4, 2-bit weights, 1 partition, CEM 0).
        let mut ldr_normal = [0u8; 16];
        ldr_normal[0] = 0x42;
        assert!(decode(
            TextureFormat::Astc {
                block_width: 4,
                block_height: 4,
            },
            &ldr_normal,
            4,
            4,
        )
        .is_ok());

        // Truncated data returns UnexpectedEof before calling decoder.
        assert!(matches!(
            decode(
                TextureFormat::Astc {
                    block_width: 4,
                    block_height: 4,
                },
                &[0u8; 15],
                4,
                4,
            ),
            Err(ParseError::UnexpectedEof { .. })
        ));

        // Dual-plane with 4 partitions is rejected.
        let mut four_part_dual = [0u8; 16];
        four_part_dual[0] = 0x42;
        four_part_dual[1] = 0b0001_1100;
        assert!(validate_astc_blocks(&four_part_dual, 4, 4).is_err());

        // Weight count > 64 (mode 0x100 with 9x9 weight grid = 81 weights in a 12x12 block) is rejected.
        let mut too_many_weights = [0u8; 16];
        too_many_weights[0] = 0x64;
        too_many_weights[1] = 0x07;
        assert!(validate_astc_blocks(&too_many_weights, 12, 12).is_err());

        // Consistency test: whenever `validate_astc_blocks` accepts a 16-byte block across
        // supported ASTC footprints, `texture2ddecoder::decode_astc` must never panic.
        let mut seed: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut next_u64 = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let sizes = [(4usize, 4usize), (6, 6), (8, 8), (12, 12)];
        let mut px = [0u32; 144];
        for i in 0..10_000usize {
            let mut block = [0u8; 16];
            block[..8].copy_from_slice(&next_u64().to_le_bytes());
            block[8..16].copy_from_slice(&next_u64().to_le_bytes());
            let (bw, bh) = sizes[i % sizes.len()];
            if validate_astc_blocks(&block, bw, bh).is_ok() {
                let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    texture2ddecoder::decode_astc(&block, bw, bh, bw, bh, &mut px)
                }));
                assert!(
                    res.is_ok(),
                    "validated ASTC block panicked in decode_astc for {bw}x{bh}: {block:02x?}"
                );
            }
        }
    }
}
