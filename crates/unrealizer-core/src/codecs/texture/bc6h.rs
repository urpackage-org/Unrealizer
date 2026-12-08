// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Unrealizer contributors
//! Pure-Rust D3D11/Khronos BPTC BC6H (UF16/SF16) texture block decoder.
//!
//! Replaces `texture2ddecoder::decode_bc6` because `texture2ddecoder 0.1.2`
//! panics on valid Mode 15 blocks (`(1u16 << 16)` shift overflow) and on
//! corrupt reserved 5-bit modes (`unquantize` / `sign_extend` underflow).

use crate::error::{ParseError, Result};

/// Per-mode metadata from the D3D11 BC6H format specification.
#[derive(Clone, Copy)]
struct ModeInfo {
    transformed: bool,
    partitioned: bool,
    endpoint_bits: usize,
    delta_bits: [usize; 3],
}

const INVALID_MODE: ModeInfo = ModeInfo {
    transformed: false,
    partitioned: false,
    endpoint_bits: 0,
    delta_bits: [0, 0, 0],
};

const fn mode(transformed: bool, partitioned: bool, ep: usize, d: [usize; 3]) -> ModeInfo {
    ModeInfo {
        transformed,
        partitioned,
        endpoint_bits: ep,
        delta_bits: d,
    }
}

/// Mode table indexed by the 5-bit (or 2-bit for modes 0..=1) mode field.
const MODE_INFO: [ModeInfo; 32] = [
    mode(true, true, 10, [5, 5, 5]),      // 00 (2-bit)
    mode(true, true, 7, [6, 6, 6]),       // 01 (2-bit)
    mode(true, true, 11, [5, 4, 4]),      // 00010 (2)
    mode(false, false, 10, [10, 10, 10]), // 00011 (3)
    INVALID_MODE,                         // 4
    INVALID_MODE,                         // 5
    mode(true, true, 11, [4, 5, 4]),      // 00110 (6)
    mode(true, false, 11, [9, 9, 9]),     // 00111 (7)
    INVALID_MODE,                         // 8
    INVALID_MODE,                         // 9
    mode(true, true, 11, [4, 4, 5]),      // 01010 (10)
    mode(true, false, 12, [8, 8, 8]),     // 01011 (11)
    INVALID_MODE,                         // 12
    INVALID_MODE,                         // 13
    mode(true, true, 9, [5, 5, 5]),       // 01110 (14)
    mode(true, false, 16, [4, 4, 4]),     // 01111 (15)
    INVALID_MODE,                         // 16
    INVALID_MODE,                         // 17
    mode(true, true, 8, [6, 5, 5]),       // 10010 (18)
    INVALID_MODE,                         // 19
    INVALID_MODE,                         // 20
    INVALID_MODE,                         // 21
    mode(true, true, 8, [5, 6, 5]),       // 10110 (22)
    INVALID_MODE,                         // 23
    INVALID_MODE,                         // 24
    INVALID_MODE,                         // 25
    mode(true, true, 8, [5, 5, 6]),       // 11010 (26)
    INVALID_MODE,                         // 27
    INVALID_MODE,                         // 28
    INVALID_MODE,                         // 29
    mode(false, true, 6, [6, 6, 6]),      // 11110 (30)
    INVALID_MODE,                         // 31
];

/// Two-subset anchor index for the second subset (64 partitions; subset 0 anchor is always 0).
#[rustfmt::skip]
const PARTITION_ANCHOR_2: [usize; 64] = [
    15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15,
    15,  2,  8,  2,  2,  8,  8, 15,  2,  8,  2,  2,  8,  8,  2,  2,
    15, 15,  6,  8,  2,  8, 15, 15,  2,  8,  2,  2,  2, 15, 15,  6,
     6,  2,  6,  8, 15, 15,  2,  2, 15, 15, 15, 15, 15,  2,  2, 15,
];

