// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Audio codecs: RIFF WAVE parsing/writing, Ogg Vorbis / UE MS-ADPCM / IMA-ADPCM
//! decoding, UEOPUS/UE4OPUS → Ogg Opus framing, and `ffmpeg` delegation for
//! Bink Audio / Opus.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::error::{ParseError, Result};
use crate::ir::sound::{AudioFormat, IrSound};

/// The `fmt ` and `data` chunks of a RIFF WAVE file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WavInfo {
    /// `WAVE_FORMAT_*` tag (1 = PCM).
    pub format_tag: u16,
    pub channels: u16,
    pub sample_rate: u32,
    pub bits_per_sample: u16,
    /// Byte range of the sample data inside the file.
    pub data: std::ops::Range<usize>,
}

impl WavInfo {
    pub fn duration_secs(&self) -> f64 {
        let bits = self.data.len().saturating_mul(8);
        let sample_bits = (self.channels as usize)
            .saturating_mul(self.bits_per_sample as usize)
            .max(1);
        (bits / sample_bits) as f64 / self.sample_rate.max(1) as f64
    }
}

fn bad(message: impl Into<String>) -> ParseError {
    ParseError::InvalidData {
        offset: 0,
        message: message.into(),
    }
}

/// Parse a RIFF WAVE header (walking chunks to find `fmt ` and `data`).
pub fn parse_wav(bytes: &[u8]) -> Result<WavInfo> {
    if AudioFormat::detect(bytes) != AudioFormat::Wav {
        return Err(bad("not a RIFF WAVE file"));
    }
    let u16_at = |o: usize| u16::from_le_bytes([bytes[o], bytes[o + 1]]);
    let u32_at = |o: usize| u32::from_le_bytes(bytes[o..o + 4].try_into().unwrap());
    let mut fmt = None;
    let mut pos = 12;
    while pos + 8 <= bytes.len() {
        let id = &bytes[pos..pos + 4];
        let size = u32_at(pos + 4) as usize;
        let body = pos + 8;
        if id == b"fmt " && size >= 16 && body + 16 <= bytes.len() {
            fmt = Some((
                u16_at(body),
                u16_at(body + 2),
                u32_at(body + 4),
                u16_at(body + 14),
            ));
        } else if id == b"data" {
            let (format_tag, channels, sample_rate, bits_per_sample) =
                fmt.ok_or_else(|| bad("WAV data chunk before fmt chunk"))?;
            // Some engine-written WAVs overstate the final chunk; clamp it.
            let end = body.saturating_add(size).min(bytes.len());
            return Ok(WavInfo {
                format_tag,
                channels,
                sample_rate,
                bits_per_sample,
                data: body..end,
            });
        }
        let Some(next) = body.checked_add(size).and_then(|p| p.checked_add(size & 1)) else {
            break;
        };
        pos = next;
    }
    Err(bad("WAV has no data chunk"))
}

/// A canonical 44-byte-header PCM WAV.
pub fn write_pcm_wav(channels: u16, sample_rate: u32, bits: u16, samples: &[u8]) -> Vec<u8> {
    let block_align = channels.saturating_mul(bits / 8);
    let byte_rate = sample_rate.saturating_mul(block_align as u32);
    let riff_len = 36u32
        .saturating_add(samples.len().min(u32::MAX as usize) as u32)
        .saturating_add((samples.len() as u32) & 1);
    let mut out = Vec::with_capacity(44 + samples.len() + 1);
    out.extend(b"RIFF");
    out.extend(riff_len.to_le_bytes());
    out.extend(b"WAVEfmt ");
    out.extend(16u32.to_le_bytes());
    out.extend(1u16.to_le_bytes());
    out.extend(channels.to_le_bytes());
    out.extend(sample_rate.to_le_bytes());
    out.extend(byte_rate.to_le_bytes());
    out.extend(block_align.to_le_bytes());
    out.extend(bits.to_le_bytes());
    out.extend(b"data");
    out.extend((samples.len().min(u32::MAX as usize) as u32).to_le_bytes());
    out.extend_from_slice(samples);
    if samples.len() & 1 == 1 {
        out.push(0);
    }
    out
}

fn append_vorbis_pcm(pcm: &mut Vec<u8>, packet: &[i16], channels: u16) {
    // Vorbis channel index for each WAV speaker, in WAV order.
    let order: &[usize] = match channels {
        3 => &[0, 2, 1],
        5 => &[0, 2, 1, 3, 4],
        6 => &[0, 2, 1, 5, 3, 4],
        7 => &[0, 2, 1, 6, 5, 3, 4],
        8 => &[0, 2, 1, 7, 5, 6, 3, 4],
        _ => {
            pcm.extend(packet.iter().flat_map(|s| s.to_le_bytes()));
            return;
        }
    };
    for frame in packet.chunks_exact(order.len()) {
        for &i in order {
            pcm.extend_from_slice(&frame[i].to_le_bytes());
        }
    }
}

/// Decode an Ogg Vorbis stream to a 16-bit PCM WAV.
pub fn ogg_vorbis_to_wav(bytes: &[u8]) -> Result<Vec<u8>> {
    let err = |e: lewton::VorbisError| bad(format!("Ogg Vorbis decode failed: {e}"));
    let mut reader =
        lewton::inside_ogg::OggStreamReader::new(std::io::Cursor::new(bytes)).map_err(err)?;
    let channels = reader.ident_hdr.audio_channels as u16;
    let sample_rate = reader.ident_hdr.audio_sample_rate;
    let mut pcm = Vec::new();
    let mut paged = false;
    loop {
        let previous = reader.get_last_absgp();
        let Some(packet) = reader.read_dec_packet_itl().map_err(err)? else {
            break;
        };
        paged |= previous.is_some();
        if reader.ident_hdr.audio_channels as u16 != channels
            || reader.ident_hdr.audio_sample_rate != sample_rate
        {
            return Err(ParseError::Unsupported(
                "chained Vorbis streams change channel count or sample rate".into(),
            ));
        }
        append_vorbis_pcm(&mut pcm, &packet, channels);
    }
    // Lewton trims the last packet only when it has a previous audio page.
    if let Some(frames) = reader.get_last_absgp().filter(|_| !paged) {
        if let Ok(len) = usize::try_from(frames.saturating_mul(u64::from(channels) * 2)) {
            pcm.truncate(len);
        }
    }
    Ok(write_pcm_wav(channels, sample_rate, 16, &pcm))
}

const WAVE_FORMAT_PCM: u16 = 1;
const WAVE_FORMAT_MS_ADPCM: u16 = 0x0002;
const WAVE_FORMAT_IMA_ADPCM: u16 = 0x0011;
const WAVE_FORMAT_AICA_ADPCM: u16 = 0x0020;
const WAVE_FORMAT_OODLE_WAVE: u16 = 0xFFFF;

const MS_ADAPTATION_TABLE: [i32; 16] = [
    230, 230, 230, 230, 307, 409, 512, 614, 768, 614, 512, 409, 307, 230, 230, 230,
];
const UE_ADPCM_COEF1: [i32; 7] = [256, 512, 0, 192, 240, 460, 392];
const UE_ADPCM_COEF2: [i32; 7] = [0, -256, 0, 64, 0, -208, -232];
const MAX_DECODED_PCM_BYTES: usize = 256 << 20;

/// Returns `true` if `bytes` is a RIFF WAVE carrying proprietary Oodle Wave (`0xFFFF`).
pub fn is_oodle_wave_wav(bytes: &[u8]) -> bool {
    parse_wav(bytes).is_ok_and(|i| i.format_tag == WAVE_FORMAT_OODLE_WAVE)
}

/// Returns `true` if `bytes` is a RIFF WAVE carrying Yamaha AICA ADPCM (`0x0020`).
pub fn is_aica_wav(bytes: &[u8]) -> bool {
    parse_wav(bytes).is_ok_and(|i| i.format_tag == WAVE_FORMAT_AICA_ADPCM)
}

struct ExtendedWav<'a> {
    info: WavInfo,
    block_align: u16,
    fmt_bytes: &'a [u8],
    fact_frames: Option<usize>,
}