/// Two-subset 16-bit partition masks (bit `idx` selects subset 0 or 1).
#[rustfmt::skip]
const PARTITION_MASK_2: [u16; 64] = [
    0xcccc, 0x8888, 0xeeee, 0xecc8, 0xc880, 0xfeec, 0xfec8, 0xec80,
    0xc800, 0xffec, 0xfe80, 0xe800, 0xffe8, 0xff00, 0xfff0, 0xf000,
    0xf710, 0x008e, 0x7100, 0x08ce, 0x008c, 0x7310, 0x3100, 0x8cce,
    0x088c, 0x3110, 0x6666, 0x366c, 0x17e8, 0x0ff0, 0x718e, 0x399c,
    0xaaaa, 0xf0f0, 0x5a5a, 0x33cc, 0x3c3c, 0x55aa, 0x9696, 0xa55a,
    0x73ce, 0x13c8, 0x324c, 0x3bdc, 0x6996, 0xc33c, 0x9966, 0x0660,
    0x0272, 0x04e4, 0x4e40, 0x2720, 0xc936, 0x936c, 0x39c6, 0x639c,
    0x9336, 0x9cc6, 0x817e, 0xe718, 0xccf0, 0x0fcc, 0x7744, 0xee22,
];

/// Interpolation weights for 3-bit and 4-bit palette indices.
const FACTORS_3BIT: [u32; 8] = [0, 9, 18, 27, 37, 46, 55, 64];
const FACTORS_4BIT: [u32; 16] = [0, 4, 9, 13, 17, 21, 26, 30, 34, 38, 43, 47, 51, 55, 60, 64];

const R: usize = 0;
const G: usize = 1;
const B: usize = 2;

struct BlockBits {
    bits: u128,
    pos: usize,
}

impl BlockBits {
    fn new(block: [u8; 16]) -> Self {
        Self {
            bits: u128::from_le_bytes(block),
            pos: 0,
        }
    }

    #[inline]
    fn read(&mut self, count: usize) -> u16 {
        if count == 0 || self.pos >= 128 {
            return 0;
        }
        let n = count.min(16);
        let mask = (1u128 << n) - 1;
        let val = ((self.bits >> self.pos) & mask) as u16;
        self.pos += n;
        val
    }
}

/// Sign-extends an `n`-bit two's complement value (`1 <= n <= 16`) into `u16`.
#[inline]
fn sign_extend(value: u16, num_bits: usize) -> u16 {
    debug_assert!((1..=16).contains(&num_bits));
    let mask = 1u16 << (num_bits - 1);
    (value ^ mask).wrapping_sub(mask)
}

#[inline]
fn unquantize(value: u16, signed: bool, endpoint_bits: usize) -> i32 {
    if signed {
        let v = (value as i16) as i32;
        if endpoint_bits >= 16 {
            return v;
        }
        let neg = v < 0;
        let abs_v = v.unsigned_abs() as i32;
        let max_mag = (1i32 << (endpoint_bits - 1)) - 1;
        let unq = if abs_v == 0 {
            0
        } else if abs_v >= max_mag {
            0x7FFF
        } else {
            ((abs_v << 15) + 0x4000) >> (endpoint_bits - 1)
        };
        if neg {
            -unq
        } else {
            unq
        }
    } else {
        let v = value as i32;
        if endpoint_bits >= 15 {
            return v;
        }
        let max_val = (1i32 << endpoint_bits) - 1;
        if v == 0 {
            0
        } else if v >= max_val {
            0xFFFF
        } else {
            ((v << 15) + 0x4000) >> (endpoint_bits - 1)
        }
    }
}

#[inline]
fn finish_unquantize(value: i32, signed: bool) -> u16 {
    if signed {
        if value < 0 {
            let scaled = (((-value) as u32 * 31) >> 5).min(0x7BFF) as u16;
            scaled | 0x8000
        } else {
            (((value as u32) * 31) >> 5).min(0x7BFF) as u16
        }
    } else {
        (((value.max(0) as u32) * 31) >> 6).min(0x7BFF) as u16
    }
}

#[inline]
fn f16_bits_to_f32(bits: u16) -> f32 {
    let sign = ((bits as u32) & 0x8000) << 16;
    let exp = ((bits >> 10) & 0x1F) as u32;
    let mant = (bits & 0x03FF) as u32;

    let out_bits = if exp == 0 {
        if mant == 0 {
            sign
        } else {
            let shift = mant.leading_zeros() - 21;
            let norm_mant = (mant << shift) & 0x03FF;
            let norm_exp = 113 - shift;
            sign | (norm_exp << 23) | (norm_mant << 13)
        }
    } else if exp == 31 {
        sign | 0x7F80_0000 | (mant << 13)
    } else {
        sign | ((exp + 112) << 23) | (mant << 13)
    };
    f32::from_bits(out_bits)
}

/// Clamps linear half-float sample to `[0.0, 1.0]` and scales to `u8`, matching
/// `texture2ddecoder::decode_bc6`'s existing LDR conversion parity.
#[inline]
fn f16_to_u8(bits: u16) -> u8 {
    let f = f16_bits_to_f32(bits);
    if f.is_finite() {
        (f * 255.0).clamp(0.0, 255.0) as u8
    } else if f.is_infinite() && f.is_sign_positive() {
        255
    } else {
        0
    }
}

/// Reads the per-mode bitfield layout into `ep[channel][0..4]`.
fn unpack_endpoints(mode: u8, b: &mut BlockBits) -> [[u16; 4]; 3] {
    let mut ep = [[0u16; 4]; 3];
    macro_rules! bit {
        ($ch:expr, $slot:expr, $shift:expr) => {
            ep[$ch][$slot] |= b.read(1) << $shift;
        };
    }

    match mode {
        0 => {
            bit!(G, 2, 4);
            bit!(B, 2, 4);
            bit!(B, 3, 4);
            ep[R][0] |= b.read(10);
            ep[G][0] |= b.read(10);
            ep[B][0] |= b.read(10);
            ep[R][1] |= b.read(5);
            bit!(G, 3, 4);
            ep[G][2] |= b.read(4);
            ep[G][1] |= b.read(5);
            bit!(B, 3, 0);
            ep[G][3] |= b.read(4);
            ep[B][1] |= b.read(5);
            bit!(B, 3, 1);
            ep[B][2] |= b.read(4);
            ep[R][2] |= b.read(5);
            bit!(B, 3, 2);
            ep[R][3] |= b.read(5);
            bit!(B, 3, 3);
        }
        1 => {
            bit!(G, 2, 5);
            bit!(G, 3, 4);
            bit!(G, 3, 5);
            ep[R][0] |= b.read(7);
            bit!(B, 3, 0);
            bit!(B, 3, 1);
            bit!(B, 2, 4);
            ep[G][0] |= b.read(7);
            bit!(B, 2, 5);
            bit!(B, 3, 2);
            bit!(G, 2, 4);
            ep[B][0] |= b.read(7);
            bit!(B, 3, 3);
            bit!(B, 3, 5);
            bit!(B, 3, 4);
            ep[R][1] |= b.read(6);
            ep[G][2] |= b.read(4);
            ep[G][1] |= b.read(6);
            ep[G][3] |= b.read(4);
            ep[B][1] |= b.read(6);
            ep[B][2] |= b.read(4);
            ep[R][2] |= b.read(6);
            ep[R][3] |= b.read(6);
        }
        2 => {
            ep[R][0] |= b.read(10);
            ep[G][0] |= b.read(10);
            ep[B][0] |= b.read(10);
            ep[R][1] |= b.read(5);
            bit!(R, 0, 10);
            ep[G][2] |= b.read(4);
            ep[G][1] |= b.read(4);
            bit!(G, 0, 10);
            bit!(B, 3, 0);
            ep[G][3] |= b.read(4);
            ep[B][1] |= b.read(4);
            bit!(B, 0, 10);
            bit!(B, 3, 1);
            ep[B][2] |= b.read(4);
            ep[R][2] |= b.read(5);
            bit!(B, 3, 2);
            ep[R][3] |= b.read(5);
            bit!(B, 3, 3);
        }
        3 => {
            for ch in &mut ep {
                ch[0] |= b.read(10);
            }
            for ch in &mut ep {
                ch[1] |= b.read(10);
            }
        }
        6 => {
            ep[R][0] |= b.read(10);
            ep[G][0] |= b.read(10);
            ep[B][0] |= b.read(10);
            ep[R][1] |= b.read(4);
            bit!(R, 0, 10);
            bit!(G, 3, 4);
            ep[G][2] |= b.read(4);
            ep[G][1] |= b.read(5);
            bit!(G, 0, 10);
            ep[G][3] |= b.read(4);
            ep[B][1] |= b.read(4);
            bit!(B, 0, 10);
            bit!(B, 3, 1);
            ep[B][2] |= b.read(4);
            ep[R][2] |= b.read(4);
            bit!(B, 3, 0);
            bit!(B, 3, 2);
            ep[R][3] |= b.read(4);
            bit!(G, 2, 4);
            bit!(B, 3, 3);
        }
        7 => {
            for ch in &mut ep {
                ch[0] |= b.read(10);
            }
            for ch in &mut ep {
                ch[1] |= b.read(9);
                ch[0] |= b.read(1) << 10;
            }
        }
        10 => {
            ep[R][0] |= b.read(10);
            ep[G][0] |= b.read(10);
            ep[B][0] |= b.read(10);
            ep[R][1] |= b.read(4);
            bit!(R, 0, 10);
            bit!(B, 2, 4);
            ep[G][2] |= b.read(4);
            ep[G][1] |= b.read(4);
            bit!(G, 0, 10);
            bit!(B, 3, 0);
            ep[G][3] |= b.read(4);
            ep[B][1] |= b.read(5);
            bit!(B, 0, 10);
            ep[B][2] |= b.read(4);
            ep[R][2] |= b.read(4);
            bit!(B, 3, 1);
            bit!(B, 3, 2);
            ep[R][3] |= b.read(4);
            bit!(B, 3, 4);
            bit!(B, 3, 3);
        }
        11 => {
            for ch in &mut ep {
                ch[0] |= b.read(10);
            }
            for ch in &mut ep {
                ch[1] |= b.read(8);
                ch[0] |= b.read(1) << 11;
                ch[0] |= b.read(1) << 10;
            }
        }
        14 => {
            ep[R][0] |= b.read(9);
            bit!(B, 2, 4);
            ep[G][0] |= b.read(9);
            bit!(G, 2, 4);
            ep[B][0] |= b.read(9);
            bit!(B, 3, 4);
            ep[R][1] |= b.read(5);
            bit!(G, 3, 4);
            ep[G][2] |= b.read(4);
            ep[G][1] |= b.read(5);
            bit!(B, 3, 0);
            ep[G][3] |= b.read(4);
            ep[B][1] |= b.read(5);
            bit!(B, 3, 1);
            ep[B][2] |= b.read(4);
            ep[R][2] |= b.read(5);
            bit!(B, 3, 2);
            ep[R][3] |= b.read(5);
            bit!(B, 3, 3);
        }
        15 => {
            for ch in &mut ep {
                ch[0] |= b.read(10);
            }
            for ch in &mut ep {
                ch[1] |= b.read(4);
                for shift in (10..=15).rev() {
                    ch[0] |= b.read(1) << shift;
                }
            }
        }
        18 => {
            ep[R][0] |= b.read(8);
            bit!(G, 3, 4);
            bit!(B, 2, 4);
            ep[G][0] |= b.read(8);
            bit!(B, 3, 2);
            bit!(G, 2, 4);
            ep[B][0] |= b.read(8);
            bit!(B, 3, 3);
            bit!(B, 3, 4);
            ep[R][1] |= b.read(6);
            ep[G][2] |= b.read(4);
            ep[G][1] |= b.read(5);
            bit!(B, 3, 0);
            ep[G][3] |= b.read(4);
            ep[B][1] |= b.read(5);
            bit!(B, 3, 1);
            ep[B][2] |= b.read(4);
            ep[R][2] |= b.read(6);
            ep[R][3] |= b.read(6);
        }
        22 => {
            ep[R][0] |= b.read(8);
            bit!(B, 3, 0);
            bit!(B, 2, 4);
            ep[G][0] |= b.read(8);
            bit!(G, 2, 5);
            bit!(G, 2, 4);
            ep[B][0] |= b.read(8);
            bit!(G, 3, 5);
            bit!(B, 3, 4);
            ep[R][1] |= b.read(5);
            bit!(G, 3, 4);
            ep[G][2] |= b.read(4);
            ep[G][1] |= b.read(6);
            ep[G][3] |= b.read(4);
            ep[B][1] |= b.read(5);
            bit!(B, 3, 1);
            ep[B][2] |= b.read(4);
            ep[R][2] |= b.read(5);
            bit!(B, 3, 2);
            ep[R][3] |= b.read(5);
            bit!(B, 3, 3);
        }
        26 => {
            ep[R][0] |= b.read(8);
            bit!(B, 3, 1);
            bit!(B, 2, 4);
            ep[G][0] |= b.read(8);
            bit!(B, 2, 5);
            bit!(G, 2, 4);
            ep[B][0] |= b.read(8);
            bit!(B, 3, 5);
            bit!(B, 3, 4);
            ep[R][1] |= b.read(5);
            bit!(G, 3, 4);
            ep[G][2] |= b.read(4);
            ep[G][1] |= b.read(5);
            bit!(B, 3, 0);
            ep[G][3] |= b.read(4);
            ep[B][1] |= b.read(6);
            ep[B][2] |= b.read(4);
            ep[R][2] |= b.read(5);
            bit!(B, 3, 2);
            ep[R][3] |= b.read(5);
            bit!(B, 3, 3);
        }
        30 => {
            ep[R][0] |= b.read(6);
            bit!(G, 3, 4);
            bit!(B, 3, 0);
            bit!(B, 3, 1);
            bit!(B, 2, 4);
            ep[G][0] |= b.read(6);
            bit!(G, 2, 5);
            bit!(B, 2, 5);
            bit!(B, 3, 2);
            bit!(G, 2, 4);
            ep[B][0] |= b.read(6);
            bit!(G, 3, 5);
            bit!(B, 3, 3);
            bit!(B, 3, 5);
            bit!(B, 3, 4);
            ep[R][1] |= b.read(6);
            ep[G][2] |= b.read(4);
            ep[G][1] |= b.read(6);
            ep[G][3] |= b.read(4);
            ep[B][1] |= b.read(6);
            ep[B][2] |= b.read(4);
            ep[R][2] |= b.read(6);
            ep[R][3] |= b.read(6);
        }
        _ => {}
    }
    ep
}