fn parse_wav_extended(bytes: &[u8]) -> Result<ExtendedWav<'_>> {
    if AudioFormat::detect(bytes) != AudioFormat::Wav {
        return Err(bad("not a RIFF WAVE file"));
    }
    let u16_at = |o: usize| u16::from_le_bytes([bytes[o], bytes[o + 1]]);
    let u32_at = |o: usize| u32::from_le_bytes(bytes[o..o + 4].try_into().unwrap());
    let mut fmt = None;
    let mut data = None;
    let mut fact_frames = None;
    let mut pos = 12;
    while pos + 8 <= bytes.len() {
        let id = &bytes[pos..pos + 4];
        let size = u32_at(pos + 4) as usize;
        let body = pos + 8;
        if id == b"fact" && size >= 4 && body + 4 <= bytes.len() {
            fact_frames = Some(u32_at(body) as usize);
        } else if id == b"fmt " && data.is_none() && size >= 16 && body + 16 <= bytes.len() {
            let fmt_end = body.saturating_add(size).min(bytes.len());
            fmt = Some((
                u16_at(body),
                u16_at(body + 2),
                u32_at(body + 4),
                u16_at(body + 12),
                u16_at(body + 14),
                &bytes[body..fmt_end],
            ));
        } else if id == b"data" && data.is_none() {
            let end = body.saturating_add(size).min(bytes.len());
            data = Some(body..end);
        }
        if data.is_some() && fact_frames.is_some() {
            break;
        }
        let Some(next) = body.checked_add(size).and_then(|p| p.checked_add(size & 1)) else {
            break;
        };
        pos = next;
    }
    let data = data.ok_or_else(|| bad("WAV has no data chunk"))?;
    let (format_tag, channels, sample_rate, block_align, bits_per_sample, fmt_bytes) =
        fmt.ok_or_else(|| bad("WAV data chunk before fmt chunk"))?;
    Ok(ExtendedWav {
        info: WavInfo {
            format_tag,
            channels,
            sample_rate,
            bits_per_sample,
            data,
        },
        block_align,
        fmt_bytes,
        fact_frames,
    })
}

fn trim_adpcm_padding(pcm: &mut Vec<u8>, ch: usize, block_frames: usize, fact: Option<usize>) {
    let frames = pcm.len() / (ch * 2);
    if let Some(n) = fact {
        // A larger mismatch cannot be padding in the last block.
        if n > 0 && n < frames && frames - n < block_frames {
            pcm.truncate(n * ch * 2);
        }
    }
}

#[inline]
fn decode_ms_adpcm_nibble(
    nibble: u8,
    sample1: &mut i32,
    sample2: &mut i32,
    delta: &mut i32,
    coef1: i32,
    coef2: i32,
) -> i16 {
    let signed = if nibble & 8 != 0 {
        (nibble as i32) - 16
    } else {
        nibble as i32
    };
    let pred_base = ((*sample1 as i64) * (coef1 as i64) + (*sample2 as i64) * (coef2 as i64)) / 256;
    let predicted = (pred_base + (signed as i64) * (*delta as i64)).clamp(-32768, 32767) as i32;
    *sample2 = *sample1;
    *sample1 = predicted;
    *delta = (((*delta as i64) * MS_ADAPTATION_TABLE[nibble as usize] as i64) >> 8)
        .clamp(16, i32::MAX as i64) as i32;
    *sample1 as i16
}

fn decode_ms_adpcm_mono_block(
    block: &[u8],
    coef1_tbl: &[i32],
    coef2_tbl: &[i32],
    out: &mut Vec<i16>,
) -> Result<()> {
    if block.len() < 7 {
        return Err(bad("truncated MS-ADPCM block (need at least 7 bytes)"));
    }
    let pred = block[0] as usize;
    if pred >= coef1_tbl.len() {
        return Err(bad(format!(
            "invalid MS-ADPCM predictor index {pred} (num coefs {})",
            coef1_tbl.len()
        )));
    }
    let mut delta = i16::from_le_bytes([block[1], block[2]]) as i32;
    let mut sample1 = i16::from_le_bytes([block[3], block[4]]) as i32;
    let mut sample2 = i16::from_le_bytes([block[5], block[6]]) as i32;
    let coef1 = coef1_tbl[pred];
    let coef2 = coef2_tbl[pred];

    // Standard / UE order: Sample2 first, then Sample1.
    out.push(sample2 as i16);
    out.push(sample1 as i16);
    for &b in &block[7..] {
        out.push(decode_ms_adpcm_nibble(
            (b >> 4) & 0x0F,
            &mut sample1,
            &mut sample2,
            &mut delta,
            coef1,
            coef2,
        ));
        out.push(decode_ms_adpcm_nibble(
            b & 0x0F,
            &mut sample1,
            &mut sample2,
            &mut delta,
            coef1,
            coef2,
        ));
    }
    Ok(())
}