/// Decodes one 16-byte BC6H block into 16 RGBA8 pixels (`[u8; 4]`).
/// Reserved 5-bit modes yield opaque black `[0, 0, 0, 255]` per the D3D11 BPTC spec.
fn decode_block(block: [u8; 16], signed: bool) -> [[u8; 4]; 16] {
    let mut b = BlockBits::new(block);
    let mut mode_idx = b.read(2) as u8;
    if (mode_idx & 2) != 0 {
        mode_idx |= (b.read(3) as u8) << 2;
    }

    let mi = MODE_INFO[mode_idx as usize];
    if mi.endpoint_bits == 0 {
        return [[0, 0, 0, 255]; 16];
    }

    let mut ep = unpack_endpoints(mode_idx, &mut b);
    let ep_mask = ((1u32 << mi.endpoint_bits) - 1) as u16;
    let num_subsets = if mi.partitioned { 2 } else { 1 };

    if signed {
        for ch_ep in &mut ep {
            ch_ep[0] = sign_extend(ch_ep[0], mi.endpoint_bits);
        }
    }
    for slot in 1..(num_subsets * 2) {
        for (ch, ch_ep) in ep.iter_mut().enumerate() {
            if signed || mi.transformed {
                ch_ep[slot] = sign_extend(ch_ep[slot], mi.delta_bits[ch]);
            }
            if mi.transformed {
                ch_ep[slot] = ch_ep[slot].wrapping_add(ch_ep[0]) & ep_mask;
                if signed {
                    ch_ep[slot] = sign_extend(ch_ep[slot], mi.endpoint_bits);
                }
            }
        }
    }

    let mut ep_unq = [[0i32; 4]; 3];
    for (c, ch_ep) in ep.iter().enumerate() {
        for (slot, &val) in ch_ep.iter().enumerate().take(num_subsets * 2) {
            ep_unq[c][slot] = unquantize(val, signed, mi.endpoint_bits);
        }
    }

    let partition_idx = if mi.partitioned {
        b.read(5) as usize
    } else {
        0
    };
    let index_bits = if mi.partitioned { 3 } else { 4 };
    let factors: &[u32] = if mi.partitioned {
        &FACTORS_3BIT
    } else {
        &FACTORS_4BIT
    };
    let part_mask = PARTITION_MASK_2[partition_idx];
    let second_anchor = PARTITION_ANCHOR_2[partition_idx];

    let mut out = [[0u8; 4]; 16];
    for (idx, px) in out.iter_mut().enumerate() {
        let (subset, anchor) = if mi.partitioned {
            let s = ((part_mask >> idx) & 1) as usize;
            let a = if s != 0 { second_anchor } else { 0 };
            (s, a)
        } else {
            (0, 0)
        };
        let nbits = index_bits - usize::from(idx == anchor);
        let index = b.read(nbits) as usize;
        let fc = factors[index] as i32;
        let fca = 64 - fc;

        let base = subset * 2;
        let ch = |c: usize| -> u8 {
            let interp = (ep_unq[c][base] * fca + ep_unq[c][base + 1] * fc + 32) >> 6;
            f16_to_u8(finish_unquantize(interp, signed))
        };
        *px = [ch(R), ch(G), ch(B), 255];
    }
    out
}

/// Decodes a BC6H-compressed texture payload into tightly-packed RGBA8 pixels.
pub(crate) fn decode(data: &[u8], width: usize, height: usize, signed: bool) -> Result<Vec<u8>> {
    let blocks_x = width.div_ceil(4);
    let blocks_y = height.div_ceil(4);
    let needed = blocks_x
        .checked_mul(blocks_y)
        .and_then(|n| n.checked_mul(16))
        .ok_or_else(|| ParseError::InvalidData {
            offset: 0,
            message: format!("BC6H dimensions overflow {width}x{height}"),
        })?;
    if data.len() < needed {
        return Err(ParseError::UnexpectedEof {
            offset: 0,
            needed,
            available: data.len(),
        });
    }
    let out_len = width
        .checked_mul(height)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| ParseError::InvalidData {
            offset: 0,
            message: format!("texture dimensions overflow {width}x{height}"),
        })?;
    let mut out = vec![0u8; out_len];

    for (block_idx, &block) in data[..needed].as_chunks::<16>().0.iter().enumerate() {
        let bx = block_idx % blocks_x;
        let by = block_idx / blocks_x;
        let pixels = decode_block(block, signed);
        for yy in 0..4 {
            let y = by * 4 + yy;
            if y >= height {
                break;
            }
            for xx in 0..4 {
                let x = bx * 4 + xx;
                if x >= width {
                    break;
                }
                let dst = (y * width + x) * 4;
                out[dst..dst + 4].copy_from_slice(&pixels[yy * 4 + xx]);
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_32_mode_headers_decode_without_panic() {
        for mode in 0u8..32 {
            let mut block = [0xAAu8; 16];
            block[0] = (block[0] & !0x1F) | mode;
            for signed in [false, true] {
                let rgba = decode(&block, 4, 4, signed).unwrap();
                assert_eq!(rgba.len(), 64);
                let is_reserved = (mode & 2) != 0 && MODE_INFO[mode as usize].endpoint_bits == 0;
                if is_reserved {
                    for &px in rgba.as_chunks::<4>().0 {
                        assert_eq!(px, [0, 0, 0, 255]);
                    }
                }
            }
        }
    }

    #[test]
    fn mode_15_16bit_endpoints_decode_bright_pixels_without_overflow() {
        // Mode 15 (0b01111): 16-bit transformed endpoints (0x3C00 -> ~1.0, 0x7BFF -> max half).
        let mut bits: u128 = 15;
        let mut pos = 5u32;
        let mut push = |val: u16, n: u32| {
            bits |= ((val as u128) & ((1u128 << n) - 1)) << pos;
            pos += n;
        };
        // rw, gw, bw low 10 bits for 16-bit 0x7BFF (0x3FF), then zero 4-bit delta + high bits [15..=10].
        for _ in 0..3 {
            push(0x3FF, 10);
        }
        for _ in 0..3 {
            push(0, 4); // delta = 0
                        // 0x7BFF high 6 bits = 0b011110 pushed in bit order [15, 14, 13, 12, 11, 10]
            for shift in (10..=15).rev() {
                push((0x7BFFu16 >> shift) & 1, 1);
            }
        }
        assert_eq!(pos, 65);
        let block = bits.to_le_bytes();
        let rgba = decode(&block, 4, 4, false).unwrap();
        assert_eq!(&rgba[..4], &[255, 255, 255, 255]);
    }

    #[test]
    fn fuzz_crash_reproducer_decodes_safely() {
        let fuzz_payload: [u8; 42] = [
            0x5b, 0x01, 0x00, 0x05, 0x00, 0x00, 0x5d, 0x6f, 0x00, 0x05, 0x00, 0xfd, 0x00, 0x4d,
            0x00, 0x00, 0x6b, 0x00, 0x00, 0x00, 0x08, 0x01, 0x40, 0x00, 0xc9, 0x0a, 0xf9, 0xff,
            0x6a, 0xe9, 0xe1, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xe1,
        ];
        // Reproduces format=Bc6h{signed:false}, block starting at index 6..22 (mode=15).
        let mut block = [0u8; 16];
        block.copy_from_slice(&fuzz_payload[6..22]);
        let rgba = decode(&block, 4, 4, false).unwrap();
        assert_eq!(rgba.len(), 64);
    }

    #[test]
    fn odd_dimensions_and_short_buffer_behave_correctly() {
        let block = [0u8; 16];
        assert_eq!(decode(&block, 3, 2, false).unwrap().len(), 3 * 2 * 4);
        assert!(decode(&[], 0, 0, false).unwrap().is_empty());
        assert!(decode(&block[..15], 4, 4, false).is_err());
    }

    #[test]
    fn partition_tables_match_bptc_anchor_invariants() {
        for p in 0..64 {
            assert_eq!(
                PARTITION_MASK_2[p] & 1,
                0,
                "partition {p} pixel 0 must belong to subset 0"
            );
            assert_eq!(
                (PARTITION_MASK_2[p] >> PARTITION_ANCHOR_2[p]) & 1,
                1,
                "partition {p} second anchor must belong to subset 1"
            );
        }
    }

    #[test]
    fn unsigned_and_signed_mode3_known_answers_and_unquantize_math() {
        // Unsigned 10-bit: midpoint 512 must NOT clamp to 0xFFFF; max 1023 maps to 0xFFFF -> 0x7BFF.
        assert_eq!(unquantize(0, false, 10), 0);
        assert_eq!(unquantize(512, false, 10), 32800);
        assert_eq!(finish_unquantize(32800, false), 0x3E0F);
        assert_eq!(unquantize(1023, false, 10), 0xFFFF);
        assert_eq!(finish_unquantize(0xFFFF, false), 0x7BFF);

        // Signed 10-bit negative two's complement (-5) unquantizes accurately without saturating.
        assert_eq!(unquantize((-5i16) as u16, true, 10), -352);
        assert_eq!(finish_unquantize(-352, true), 0x8155);

        // Mode 3 (5-bit mode 0b00011): unsigned 1-subset 10-bit endpoints.
        // ep0 = (384, 480, 1023), ep1 = (384, 512, 1023); index = 0 for all pixels.
        let mut bits: u128 = 3;
        let mut pos = 5u32;
        for v in [384u16, 480, 1023, 384, 512, 1023] {
            bits |= (v as u128) << pos;
            pos += 10;
        }
        assert_eq!(pos, 65);
        let rgba_u = decode(&bits.to_le_bytes(), 4, 4, false).unwrap();
        // R=384 -> ~0.1025 -> 26, G=480 -> ~0.7729 -> 197 (not 255!), B=1023 -> 255.
        assert_eq!(&rgba_u[..4], &[26, 197, 255, 255]);

        // Signed Mode 3: ep0 = (-5, -5, 480), ep1 = (480, 300, 480).
        // Pixel 0 uses index 0 (ep0), pixel 1 uses index 8 (fc=33 midpoint).
        let mut sbits: u128 = 3;
        let mut spos = 5u32;
        for v in [0x3FBu16, 0x3FB, 480, 480, 300, 480] {
            sbits |= ((v as u128) & 0x3FF) << spos;
            spos += 10;
        }
        // Pixel 0 = 3-bit index 0 (already 0); pixel 1 (bits 68..72) = 4-bit index 7 (fc=30, fca=34).
        sbits |= 7u128 << (spos + 3);
        let rgba_s = decode(&sbits.to_le_bytes(), 4, 4, true).unwrap();
        assert_eq!(&rgba_s[..4], &[0, 0, 255, 255]);
        assert_eq!(&rgba_s[4..8], &[93, 2, 255, 255]);
    }

    #[test]
    fn unsigned_mode0_partitioned_block_separates_both_subsets() {
        // Mode 0 (2-bit mode 0b00), partition 0 (left two cols = subset 0, right two = subset 1):
        // Set base rw=gw=bw = 480 and delta ry=gy=by = +15 so subset 0=(480,480,480) -> 197,
        // while subset 1=(495,495,495) > 197.
        let mut bits: u128 = 0; // mode 0
        bits |= 480u128 << 5; // rw[9:0] = 480
        bits |= 480u128 << 15; // gw[9:0] = 480
        bits |= 480u128 << 25; // bw[9:0] = 480
        bits |= 15u128 << 41; // gy[3:0] = +15 -> G2 = 495
        bits |= 15u128 << 61; // by[3:0] = +15 -> B2 = 495
        bits |= 15u128 << 65; // ry[4:0] = +15 -> R2 = 495
                              // All 32 partition indices + weights = 0 -> pixels in subset 0 get ep[0]=480, subset 1 get ep[2]=495.
        let rgba = decode(&bits.to_le_bytes(), 4, 4, false).unwrap();
        // Pixel 0 (subset 0) != Pixel 2 (subset 1) under partition 0.
        assert_eq!(rgba[0], 197);
        assert!(
            rgba[2 * 4] > rgba[0],
            "subset 1 red {} should exceed subset 0 red {}",
            rgba[2 * 4],
            rgba[0]
        );
    }
}