/// Decode raw UE MS-ADPCM blocks (no RIFF header) into a 16-bit PCM WAV.
///
/// `planar == true` expects all blocks for channel 0 followed by channel 1, etc.;
/// `planar == false` expects block-interleaved per-channel blocks
/// (`for block { for ch { block_align } }`).
pub fn decode_raw_ue_adpcm(
    data: &[u8],
    channels: u16,
    sample_rate: u32,
    block_align: usize,
    planar: bool,
) -> Result<Vec<u8>> {
    decode_ue_adpcm_blocks(
        data,
        channels,
        sample_rate,
        block_align,
        planar,
        &UE_ADPCM_COEF1,
        &UE_ADPCM_COEF2,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
fn decode_ue_adpcm_blocks(
    data: &[u8],
    channels: u16,
    sample_rate: u32,
    block_align: usize,
    planar: bool,
    coef1: &[i32],
    coef2: &[i32],
    samples_per_channel_limit: Option<usize>,
) -> Result<Vec<u8>> {
    if channels == 0 || channels > 16 || sample_rate == 0 || block_align < 7 {
        return Err(bad(format!(
            "invalid UE ADPCM parameters (ch={channels}, rate={sample_rate}, block_align={block_align})"
        )));
    }
    let ch = channels as usize;
    let est_samples = (data.len() / 7)
        .saturating_mul(2)
        .saturating_add(data.len() * 2);
    if est_samples.saturating_mul(2) > MAX_DECODED_PCM_BYTES {
        return Err(bad("ADPCM decoded PCM size exceeds limit"));
    }

    let mut per_ch: Vec<Vec<i16>> = vec![Vec::new(); ch];
    if ch == 1 {
        for blk in data.chunks(block_align) {
            if blk.len() >= 7 {
                decode_ms_adpcm_mono_block(blk, coef1, coef2, &mut per_ch[0])?;
            }
        }
    } else if planar {
        let group = block_align * ch;
        let blocks_per_ch = data.len() / group;
        if blocks_per_ch == 0 {
            return Err(bad(
                "UE planar ADPCM data smaller than one block per channel",
            ));
        }
        let ch_bytes = blocks_per_ch * block_align;
        for (c_idx, dst) in per_ch.iter_mut().enumerate() {
            let start = c_idx * ch_bytes;
            for b_idx in 0..blocks_per_ch {
                let off = start + b_idx * block_align;
                decode_ms_adpcm_mono_block(&data[off..off + block_align], coef1, coef2, dst)?;
            }
        }
    } else {
        let group = block_align * ch;
        if data.len() < group {
            return Err(bad(
                "UE interleaved ADPCM data smaller than one block per channel",
            ));
        }
        for grp in data.chunks(group) {
            if grp.len() < group {
                break;
            }
            for (c_idx, dst) in per_ch.iter_mut().enumerate() {
                let off = c_idx * block_align;
                decode_ms_adpcm_mono_block(&grp[off..off + block_align], coef1, coef2, dst)?;
            }
        }
    }

    let mut frames = per_ch.iter().map(Vec::len).min().unwrap_or(0);
    if let Some(limit) = samples_per_channel_limit.filter(|&l| l > 0) {
        frames = frames.min(limit);
    }
    let mut pcm = Vec::with_capacity(frames.saturating_mul(ch).saturating_mul(2));
    for f in 0..frames {
        for ch_samples in &per_ch {
            pcm.extend_from_slice(&ch_samples[f].to_le_bytes());
        }
    }
    Ok(write_pcm_wav(channels, sample_rate, 16, &pcm))
}

fn decode_standard_ms_adpcm_blocks(
    data: &[u8],
    channels: u16,
    sample_rate: u32,
    block_align: usize,
    coef1_tbl: &[i32],
    coef2_tbl: &[i32],
    fact_frames: Option<usize>,
) -> Result<Vec<u8>> {
    let ch = channels as usize;
    if ch == 0 || ch > 16 || sample_rate == 0 || block_align < 7 * ch {
        return Err(bad(format!(
            "invalid MS-ADPCM parameters (ch={channels}, rate={sample_rate}, block_align={block_align})"
        )));
    }
    let header_len = 7 * ch;
    let est_samples = data.len().saturating_mul(2);
    if est_samples.saturating_mul(2) > MAX_DECODED_PCM_BYTES {
        return Err(bad("MS-ADPCM decoded PCM size exceeds limit"));
    }

    let mut pcm = Vec::with_capacity(est_samples.saturating_mul(2));
    for blk in data.chunks(block_align) {
        if blk.len() < header_len {
            break;
        }
        let mut pred = [0usize; 16];
        let mut delta = [0i32; 16];
        let mut s1 = [0i32; 16];
        let mut s2 = [0i32; 16];
        for c in 0..ch {
            let p = blk[c] as usize;
            if p >= coef1_tbl.len() {
                return Err(bad(format!("invalid MS-ADPCM predictor index {p}")));
            }
            pred[c] = p;
        }
        for (c, d) in delta.iter_mut().enumerate().take(ch) {
            let off = ch + c * 2;
            *d = i16::from_le_bytes([blk[off], blk[off + 1]]) as i32;
        }
        for (c, v) in s1.iter_mut().enumerate().take(ch) {
            let off = 3 * ch + c * 2;
            *v = i16::from_le_bytes([blk[off], blk[off + 1]]) as i32;
        }
        for (c, v) in s2.iter_mut().enumerate().take(ch) {
            let off = 5 * ch + c * 2;
            *v = i16::from_le_bytes([blk[off], blk[off + 1]]) as i32;
        }
        for &v in s2.iter().take(ch) {
            pcm.extend_from_slice(&(v as i16).to_le_bytes());
        }
        for &v in s1.iter().take(ch) {
            pcm.extend_from_slice(&(v as i16).to_le_bytes());
        }
        let mut nib_ch = 0usize;
        for &b in &blk[header_len..] {
            for nib in [(b >> 4) & 0x0F, b & 0x0F] {
                let p = pred[nib_ch];
                let out = decode_ms_adpcm_nibble(
                    nib,
                    &mut s1[nib_ch],
                    &mut s2[nib_ch],
                    &mut delta[nib_ch],
                    coef1_tbl[p],
                    coef2_tbl[p],
                );
                pcm.extend_from_slice(&out.to_le_bytes());
                nib_ch += 1;
                if nib_ch == ch {
                    nib_ch = 0;
                }
            }
        }
    }
    let block_frames = 2 + (block_align - header_len) * 2 / ch;
    trim_adpcm_padding(&mut pcm, ch, block_frames, fact_frames);
    Ok(write_pcm_wav(channels, sample_rate, 16, &pcm))
}

/// Decode a RIFF MS-ADPCM (`wFormatTag == 0x0002`) WAV (UE planar, UE block-interleaved,
/// or standard Windows interleaved) to a 16-bit PCM WAV.
pub fn decode_ms_adpcm_wav(bytes: &[u8], planar_hint: Option<bool>) -> Result<Vec<u8>> {
    let ext = parse_wav_extended(bytes)?;
    let info = ext.info;
    if info.format_tag == WAVE_FORMAT_PCM {
        return Ok(bytes.to_vec());
    }
    if info.format_tag != WAVE_FORMAT_MS_ADPCM {
        return Err(bad(format!(
            "unsupported WAV format tag 0x{:04X} (expected MS-ADPCM 0x0002)",
            info.format_tag
        )));
    }
    if info.channels == 0 || info.channels > 16 || info.sample_rate == 0 {
        return Err(bad(format!(
            "invalid MS-ADPCM WAV metadata (ch={}, rate={})",
            info.channels, info.sample_rate
        )));
    }
    let fmt = ext.fmt_bytes;
    let u16_at = |o: usize| u16::from_le_bytes([fmt[o], fmt[o + 1]]);
    let i16_at = |o: usize| i16::from_le_bytes([fmt[o], fmt[o + 1]]);
    let u32_at = |o: usize| u32::from_le_bytes(fmt[o..o + 4].try_into().unwrap());

    let samples_per_block = if fmt.len() >= 20 { u16_at(18) } else { 0 };
    let mut coef1 = UE_ADPCM_COEF1.to_vec();
    let mut coef2 = UE_ADPCM_COEF2.to_vec();
    if fmt.len() >= 22 {
        let num_coef = u16_at(20) as usize;
        if num_coef > 0 && num_coef <= 64 && fmt.len() >= 22 + num_coef * 4 {
            coef1.clear();
            coef2.clear();
            for i in 0..num_coef {
                let off = 22 + i * 4;
                coef1.push(i16_at(off) as i32);
                coef2.push(i16_at(off + 2) as i32);
            }
        }
    }
    let cb_size = if fmt.len() >= 18 { u16_at(16) } else { 0 };
    let samples_per_channel = if cb_size >= 36 && fmt.len() >= 54 {
        Some(u32_at(50) as usize)
    } else {
        None
    };

    let block_align = ext.block_align as usize;
    let ch = info.channels as usize;
    let data = &bytes[info.data];

    let ue_per_ch_samples = block_align.checked_sub(7).map(|n| 2 + n * 2).unwrap_or(0);
    let is_ue_per_ch_block_align = ch == 1
        || (samples_per_block > 0 && samples_per_block as usize == ue_per_ch_samples)
        || (cb_size >= 36 && block_align == 512);

    // Mono blocks have the same layout. Keep Unreal's explicit count when present.
    let standard_mono = ch == 1 && samples_per_channel.is_none() && ext.fact_frames.is_some();
    if is_ue_per_ch_block_align && !standard_mono {
        let planar = planar_hint.unwrap_or(ch > 1);
        decode_ue_adpcm_blocks(
            data,
            info.channels,
            info.sample_rate,
            block_align,
            planar,
            &coef1,
            &coef2,
            samples_per_channel,
        )
    } else {
        decode_standard_ms_adpcm_blocks(
            data,
            info.channels,
            info.sample_rate,
            block_align,
            &coef1,
            &coef2,
            ext.fact_frames,
        )
    }
}

/// Decode a standard MS IMA ADPCM (`wFormatTag == 0x0011`) RIFF WAV to 16-bit PCM WAV.
pub fn decode_ima_adpcm_wav(bytes: &[u8]) -> Result<Vec<u8>> {
    let ext = parse_wav_extended(bytes)?;
    let info = ext.info;
    if info.format_tag == WAVE_FORMAT_PCM {
        return Ok(bytes.to_vec());
    }
    if info.format_tag != WAVE_FORMAT_IMA_ADPCM {
        return Err(bad(format!(
            "unsupported WAV format tag 0x{:04X} (expected IMA ADPCM 0x0011)",
            info.format_tag
        )));
    }
    let ch = info.channels as usize;
    let block_align = ext.block_align as usize;
    if ch == 0 || ch > 16 || info.sample_rate == 0 || block_align < 4 * ch {
        return Err(bad(format!(
            "invalid IMA ADPCM WAV metadata (ch={ch}, rate={}, block_align={block_align})",
            info.sample_rate
        )));
    }
    let mut pcm = decode_ima_blocks(&bytes[info.data], ch, block_align, false)?;
    let block_frames = 1 + (block_align / (4 * ch) - 1) * 8;
    trim_adpcm_padding(&mut pcm, ch, block_frames, ext.fact_frames);
    Ok(write_pcm_wav(info.channels, info.sample_rate, 16, &pcm))
}

/// Decode raw Xbox IMA ADPCM blocks to interleaved 16-bit little-endian PCM.
pub(crate) fn decode_xbox_adpcm(data: &[u8], channels: u16) -> Result<Vec<u8>> {
    let ch = usize::from(channels);
    let block_align = 36 * ch;
    if !(1..=7).contains(&ch) || data.is_empty() || !data.len().is_multiple_of(block_align) {
        return Err(bad("invalid Xbox ADPCM block length or channel count"));
    }
    decode_ima_blocks(data, ch, block_align, true)
}

fn decode_ima_blocks(data: &[u8], ch: usize, block_align: usize, xbox: bool) -> Result<Vec<u8>> {
    const IMA_INDEX_TABLE: [i32; 16] = [-1, -1, -1, -1, 2, 4, 6, 8, -1, -1, -1, -1, 2, 4, 6, 8];
    const IMA_STEP_TABLE: [i32; 89] = [
        7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60,
        66, 73, 80, 88, 97, 107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371,
        408, 449, 494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878,
        2066, 2272, 2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845,
        8630, 9493, 10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086,
        29794, 32767,
    ];
    if data.len().saturating_mul(4) > MAX_DECODED_PCM_BYTES {
        return Err(bad("IMA ADPCM decoded PCM size exceeds limit"));
    }

    let step_ima = |nib: u8, pred: &mut i32, idx: &mut i32| -> i16 {
        let step = IMA_STEP_TABLE[*idx as usize];
        let mut diff = step >> 3;
        if nib & 1 != 0 {
            diff += step >> 2;
        }
        if nib & 2 != 0 {
            diff += step >> 1;
        }
        if nib & 4 != 0 {
            diff += step;
        }
        if nib & 8 != 0 {
            *pred = (*pred - diff).clamp(-32768, 32767);
        } else {
            *pred = (*pred + diff).clamp(-32768, 32767);
        }
        *idx = (*idx + IMA_INDEX_TABLE[(nib & 0x0F) as usize]).clamp(0, 88);
        *pred as i16
    };

    let mut pcm = Vec::with_capacity(data.len().saturating_mul(4));
    for (block_index, blk) in data.chunks(block_align).enumerate() {
        if blk.len() < 4 * ch {
            break;
        }
        let mut pred = [0i32; 16];
        let mut idx = [0i32; 16];
        for c in 0..ch {
            let h = c * 4;
            pred[c] = i16::from_le_bytes([blk[h], blk[h + 1]]) as i32;
            if xbox && blk[h + 2] > 88 {
                return Err(ParseError::InvalidData {
                    offset: (block_index * block_align + h + 2) as u64,
                    message: "invalid Xbox ADPCM step index".into(),
                });
            }
            idx[c] = (blk[h + 2] as i32).clamp(0, 88);
            pcm.extend_from_slice(&(pred[c] as i16).to_le_bytes());
        }
        let mut pos = 4 * ch;
        let word_bytes = 4 * ch;
        while pos + word_bytes <= blk.len() {
            let mut word_samples = [[0i16; 8]; 16];
            for c in 0..ch {
                let w = &blk[pos + c * 4..pos + (c + 1) * 4];
                for (bi, &byte) in w.iter().enumerate() {
                    word_samples[c][bi * 2] = step_ima(byte & 0x0F, &mut pred[c], &mut idx[c]);
                    word_samples[c][bi * 2 + 1] =
                        step_ima((byte >> 4) & 0x0F, &mut pred[c], &mut idx[c]);
                }
            }
            // Xbox uses the header predictor plus 63 nibbles per channel.
            let frames = if xbox && pos + word_bytes == block_align {
                7
            } else {
                8
            };
            for s in 0..frames {
                for ch_s in word_samples.iter().take(ch) {
                    pcm.extend_from_slice(&ch_s[s].to_le_bytes());
                }
            }
            pos += word_bytes;
        }
    }
    Ok(pcm)
}

/// Convert UE5 `UEOPUS\0\0` or UE4 `UE4OPUS\0` raw Opus packet stream into a
/// standard RFC 7845 Ogg Opus container (`OggS` + `OpusHead` + `OpusTags`).
pub fn ue_opus_to_ogg_opus(bytes: &[u8]) -> Result<Vec<u8>> {
    struct ParsedUeOpus<'a> {
        channels: u8,
        sample_rate: u32,
        pre_skip_48k: u16,
        active_samples: u64,
        packets: Vec<&'a [u8]>,
    }

    let parsed = if bytes.starts_with(b"UEOPUS\0\0") {
        if bytes.len() < 42 {
            return Err(bad("truncated UEOPUS header (need 42 bytes)"));
        }
        let _version = bytes[8];
        let channels = bytes[9];
        let sample_rate = u32::from_le_bytes(bytes[10..14].try_into().unwrap());
        let encoded_rate = u32::from_le_bytes(bytes[14..18].try_into().unwrap());
        let active_samples = u64::from_le_bytes(bytes[18..26].try_into().unwrap());
        let num_frames = u32::from_le_bytes(bytes[26..30].try_into().unwrap()) as usize;
        let pre_skip = i32::from_le_bytes(bytes[30..34].try_into().unwrap());
        let beg_silence = i32::from_le_bytes(bytes[34..38].try_into().unwrap());
        if !(1..=8).contains(&channels) || sample_rate == 0 || encoded_rate == 0 {
            return Err(bad(format!(
                "invalid UEOPUS header (ch={channels}, rate={sample_rate}, enc_rate={encoded_rate})"
            )));
        }
        if num_frames > 10_000_000 || (num_frames == 0 && active_samples > 0) {
            return Err(bad(format!("implausible UEOPUS frame count {num_frames}")));
        }
        let mut pos = 42usize;
        let mut packets = Vec::with_capacity(num_frames.min(65_536));
        for _ in 0..num_frames {
            if pos + 2 > bytes.len() {
                return Err(bad("truncated UEOPUS frame length"));
            }
            let sz = u16::from_le_bytes([bytes[pos], bytes[pos + 1]]) as usize;
            if sz == 0 {
                return Err(bad("empty UEOPUS frame"));
            }
            pos += 2;
            let end = pos
                .checked_add(sz)
                .filter(|&e| e <= bytes.len())
                .ok_or_else(|| bad("truncated UEOPUS frame payload"))?;
            packets.push(&bytes[pos..end]);
            pos = end;
        }
        let total_skip = (pre_skip as i64 + beg_silence as i64).max(0) as u64;
        let pre_skip_48k =
            ((total_skip * 48_000) / encoded_rate as u64).min(u16::MAX as u64) as u16;
        ParsedUeOpus {
            channels,
            sample_rate,
            pre_skip_48k,
            active_samples,
            packets,
        }
    } else if bytes.starts_with(b"UE4OPUS\0") {
        if bytes.len() < 17 {
            return Err(bad("truncated UE4OPUS header (need 17 bytes)"));
        }
        let sample_rate = u16::from_le_bytes([bytes[8], bytes[9]]) as u32;
        let num_samples = u32::from_le_bytes(bytes[10..14].try_into().unwrap()) as u64;
        let channels = bytes[14];
        let num_frames = u16::from_le_bytes([bytes[15], bytes[16]]) as usize;
        if !(1..=8).contains(&channels) || sample_rate == 0 {
            return Err(bad(format!(
                "invalid UE4OPUS header (ch={channels}, rate={sample_rate})"
            )));
        }
        let parse_frames = |has_sample_count: bool, exact_end: bool| -> Option<Vec<&[u8]>> {
            let mut pos = 17usize;
            let mut pkts = Vec::with_capacity(num_frames);
            for _ in 0..num_frames {
                let sz = u16::from_le_bytes([*bytes.get(pos)?, *bytes.get(pos + 1)?]) as usize;
                if sz == 0 {
                    return None;
                }
                pos += 2;
                let frame_samples = if has_sample_count {
                    let fs = u16::from_le_bytes([*bytes.get(pos)?, *bytes.get(pos + 1)?]);
                    pos += 2;
                    Some(fs)
                } else {
                    None
                };
                let end = pos.checked_add(sz)?;
                let pkt = bytes.get(pos..end)?;
                if let Some(fs) = frame_samples {
                    // RFC 6716 max Opus packet duration is 120 ms (5760 samples @ 48 kHz).
                    if fs == 0 || fs > 5760 {
                        return None;
                    }
                    let pkt_48k = opus_packet_samples_48k(pkt);
                    let expected_scaled = (pkt_48k * sample_rate as u64).div_ceil(48_000);
                    if fs as u64 != pkt_48k && (fs as u64).abs_diff(expected_scaled) > 1 {
                        return None;
                    }
                }
                pkts.push(pkt);
                pos = end;
            }
            if exact_end {
                (pos == bytes.len()).then_some(pkts)
            } else {
                let rem = &bytes[pos..];
                (rem.len() <= 4 && rem.iter().all(|&b| b == 0)).then_some(pkts)
            }
        };
        let packets = parse_frames(false, true)
            .or_else(|| parse_frames(true, true))
            .or_else(|| parse_frames(false, false))
            .or_else(|| parse_frames(true, false))
            .ok_or_else(|| bad("corrupt or truncated UE4OPUS frame stream"))?;
        ParsedUeOpus {
            channels,
            sample_rate,
            pre_skip_48k: 0,
            active_samples: num_samples,
            packets,
        }
    } else {
        return Err(bad("not a UEOPUS or UE4OPUS stream"));
    };

    // RFC 7845 §5.1.1.2 Vorbis channel order (`AudioFormatOpus::CookSurround` encodes
    // in Vorbis channel order with `mapping_family = 1`).
    const VORBIS_SURROUND_MAPS: [(u8, u8, &[u8]); 6] = [
        (2, 1, &[0, 2, 1]),                // 3 ch (3.0)
        (2, 2, &[0, 1, 2, 3]),             // 4 ch (quad)
        (3, 2, &[0, 4, 1, 2, 3]),          // 5 ch (5.0)
        (4, 2, &[0, 4, 1, 2, 3, 5]),       // 6 ch (5.1)
        (4, 3, &[0, 4, 1, 2, 3, 5, 6]),    // 7 ch (6.1)
        (5, 3, &[0, 6, 1, 2, 3, 4, 5, 7]), // 8 ch (7.1)
    ];

    let mut opus_head = Vec::with_capacity(29);
    opus_head.extend_from_slice(b"OpusHead");
    opus_head.push(1); // version
    opus_head.push(parsed.channels);
    opus_head.extend_from_slice(&parsed.pre_skip_48k.to_le_bytes());
    opus_head.extend_from_slice(&parsed.sample_rate.to_le_bytes());
    opus_head.extend_from_slice(&0i16.to_le_bytes()); // output gain
    if parsed.channels <= 2 {
        opus_head.push(0); // mapping family 0
    } else {
        let (streams, coupled, map) = VORBIS_SURROUND_MAPS[(parsed.channels - 3) as usize];
        opus_head.push(1); // mapping family 1 (Vorbis channel order)
        opus_head.push(streams);
        opus_head.push(coupled);
        opus_head.extend_from_slice(map);
    }

    let mut opus_tags = Vec::with_capacity(26);
    opus_tags.extend_from_slice(b"OpusTags");
    let vendor = b"Unrealizer";
    opus_tags.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
    opus_tags.extend_from_slice(vendor);
    opus_tags.extend_from_slice(&0u32.to_le_bytes()); // user comment list length

    let serial = 0x5545_4F50u32; // "UEOP"
    let mut seq = 0u32;
    let mut out = Vec::new();
    let mut push_page = |header_type: u8, granule: u64, segments: &[u8], body: &[u8]| {
        let page_start = out.len();
        out.extend_from_slice(b"OggS");
        out.push(0); // stream structure version
        out.push(header_type);
        out.extend_from_slice(&granule.to_le_bytes());
        out.extend_from_slice(&serial.to_le_bytes());
        out.extend_from_slice(&seq.to_le_bytes());
        seq += 1;
        out.extend_from_slice(&0u32.to_le_bytes()); // CRC placeholder
        out.push(segments.len() as u8);
        out.extend_from_slice(segments);
        out.extend_from_slice(body);
        let crc = ogg_crc32(&out[page_start..]);
        out[page_start + 22..page_start + 26].copy_from_slice(&crc.to_le_bytes());
    };

    let lacing_for = |len: usize| -> Vec<u8> {
        let mut segs = Vec::with_capacity(len / 255 + 1);
        let mut rem = len;
        while rem >= 255 {
            segs.push(255);
            rem -= 255;
        }
        segs.push(rem as u8);
        segs
    };

    let head_segs = lacing_for(opus_head.len());
    push_page(0x02, 0, &head_segs, &opus_head); // BOS

    let tags_segs = lacing_for(opus_tags.len());
    push_page(
        if parsed.packets.is_empty() {
            0x04
        } else {
            0x00
        },
        0,
        &tags_segs,
        &opus_tags,
    );

    if parsed.packets.is_empty() {
        return Ok(out);
    }

    let mut granule = 0u64;
    let mut prev_page_granule = 0u64;
    let mut page_segs: Vec<u8> = Vec::new();
    let mut page_body: Vec<u8> = Vec::new();

    let target_end_granule = if parsed.active_samples > 0 {
        Some(
            parsed.pre_skip_48k as u64
                + parsed.active_samples.saturating_mul(48_000) / parsed.sample_rate as u64,
        )
    } else {
        None
    };

    let total_pkts = parsed.packets.len();
    for (idx, pkt) in parsed.packets.into_iter().enumerate() {
        let pkt_segs = lacing_for(pkt.len());
        if pkt_segs.len() > 255 {
            return Err(bad("Opus packet exceeds single Ogg page lacing limit"));
        }
        if !page_segs.is_empty()
            && (page_segs.len() + pkt_segs.len() > 255 || page_segs.len() >= 16)
        {
            push_page(0x00, granule, &page_segs, &page_body);
            prev_page_granule = granule;
            page_segs.clear();
            page_body.clear();
        }
        granule = granule.saturating_add(opus_packet_samples_48k(pkt));
        page_segs.extend_from_slice(&pkt_segs);
        page_body.extend_from_slice(pkt);

        if idx + 1 == total_pkts {
            let final_granule = match target_end_granule {
                Some(t) if t > prev_page_granule && t <= granule => t,
                _ => granule,
            };
            push_page(0x04, final_granule, &page_segs, &page_body); // EOS
        }
    }

    Ok(out)
}

fn opus_packet_samples_48k(pkt: &[u8]) -> u64 {
    let Some(&toc) = pkt.first() else {
        return 960;
    };
    let config = toc >> 3;
    let frame_samples: u64 = match config {
        0..=11 => [480, 960, 1920, 2880][(config & 3) as usize],
        12..=15 => [480, 960][(config & 1) as usize],
        16..=31 => [120, 240, 480, 960][(config & 3) as usize],
        _ => 960,
    };
    let count: u64 = match toc & 3 {
        0 => 1,
        1 | 2 => 2,
        _ => pkt.get(1).map(|&b| (b & 0x3F) as u64).unwrap_or(1).max(1),
    };
    frame_samples * count
}

fn ogg_crc32(data: &[u8]) -> u32 {
    let mut crc = 0u32;
    for &b in data {
        crc ^= (b as u32) << 24;
        for _ in 0..8 {
            if crc & 0x8000_0000 != 0 {
                crc = (crc << 1) ^ 0x04C1_1DB7;
            } else {
                crc <<= 1;
            }
        }
    }
    crc
}

struct TempWorkDir(PathBuf);

impl TempWorkDir {
    fn new(prefix: &str) -> Result<Self> {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        for _ in 0..16 {
            let dir = std::env::temp_dir().join(format!(
                "{prefix}-{}-{ts}-{}",
                std::process::id(),
                SEQ.fetch_add(1, Ordering::Relaxed)
            ));
            match std::fs::create_dir(&dir) {
                Ok(()) => return Ok(Self(dir)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => {
                    return Err(ParseError::Unsupported(format!(
                        "could not create temp directory for ffmpeg decode: {e}"
                    )))
                }
            }
        }
        Err(ParseError::Unsupported(format!(
            "could not allocate unique temp directory for {prefix}"
        )))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempWorkDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn transcode_with_ffmpeg(
    input_bytes: &[u8],
    in_name: &str,
    in_fmt: &str,
    label: &str,
) -> Result<Vec<u8>> {
    let dir = TempWorkDir::new("unrealizer-audio")?;
    let in_path = dir.path().join(in_name);
    let wav_path = dir.path().join("output.wav");
    std::fs::write(&in_path, input_bytes).map_err(|e| {
        ParseError::Unsupported(format!("{label}: failed to stage audio for ffmpeg: {e}"))
    })?;
    let output = Command::new("ffmpeg")
        .stdin(std::process::Stdio::null())
        .args([
            "-nostdin",
            "-loglevel",
            "error",
            "-y",
            "-protocol_whitelist",
            "file",
            "-f",
            in_fmt,
            "-i",
        ])
        .arg(&in_path)
        .args(["-acodec", "pcm_s16le"])
        .arg(&wav_path)
        .output()
        .map_err(|e| {
            ParseError::Unsupported(format!(
                "{label}: decoding {in_fmt} audio to WAV requires ffmpeg on PATH ({e})"
            ))
        })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = stderr.trim();
        return Err(ParseError::Unsupported(if detail.is_empty() {
            format!("{label}: ffmpeg failed to decode {in_fmt} audio to WAV")
        } else {
            format!("{label}: ffmpeg failed to decode {in_fmt} audio: {detail}")
        }));
    }
    std::fs::read(&wav_path).map_err(|e| {
        ParseError::Unsupported(format!("{label}: failed to read ffmpeg WAV output: {e}"))
    })
}

/// Decode Yamaha AICA 4-bit ADPCM (`wFormatTag == 0x0020`) RIFF WAVE to 16-bit PCM WAV.
pub fn decode_aica_wav(bytes: &[u8]) -> Result<Vec<u8>> {
    let info = parse_wav(bytes)?;
    if info.format_tag == WAVE_FORMAT_PCM {
        return Ok(bytes.to_vec());
    }
    if info.format_tag != WAVE_FORMAT_AICA_ADPCM {
        return Err(bad(format!(
            "unsupported WAV format tag 0x{:04X} (expected PCM or Yamaha AICA ADPCM)",
            info.format_tag
        )));
    }
    if info.channels != 1 {
        return Err(bad(format!(
            "only 1-channel AICA ADPCM WAV is supported (got {} channels)",
            info.channels
        )));
    }
    const STEP_SCALE: [i32; 8] = [230, 230, 230, 230, 307, 409, 512, 614];
    let decode_nibble = |nibble: u8, sample: &mut i32, step: &mut i32| -> i16 {
        let mag = (nibble & 7) as usize;
        let mut delta = ((2 * mag as i32 + 1) * *step) >> 3;
        if nibble & 8 != 0 {
            delta = -delta;
        }
        *sample = (*sample + delta).clamp(-32768, 32767);
        *step = ((*step * STEP_SCALE[mag]) >> 8).clamp(127, 24576);
        *sample as i16
    };

    const MAX_AICA_PCM_BYTES: usize = 256 << 20;
    let data = &bytes[info.data];
    let out_bytes = data.len().saturating_mul(4);
    if out_bytes > MAX_AICA_PCM_BYTES {
        return Err(bad(format!(
            "AICA ADPCM decoded size {out_bytes} exceeds limit ({MAX_AICA_PCM_BYTES})"
        )));
    }
    let mut pcm = Vec::with_capacity(out_bytes.min(64 << 20));
    let (mut sample, mut step) = (0i32, 127i32);
    for &b in data {
        let s0 = decode_nibble(b & 0xF, &mut sample, &mut step);
        let s1 = decode_nibble(b >> 4, &mut sample, &mut step);
        pcm.extend_from_slice(&s0.to_le_bytes());
        pcm.extend_from_slice(&s1.to_le_bytes());
    }
    Ok(write_pcm_wav(info.channels, info.sample_rate, 16, &pcm))
}

/// Returns `true` if `bytes` has a CRI `.adx` audio header.
pub fn is_adx(bytes: &[u8]) -> bool {
    if bytes.len() < 24 || bytes[0] != 0x80 || bytes[1] != 0x00 {
        return false;
    }
    let data_off = u16::from_be_bytes([bytes[2], bytes[3]]) as usize;
    let copyright_start = data_off.checked_sub(2);
    copyright_start.is_some_and(|s| bytes.get(s..s + 6) == Some(b"(c)CRI"))
}

/// Decode a CRI `.adx` stream (standard 4-bit type 3) to 16-bit PCM WAV.
pub fn adx_to_wav(bytes: &[u8]) -> Result<Vec<u8>> {
    if !is_adx(bytes) {
        return Err(bad("not a CRI ADX stream"));
    }
    let data_off = u16::from_be_bytes([bytes[2], bytes[3]]) as usize;
    let stream_start = data_off + 4;
    if stream_start > bytes.len() {
        return Err(bad("CRI ADX data offset lies past end of file"));
    }
    let encoding = bytes[4];
    let block_size = bytes[5] as usize;
    let sample_bits = bytes[6];
    let channels = bytes[7] as usize;
    let sample_rate = u32::from_be_bytes(bytes[8..12].try_into().unwrap());
    let total_samples = u32::from_be_bytes(bytes[12..16].try_into().unwrap()) as usize;
    let highpass_freq = u16::from_be_bytes([bytes[16], bytes[17]]) as f64;
    if encoding != 3 || block_size != 18 || sample_bits != 4 || !matches!(channels, 1 | 2) {
        return Err(bad(format!(
            "unsupported CRI ADX variant (enc={encoding}, blk={block_size}, bps={sample_bits}, ch={channels})"
        )));
    }
    if sample_rate == 0 || sample_rate > 192_000 {
        return Err(bad(format!(
            "implausible CRI ADX sample rate {sample_rate}"
        )));
    }

    let z = (2.0 * std::f64::consts::PI * highpass_freq / sample_rate as f64).cos();
    let a = std::f64::consts::SQRT_2 - z;
    let b = std::f64::consts::SQRT_2 - 1.0;
    let c = (a - ((a + b) * (a - b)).max(0.0).sqrt()) / b;
    let coef1 = (c * 8192.0).floor() as i32;
    let coef2 = (-(c * c) * 4096.0).floor() as i32;

    let mut hist = [(0i32, 0i32); 2];
    let max_samples_in_file =
        ((bytes.len() - stream_start) / (block_size * channels)).saturating_mul(32);
    let cap_samples = total_samples.min(max_samples_in_file);
    let mut pcm = Vec::with_capacity(cap_samples.saturating_mul(channels).saturating_mul(2));
    let mut pos = stream_start;
    let mut decoded_frames = 0usize;

    while decoded_frames < total_samples && pos + block_size * channels <= bytes.len() {
        let mut ch_samples = [[0i16; 32]; 2];
        for c_idx in 0..channels {
            let blk = &bytes[pos..pos + block_size];
            pos += block_size;
            let raw_scale = u16::from_be_bytes([blk[0], blk[1]]);
            if raw_scale == 0x8001 {
                decoded_frames = total_samples;
                break;
            }
            let scale = ((raw_scale & 0x1FFF) as i32) + 1;
            let mut idx = 0usize;
            for &byte in &blk[2..18] {
                for nibble in [byte >> 4, byte & 0xF] {
                    let delta = if nibble & 8 != 0 {
                        (nibble as i32) - 16
                    } else {
                        nibble as i32
                    };
                    let pred = (coef1 * hist[c_idx].0 + coef2 * hist[c_idx].1) >> 12;
                    let s = (delta * scale + pred).clamp(-32768, 32767);
                    hist[c_idx].1 = hist[c_idx].0;
                    hist[c_idx].0 = s;
                    ch_samples[c_idx][idx] = s as i16;
                    idx += 1;
                }
            }
        }
        let take = 32.min(total_samples.saturating_sub(decoded_frames));
        for s_idx in 0..take {
            for ch in ch_samples.iter().take(channels) {
                pcm.extend_from_slice(&ch[s_idx].to_le_bytes());
            }
        }
        decoded_frames += take;
    }

    if pcm.len() / (channels * 2) < total_samples {
        return Err(bad("CRI ADX ended before the declared sample count"));
    }
    Ok(write_pcm_wav(channels as u16, sample_rate, 16, &pcm))
}

const WAVE_FORMAT_XMA2: u16 = 0x0166;

/// Wrap a UE3 Xbox 360 `FXMAInfo` payload (`fmt_sz`, `seek_sz`, `data_sz`,
/// big-endian `XMA2WAVEFORMAT`, seek table, XMA2 frames) into a standard
/// little-endian RIFF WAVE container (`wFormatTag = 0x0166`) so `ffmpeg` or
/// `vgmstream` can decode it.
pub fn wrap_ue3_xma2_to_riff(bytes: &[u8]) -> Result<Vec<u8>> {
    if bytes.len() < 56 {
        return Err(bad("truncated UE3 XMA2 payload"));
    }
    let u32_be = |slice: &[u8], o: usize| {
        u32::from_be_bytes([slice[o], slice[o + 1], slice[o + 2], slice[o + 3]])
    };
    let fmt_sz = u32_be(bytes, 0) as usize;
    let seek_sz = u32_be(bytes, 4) as usize;
    let data_sz = u32_be(bytes, 8) as usize;
    if fmt_sz < 44 || data_sz == 0 {
        return Err(bad("invalid UE3 XMA2 fmt/data size"));
    }
    let data_start = 12usize
        .checked_add(fmt_sz)
        .and_then(|n| n.checked_add(seek_sz))
        .ok_or_else(|| bad("UE3 XMA2 header size overflow"))?;
    let total = data_start
        .checked_add(data_sz)
        .ok_or_else(|| bad("UE3 XMA2 total size overflow"))?;
    if total != bytes.len() {
        return Err(bad(format!(
            "UE3 XMA2 section sizes ({total}) do not match payload length ({})",
            bytes.len()
        )));
    }
    let fmt_raw = &bytes[12..12 + fmt_sz];
    let xma_data = &bytes[data_start..total];

    let ver = fmt_raw[0];
    let num_streams = fmt_raw[1].max(1);
    let loop_count = fmt_raw[3];
    let sample_rate = u32_be(fmt_raw, 12);
    let avg_bps = u32_be(fmt_raw, 20);
    let block_size = u32_be(fmt_raw, 24);
    let samples_encoded = u32_be(fmt_raw, 28);
    let block_count = u32_be(fmt_raw, 36);
    if sample_rate == 0 || block_size == 0 {
        return Err(bad("UE3 XMA2 zero sample rate or block size"));
    }
    let channels: u16 = if num_streams == 1 {
        fmt_raw[40].max(1) as u16
    } else {
        // Infer XMA2STREAMFORMAT stride from trailing fmt bytes (20 for XMA1-compat, 4 for compact).
        let stride = ((fmt_raw.len() - 40) / num_streams as usize).max(4);
        let mut sum = 0u16;
        for s in 0..num_streams as usize {
            let &c = fmt_raw
                .get(40 + s * stride)
                .ok_or_else(|| bad("missing UE3 XMA2 stream descriptor"))?;
            sum = sum
                .checked_add(c as u16)
                .ok_or_else(|| bad("UE3 XMA2 channel count overflow"))?;
        }
        sum.max(1)
    };
    if channels == 0 || channels > 16 {
        return Err(bad(format!("UE3 XMA2 invalid channel count {channels}")));
    }
    let block_align = channels
        .checked_mul(2)
        .ok_or_else(|| bad("UE3 XMA2 block align overflow"))?;
    let ch_mask: u32 = match channels {
        1 => 4,
        2 => 3,
        4 => 0x33,
        6 => 0x3f,
        _ => 0,
    };

    let mut fmt_chunk = Vec::with_capacity(52);
    fmt_chunk.extend_from_slice(&WAVE_FORMAT_XMA2.to_le_bytes());
    fmt_chunk.extend_from_slice(&channels.to_le_bytes());
    fmt_chunk.extend_from_slice(&sample_rate.to_le_bytes());
    fmt_chunk.extend_from_slice(&avg_bps.to_le_bytes());
    fmt_chunk.extend_from_slice(&block_align.to_le_bytes());
    fmt_chunk.extend_from_slice(&16u16.to_le_bytes());
    fmt_chunk.extend_from_slice(&34u16.to_le_bytes()); // cbSize
    fmt_chunk.extend_from_slice(&(num_streams as u16).to_le_bytes());
    fmt_chunk.extend_from_slice(&ch_mask.to_le_bytes());
    fmt_chunk.extend_from_slice(&samples_encoded.to_le_bytes());
    fmt_chunk.extend_from_slice(&block_size.to_le_bytes());
    fmt_chunk.extend_from_slice(&0u32.to_le_bytes()); // PlayBegin
    fmt_chunk.extend_from_slice(&samples_encoded.to_le_bytes()); // PlayLength
    fmt_chunk.extend_from_slice(&0u32.to_le_bytes()); // LoopBegin
    fmt_chunk.extend_from_slice(&0u32.to_le_bytes()); // LoopLength
    fmt_chunk.push(loop_count);
    fmt_chunk.push(ver);
    fmt_chunk.extend_from_slice(&(block_count.min(u16::MAX as u32) as u16).to_le_bytes());

    let fmt_len = u32::try_from(fmt_chunk.len()).map_err(|_| bad("UE3 XMA2 fmt size overflow"))?;
    let data_len = u32::try_from(xma_data.len()).map_err(|_| bad("UE3 XMA2 data size overflow"))?;
    let riff_len = 4u32
        .checked_add(8 + fmt_len)
        .and_then(|n| n.checked_add(8))
        .and_then(|n| n.checked_add(data_len))
        .ok_or_else(|| bad("UE3 XMA2 RIFF chunk size exceeds 4 GiB"))?;
    let mut out = Vec::with_capacity(8 + riff_len as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_len.to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&fmt_len.to_le_bytes());
    out.extend_from_slice(&fmt_chunk);
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    out.extend_from_slice(xma_data);
    Ok(out)
}

/// The sound as a WAV file: PCM WAV passes through, AICA/MS/IMA ADPCM and Ogg
/// Vorbis decode in pure Rust, and Bink Audio / Opus delegate to `ffmpeg`.
/// RADA, tracker modules, and unknown payloads return `ParseError::Unsupported`.
pub fn to_wav(sound: &IrSound) -> Result<Vec<u8>> {
    match sound.format {
        AudioFormat::Wav => match parse_wav(&sound.data)?.format_tag {
            WAVE_FORMAT_AICA_ADPCM => decode_aica_wav(&sound.data),
            WAVE_FORMAT_MS_ADPCM => decode_ms_adpcm_wav(&sound.data, sound.adpcm_planar),
            WAVE_FORMAT_IMA_ADPCM => decode_ima_adpcm_wav(&sound.data),
            WAVE_FORMAT_OODLE_WAVE => Err(ParseError::Unsupported(format!(
                "{}: WAV uses proprietary Oodle Wave compression (wFormatTag=0xFFFF)",
                sound.name
            ))),
            // Pass PCM (0x0001), IEEE float (0x0003), and other standard WAV tags through.
            _ => Ok(sound.data.clone()),
        },
        AudioFormat::Adpcm => {
            if let Ok(info) = parse_wav(&sound.data) {
                match info.format_tag {
                    WAVE_FORMAT_MS_ADPCM => decode_ms_adpcm_wav(&sound.data, sound.adpcm_planar),
                    WAVE_FORMAT_IMA_ADPCM => decode_ima_adpcm_wav(&sound.data),
                    WAVE_FORMAT_AICA_ADPCM => decode_aica_wav(&sound.data),
                    _ => Ok(sound.data.clone()),
                }
            } else {
                let rate = sound.sample_rate.ok_or_else(|| {
                    bad(format!(
                        "{}: headerless ADPCM is missing SampleRate metadata",
                        sound.name
                    ))
                })?;
                let ch = sound.channels.ok_or_else(|| {
                    bad(format!(
                        "{}: headerless ADPCM is missing NumChannels metadata",
                        sound.name
                    ))
                })?;
                decode_raw_ue_adpcm(
                    &sound.data,
                    ch,
                    rate,
                    512,
                    sound.adpcm_planar.unwrap_or(false),
                )
            }
        }
        AudioFormat::Ogg => ogg_vorbis_to_wav(&sound.data),
        AudioFormat::Opus => {
            let ogg_bytes = if sound.data.starts_with(b"UEOPUS\0\0")
                || sound.data.starts_with(b"UE4OPUS\0")
            {
                ue_opus_to_ogg_opus(&sound.data)?
            } else {
                sound.data.clone()
            };
            transcode_with_ffmpeg(&ogg_bytes, "input.opus", "ogg", &sound.name)
        }
        AudioFormat::Binka => transcode_with_ffmpeg(&sound.data, "input.binka", "binka", &sound.name),
        AudioFormat::Rada => Err(ParseError::Unsupported(format!(
            "{}: RADA audio decoding is not supported without an external decoder; extract .rada container instead",
            sound.name
        ))),
        other => Err(ParseError::Unsupported(format!(
            "{}: {} payload cannot be decoded to WAV here",
            sound.name,
            other.extension()
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vorbis_frames_use_wav_speaker_order() {
        let samples = [1, 2, 3, 4, 5, 6, 7, 8];
        for expected in [
            &[1i16][..],
            &[1, 2],
            &[1, 3, 2],
            &[1, 2, 3, 4],
            &[1, 3, 2, 4, 5],
            &[1, 3, 2, 6, 4, 5],
            &[1, 3, 2, 7, 6, 4, 5],
            &[1, 3, 2, 8, 6, 7, 4, 5],
        ] {
            let mut pcm = Vec::new();
            let n = expected.len();
            append_vorbis_pcm(&mut pcm, &samples[..n].repeat(2), n as u16);
            let want: Vec<_> = expected.iter().flat_map(|s| s.to_le_bytes()).collect();
            assert_eq!(pcm, want.repeat(2));
        }
    }

    // Two silent 256-sample blocks, the first for priming.
    fn silent_vorbis(serial: u32, rate: u32, channels: u8, split: bool) -> Vec<u8> {
        let mut ogg = Vec::new();
        let mut page = |seq: u32, flags: u8, granule: u64, packets: &[&[u8]]| {
            let start = ogg.len();
            ogg.extend(b"OggS\0");
            ogg.push(flags);
            ogg.extend(granule.to_le_bytes());
            ogg.extend(serial.to_le_bytes());
            ogg.extend(seq.to_le_bytes());
            ogg.extend([0; 4]);
            ogg.push(packets.len() as u8);
            ogg.extend(packets.iter().map(|p| p.len() as u8));
            for p in packets {
                ogg.extend_from_slice(p);
            }
            let crc = ogg_crc32(&ogg[start..]);
            ogg[start + 22..start + 26].copy_from_slice(&crc.to_le_bytes());
        };
        let mut id = [0; 30];
        id[..7].copy_from_slice(b"\x01vorbis");
        id[11] = channels;
        id[12..16].copy_from_slice(&rate.to_le_bytes());
        id[28..].copy_from_slice(&[0x88, 1]);
        page(0, 2, 0, &[&id]);
        let mut setup = [0; 51];
        setup[..16].copy_from_slice(b"\x05vorbis\0BCV\x01\0\x01\0\0"); // one codeword
        setup[20] = 0x80; // floor type 1, no partitions
        setup[23..25].copy_from_slice(&[0xc0, 1]); // 7 range bits
        setup[50] = 8; // framing bit after empty residue, mapping and short mode
        page(1, 0, 0, &[b"\x03vorbis\0\0\0\0\0\0\0\0\x01", &setup]);
        if split {
            page(2, 0, 0, &[&[0]]);
            page(3, 4, 100, &[&[0]]);
        } else {
            page(2, 4, 100, &[&[0], &[0]]);
        }
        ogg
    }

    #[test]
    fn vorbis_single_audio_page_stops_at_final_granule() {
        for split in [false, true] {
            let wav = ogg_vorbis_to_wav(&silent_vorbis(1, 22050, 1, split)).unwrap();
            assert_eq!(parse_wav(&wav).unwrap().data.len(), 200);
        }
    }

    #[test]
    fn vorbis_chain_requires_matching_rate_and_channels() {
        let first = silent_vorbis(1, 22050, 1, true);
        let chain = |rate, ch| [first.clone(), silent_vorbis(2, rate, ch, true)].concat();
        let wav = ogg_vorbis_to_wav(&chain(22050, 1)).unwrap();
        assert_eq!(parse_wav(&wav).unwrap().data.len(), 400);
        assert!(ogg_vorbis_to_wav(&chain(44100, 1)).is_err());
        assert!(ogg_vorbis_to_wav(&chain(22050, 2)).is_err());
    }

    #[test]
    fn wav_conversion_rejects_missing_data_chunk() {
        let mut wav = write_pcm_wav(1, 22050, 16, &[0, 0]);
        wav.truncate(36);
        let sound = IrSound::new("Broken", "Sound", wav);
        assert_eq!(sound.format, AudioFormat::Wav);
        assert!(to_wav(&sound).is_err());
    }

    #[test]
    fn adpcm_fact_trims_only_last_block_padding() {
        // Two blocks of eight bytes per channel.
        for (tag, channels, frames) in [
            (WAVE_FORMAT_IMA_ADPCM, 1u16, 9u16),
            (WAVE_FORMAT_MS_ADPCM, 1, 4),
            (WAVE_FORMAT_MS_ADPCM, 2, 4),
        ] {
            let mut wav = write_pcm_wav(channels, 8000, 4, &vec![0; 16 * channels as usize]);
            wav[20..22].copy_from_slice(&tag.to_le_bytes());
            let rate = 8000 * u32::from(8 * channels) / u32::from(frames);
            wav[28..32].copy_from_slice(&rate.to_le_bytes());
            wav[32..34].copy_from_slice(&(8 * channels).to_le_bytes());
            let mut extra = vec![0, 0];
            extra.extend(frames.to_le_bytes());
            if tag == WAVE_FORMAT_MS_ADPCM {
                extra.extend(7u16.to_le_bytes());
                for (a, b) in UE_ADPCM_COEF1.into_iter().zip(UE_ADPCM_COEF2) {
                    extra.extend((a as i16).to_le_bytes());
                    extra.extend((b as i16).to_le_bytes());
                }
            }
            extra[0] = (extra.len() - 2) as u8;
            wav[16..20].copy_from_slice(&(16 + extra.len() as u32).to_le_bytes());
            // Exercise fact both before and after the data chunk.
            let offset = if channels == 1 { 36 } else { wav.len() } + extra.len();
            wav.splice(36..36, extra);
            wav.splice(offset..offset, *b"fact\x04\0\0\0\0\0\0\0");
            let size = wav.len() as u32 - 8;
            wav[4..8].copy_from_slice(&size.to_le_bytes());
            for fact in [frames + 1, frames, 0, 2 * frames + 1] {
                wav[offset + 8..offset + 12].copy_from_slice(&u32::from(fact).to_le_bytes());
                let sound = IrSound::new("Test", "Sound", wav.clone());
                let decoded = to_wav(&sound).unwrap();
                let expected = if fact == frames + 1 { fact } else { 2 * frames };
                assert_eq!(
                    parse_wav(&decoded).unwrap().data.len(),
                    usize::from(expected * channels * 2)
                );
            }
        }
    }

    #[test]
    fn interleaved_adpcm_needs_one_complete_group() {
        let decode = |len| decode_raw_ue_adpcm(&vec![0; len], 2, 22050, 512, false);
        assert!(decode(512).is_err());
        let wav = decode(1024).unwrap();
        assert!(!parse_wav(&wav).unwrap().data.is_empty());
        assert_eq!(decode(1536).unwrap(), wav);
    }

    #[test]
    fn adx_rejects_short_stream_and_early_terminator() {
        let mut adx = [0; 54];
        adx[..8].copy_from_slice(&[0x80, 0, 0, 32, 3, 18, 4, 1]);
        adx[8..12].copy_from_slice(&7400u32.to_be_bytes());
        adx[30..36].copy_from_slice(b"(c)CRI");
        adx[15] = 33;
        assert!(adx_to_wav(&adx).is_err());
        adx[15] = 32;
        assert_eq!(adx_to_wav(&adx).unwrap().len(), 44 + 64);
        adx[36..38].copy_from_slice(&0x8001u16.to_be_bytes());
        assert!(adx_to_wav(&adx).is_err());
    }

    #[test]
    fn ue5_opus_rejects_empty_packets() {
        let mut opus = vec![0; 42];
        opus[..8].copy_from_slice(b"UEOPUS\0\0");
        opus[9] = 1;
        opus[10..14].copy_from_slice(&48000u32.to_le_bytes());
        opus[14..18].copy_from_slice(&48000u32.to_le_bytes());
        opus[18..26].copy_from_slice(&960u64.to_le_bytes());
        assert!(ue_opus_to_ogg_opus(&opus).is_err());
        opus[26] = 1;
        opus.extend([0, 0]);
        assert!(ue_opus_to_ogg_opus(&opus).is_err());
        opus[42] = 3;
        opus.extend([0xf8, 0xff, 0xfe]);
        assert!(ue_opus_to_ogg_opus(&opus).is_ok());
    }

    #[test]
    fn xma2_requires_each_stream_descriptor() {
        let mut xma = [0; 12 + 44 + 1];
        xma[3] = 44;
        xma[11] = 1;
        xma[12] = 4;
        xma[13] = 1;
        xma[24..28].copy_from_slice(&44100u32.to_be_bytes());
        xma[36..40].copy_from_slice(&2048u32.to_be_bytes());
        xma[52] = 2;
        assert!(wrap_ue3_xma2_to_riff(&xma).is_ok());
        xma[13] = 2;
        assert!(wrap_ue3_xma2_to_riff(&xma).is_err());
    }

    #[test]
    fn pcm_wav_round_trips_through_parser() {
        let wav = write_pcm_wav(2, 22050, 16, &[1, 2, 3, 4, 5, 6, 7, 8]);
        let info = parse_wav(&wav).unwrap();
        assert_eq!(
            (
                info.format_tag,
                info.channels,
                info.sample_rate,
                info.bits_per_sample
            ),
            (1, 2, 22050, 16)
        );
        assert_eq!(&wav[info.data.clone()], &[1, 2, 3, 4, 5, 6, 7, 8]);
        assert!((info.duration_secs() - 2.0 / 22050.0).abs() < 1e-9);
    }

    #[test]
    fn decodes_aica_adpcm_wav_and_cri_adx() {
        // Minimal AICA ADPCM WAV (format_tag = 0x0020, 1 ch, 11025 Hz, 4 bits, 2 nibbles)
        let mut aica = Vec::new();
        aica.extend_from_slice(b"RIFF");
        aica.extend_from_slice(&(36 + 2u32).to_le_bytes());
        aica.extend_from_slice(b"WAVEfmt ");
        aica.extend_from_slice(&16u32.to_le_bytes());
        aica.extend_from_slice(&WAVE_FORMAT_AICA_ADPCM.to_le_bytes());
        aica.extend_from_slice(&1u16.to_le_bytes());
        aica.extend_from_slice(&11025u32.to_le_bytes());
        aica.extend_from_slice(&5512u32.to_le_bytes());
        aica.extend_from_slice(&1u16.to_le_bytes());
        aica.extend_from_slice(&4u16.to_le_bytes());
        aica.extend_from_slice(b"data");
        aica.extend_from_slice(&2u32.to_le_bytes());
        aica.extend_from_slice(&[0x91, 0x00]); // low +1, high -1, then 0, 0
        let pcm_wav = decode_aica_wav(&aica).unwrap();
        let info = parse_wav(&pcm_wav).unwrap();
        assert_eq!(
            (
                info.format_tag,
                info.channels,
                info.sample_rate,
                info.bits_per_sample
            ),
            (1, 1, 11025, 16)
        );
        assert_eq!(info.data.len(), 8);

        // Minimal CRI ADX (type 3, 1 ch, 7400 Hz, 4 samples, 1 block)
        let mut adx = vec![0u8; 36 + 18];
        adx[0] = 0x80;
        adx[1] = 0x00;
        adx[2..4].copy_from_slice(&32u16.to_be_bytes());
        adx[4] = 3; // encoding
        adx[5] = 18; // block_size
        adx[6] = 4; // bps
        adx[7] = 1; // channels
        adx[8..12].copy_from_slice(&7400u32.to_be_bytes());
        adx[12..16].copy_from_slice(&4u32.to_be_bytes());
        adx[16..18].copy_from_slice(&500u16.to_be_bytes());
        adx[30..36].copy_from_slice(b"(c)CRI");
        adx[36..38].copy_from_slice(&0x0010u16.to_be_bytes());
        adx[38] = 0x1F; // +1, -1
        assert!(is_adx(&adx));
        let adx_wav = adx_to_wav(&adx).unwrap();
        let adx_info = parse_wav(&adx_wav).unwrap();
        assert_eq!(
            (adx_info.format_tag, adx_info.channels, adx_info.sample_rate),
            (1, 1, 7400)
        );
        assert_eq!(adx_info.data.len(), 8);
    }

    #[test]
    fn wraps_ue3_xma2_into_standard_riff_wave() {
        let mut xma = vec![0u8; 12 + 44 + 4 + 2048];
        xma[0..4].copy_from_slice(&44u32.to_be_bytes());
        xma[4..8].copy_from_slice(&4u32.to_be_bytes());
        xma[8..12].copy_from_slice(&2048u32.to_be_bytes());
        xma[12] = 4; // ver
        xma[13] = 1; // num_streams
        xma[12 + 12..12 + 16].copy_from_slice(&44100u32.to_be_bytes());
        xma[12 + 20..12 + 24].copy_from_slice(&48000u32.to_be_bytes());
        xma[12 + 24..12 + 28].copy_from_slice(&2048u32.to_be_bytes());
        xma[12 + 28..12 + 32].copy_from_slice(&65536u32.to_be_bytes());
        xma[12 + 36..12 + 40].copy_from_slice(&1u32.to_be_bytes());
        xma[12 + 40] = 2; // 2 channels

        let riff = wrap_ue3_xma2_to_riff(&xma).unwrap();
        let info = parse_wav(&riff).unwrap();
        assert_eq!(
            (
                info.format_tag,
                info.channels,
                info.sample_rate,
                info.bits_per_sample
            ),
            (WAVE_FORMAT_XMA2, 2, 44100, 16)
        );
        assert_eq!(info.data.len(), 2048);

        // Two-stream compact format (40 + 2 * 4 = 48 bytes) sums channel counts cleanly.
        let mut xma_ms = vec![0u8; 12 + 48 + 4 + 2048];
        xma_ms[0..4].copy_from_slice(&48u32.to_be_bytes());
        xma_ms[4..8].copy_from_slice(&4u32.to_be_bytes());
        xma_ms[8..12].copy_from_slice(&2048u32.to_be_bytes());
        xma_ms[12] = 4;
        xma_ms[13] = 2; // num_streams
        xma_ms[12 + 12..12 + 16].copy_from_slice(&48000u32.to_be_bytes());
        xma_ms[12 + 24..12 + 28].copy_from_slice(&2048u32.to_be_bytes());
        xma_ms[12 + 40] = 2;
        xma_ms[12 + 44] = 2;
        let ms_info = parse_wav(&wrap_ue3_xma2_to_riff(&xma_ms).unwrap()).unwrap();
        assert_eq!(
            (ms_info.format_tag, ms_info.channels),
            (WAVE_FORMAT_XMA2, 4)
        );
        assert!(wrap_ue3_xma2_to_riff(&xma[..20]).is_err());
    }
}
