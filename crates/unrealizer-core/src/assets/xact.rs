// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Original Xbox XACT wave banks (WBND v2/v3) and cue names from sound banks.

use crate::codecs::audio::{decode_xbox_adpcm, write_pcm_wav};
use crate::error::{ParseError, Result};

pub struct WaveBank<'a> {
    pub version: u32,
    pub name: String,
    pub tracks: Vec<Track<'a>>,
}

pub struct Track<'a> {
    pub name: Option<String>,
    pub channels: u16,
    pub sample_rate: u32,
    format: u32,
    offset: usize,
    data: &'a [u8],
}

impl<'a> WaveBank<'a> {
    pub fn parse(bytes: &'a [u8]) -> Result<Self> {
        if !bytes.starts_with(b"WBND") {
            return Err(invalid(0, "expected XACT WBND magic"));
        }
        let version = u32_at(bytes, 4)?;
        if !matches!(version, 2 | 3) {
            return Err(invalid(4, format!("unsupported WBND version {version}")));
        }
        let section = |at| -> Result<(usize, &'a [u8])> {
            let offset = u32_at(bytes, at)? as usize;
            let size = u32_at(bytes, at + 4)? as usize;
            if (size != 0 || offset != 0) && offset < 40 {
                return Err(invalid(at, "WBND section overlaps its header"));
            }
            Ok((offset, slice(bytes, offset, size)?))
        };
        let (info_offset, info) = section(8)?;
        let (table_offset, table) = section(16)?;
        let (names_offset, names) = section(24)?;
        let (data_offset, data) = section(32)?;
        let flags = u32_at(info, 0)?;
        let compact = flags & 0x20000 != 0;
        let count = u32_at(info, 4)? as usize;
        let name = fixed_name(slice(info, 8, 16)?).to_owned();
        let stride = u32_at(info, 24)? as usize;
        let min_stride = if compact { 4 } else { 24 };
        if stride < min_stride || count == 0 || count > table.len() / stride {
            return Err(invalid(table_offset, "invalid WBND entry size or count"));
        }
        let name_stride = u32_at(info, 28)? as usize;
        if !names.is_empty() && (name_stride == 0 || count > names.len() / name_stride) {
            return Err(invalid(names_offset, "invalid WBND entry name table"));
        }
        let compact_info = if compact {
            let alignment = u32_at(info, 32)? as usize;
            if alignment == 0 {
                return Err(invalid(info_offset + 32, "invalid WBND compact alignment"));
            }
            let compact_format = u32_at(info, 36)?;
            Some((alignment, compact_format))
        } else {
            None
        };
        let mut tracks = Vec::new();
        for i in 0..count {
            let entry = i * stride;
            let (format, offset, length, offset_err_at, format_err_at) =
                if let Some((alignment, compact_format)) = compact_info {
                    let raw = u32_at(table, entry)?;
                    let offset_units = (raw & 0x001f_ffff) as usize;
                    let deviation = ((raw >> 21) & 0x7ff) as usize;
                    let offset = offset_units.checked_mul(alignment).ok_or_else(|| {
                        invalid(table_offset + entry, "WBND compact track offset overflows")
                    })?;
                    let next_offset = if i + 1 < count {
                        let next_raw = u32_at(table, (i + 1) * stride)?;
                        ((next_raw & 0x001f_ffff) as usize)
                            .checked_mul(alignment)
                            .ok_or_else(|| {
                                invalid(
                                    table_offset + (i + 1) * stride,
                                    "WBND compact track offset overflows",
                                )
                            })?
                    } else {
                        data.len()
                    };
                    let span = next_offset.checked_sub(offset).ok_or_else(|| {
                        invalid(table_offset + entry, "WBND compact track offsets descend")
                    })?;
                    let length = span.checked_sub(deviation).ok_or_else(|| {
                        invalid(
                            table_offset + entry,
                            "WBND compact track deviation exceeds span",
                        )
                    })?;
                    (
                        compact_format,
                        offset,
                        length,
                        table_offset + entry,
                        info_offset + 36,
                    )
                } else {
                    (
                        u32_at(table, entry + 4)?,
                        u32_at(table, entry + 8)? as usize,
                        u32_at(table, entry + 12)? as usize,
                        table_offset + entry + 8,
                        table_offset + entry + 4,
                    )
                };
            let samples = slice(data, offset, length)
                .map_err(|_| invalid(offset_err_at, "WBND track lies outside wave data"))?;
            let channels = ((format >> 2) & 7) as u16;
            let sample_rate = (format >> 5) & 0x03ff_ffff;
            if channels == 0 || sample_rate == 0 || samples.is_empty() {
                return Err(invalid(
                    format_err_at,
                    "invalid WBND track format or length",
                ));
            }
            let name = if names.is_empty() {
                None
            } else {
                let name = fixed_name(&names[i * name_stride..(i + 1) * name_stride]);
                (!name.is_empty()).then(|| name.to_owned())
            };
            tracks.push(Track {
                name,
                channels,
                sample_rate,
                format,
                offset: data_offset + offset,
                data: samples,
            });
        }
        Ok(Self {
            version,
            name,
            tracks,
        })
    }
}

impl Track<'_> {
    pub fn to_wav(&self) -> Result<Vec<u8>> {
        match self.format & 3 {
            0 => {
                let bits = if self.format >> 31 == 0 { 8 } else { 16 };
                let frame_size = usize::from(self.channels * (bits / 8));
                if !self.data.len().is_multiple_of(frame_size)
                    || self.data.len() > u32::MAX as usize - 37
                {
                    return Err(invalid(self.offset, "invalid WBND PCM track length"));
                }
                Ok(write_pcm_wav(
                    self.channels,
                    self.sample_rate,
                    bits,
                    self.data,
                ))
            }
            1 => {
                let pcm = decode_xbox_adpcm(self.data, self.channels).map_err(|err| match err {
                    ParseError::InvalidData { offset, message } => {
                        invalid(self.offset + offset as usize, message)
                    }
                    other => other,
                })?;
                Ok(write_pcm_wav(self.channels, self.sample_rate, 16, &pcm))
            }
            tag => Err(ParseError::Unsupported(format!(
                "unsupported WBND codec {tag}"
            ))),
        }
    }
}

/// Cue indexes in original Xbox sound banks point to sound records, which in
/// turn reference a track and wave bank. The wave bank index matters for shared
/// companions such as UC1's Everything.xsb.
pub struct SoundBank<'a> {
    pub version: u16,
    pub name: &'a str,
    bytes: &'a [u8],
    cue_indexes: &'a [u8],
    cue_index_size: usize,
    sounds: &'a [u8],
    wave_banks: &'a [u8],
}

impl<'a> SoundBank<'a> {
    pub fn parse(bytes: &'a [u8]) -> Result<Self> {
        if !bytes.starts_with(b"SDBK") {
            return Err(invalid(0, "expected XACT SDBK magic"));
        }
        let version = u16_at(bytes, 4)?;
        let (header_size, cue_index_size, counts, bank_count) = match version {
            5 => (0x30, 16, 0x1a, 0x1e),
            6..=8 => (0x34, 16, 0x1c, 0x22),
            9..=11 => (0x38, 20, 0x1c, 0x22),
            _ => return Err(invalid(4, format!("unsupported SDBK version {version}"))),
        };
        let sound_size = usize::from(u16_at(bytes, counts)?) * 20;
        let cue_size = usize::from(u16_at(bytes, counts + 2)?) * cue_index_size;
        let wave_offset = u32_at(bytes, 8)? as usize;
        let wave_size = usize::from(u16_at(bytes, bank_count)?) * 16;
        if wave_offset < header_size + cue_size + sound_size {
            return Err(invalid(8, "SDBK wave bank table overlaps cue records"));
        }
        Ok(Self {
            version,
            name: fixed_name(slice(bytes, header_size - 16, 16)?),
            bytes,
            cue_indexes: slice(bytes, header_size, cue_size)?,
            cue_index_size,
            sounds: slice(bytes, header_size + cue_size, sound_size)?,
            wave_banks: slice(bytes, wave_offset, wave_size)?,
        })
    }

    pub fn cue_count(&self) -> usize {
        self.cue_indexes.len() / self.cue_index_size
    }

    pub fn wave_cues(&self, bank_name: &str, track_count: usize) -> Vec<(usize, &'a str)> {
        let Some(bank) = self.wave_banks.as_chunks::<16>().0.iter().position(|name| {
            let name = fixed_name(name);
            !name.is_empty()
                && (name.eq_ignore_ascii_case(bank_name)
                    || (name.len() == 15
                        && bank_name
                            .get(..15)
                            .is_some_and(|prefix| name.eq_ignore_ascii_case(prefix))))
        }) else {
            return Vec::new();
        };
        const MAX_CUE_VISITS: usize = 262_144;
        let mut cues = Vec::new();
        let mut visits = 0usize;
        for index in self.cue_indexes.chunks_exact(self.cue_index_size) {
            if visits >= MAX_CUE_VISITS {
                break;
            }
            let name_at = u32_at(index, 4).unwrap_or(0) as usize;
            let Some(name_bytes) = self.bytes.get(name_at..) else {
                continue;
            };
            let Some(end) = name_bytes.iter().take(256).position(|&byte| byte == 0) else {
                continue;
            };
            let name = fixed_name(&name_bytes[..end]);
            if name.is_empty() || name_at == 0 {
                continue;
            }
            let mut add_track = |reference: &[u8]| {
                if visits >= MAX_CUE_VISITS {
                    return;
                }
                visits += 1;
                if let (Ok(track), Ok(wave_bank)) = (u16_at(reference, 0), u16_at(reference, 2)) {
                    let track = usize::from(track);
                    if usize::from(wave_bank) == bank && track < track_count {
                        cues.push((track, name));
                    }
                }
            };
            let sound = u16_at(index, 2).unwrap_or(u16::MAX);
            if sound & 0x8000 == 0 {
                self.visit_sound(sound, &mut add_track);
            } else if let Ok(offset) = u32_at(index, 8) {
                for choice in self.variants(offset as usize) {
                    if let Ok(sound) = u16_at(choice, 0) {
                        self.visit_sound(sound, &mut add_track);
                    }
                }
            }
        }
        cues
    }

    fn visit_sound(&self, sound: u16, mut visit: impl FnMut(&[u8])) {
        let Ok(record) = slice(self.sounds, usize::from(sound) * 20, 20) else {
            return;
        };
        let target = u32_at(record, 0).unwrap_or(0) as usize;
        if record[11] & 0x10 != 0 {
            self.variants(target).for_each(visit);
        } else if record[11] & 0x08 != 0 {
            visit(record);
        } else if let Ok(table) = slice(self.bytes, target, 5) {
            let mut offset = (u32_at(table, 1).unwrap_or(0) & 0x00ff_ffff) as usize;
            for _ in 0..table[0] {
                let Ok(header) = slice(self.bytes, offset, 8) else {
                    break;
                };
                let length = 8 + usize::from(header[4]);
                let Ok(event) = slice(self.bytes, offset, length) else {
                    break;
                };
                if matches!(header[0], 0 | 1) {
                    match header[5] {
                        0 | 0x40 if length >= 12 => visit(&event[8..]),
                        4 | 0x44 if length >= 12 => {
                            if let Ok(at) = u32_at(event, 8) {
                                self.variants(at as usize).for_each(&mut visit);
                            }
                        }
                        _ => {}
                    }
                }
                offset += length;
            }
        }
    }

    fn variants(&self, offset: usize) -> impl Iterator<Item = &'a [u8]> {
        slice(self.bytes, offset, 4)
            .ok()
            .and_then(|header| slice(self.bytes, offset + 4, usize::from(header[0]) * 8).ok())
            .unwrap_or_default()
            .as_chunks::<8>()
            .0
            .iter()
            .map(|chunk| chunk.as_slice())
    }
}

fn fixed_name(bytes: &[u8]) -> &str {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    std::str::from_utf8(&bytes[..end]).unwrap_or("").trim()
}

fn invalid(offset: usize, message: impl Into<String>) -> ParseError {
    ParseError::InvalidData {
        offset: offset as u64,
        message: message.into(),
    }
}

fn slice(bytes: &[u8], offset: usize, len: usize) -> Result<&[u8]> {
    bytes
        .get(offset..)
        .and_then(|rest| rest.get(..len))
        .ok_or(ParseError::UnexpectedEof {
            offset: offset as u64,
            needed: len,
            available: bytes.len().saturating_sub(offset),
        })
}

fn u16_at(bytes: &[u8], offset: usize) -> Result<u16> {
    let bytes = slice(bytes, offset, 2)?;
    Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
}

fn u32_at(bytes: &[u8], offset: usize) -> Result<u32> {
    let bytes = slice(bytes, offset, 4)?;
    Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codecs::audio::parse_wav;

    fn put32(bytes: &mut [u8], offset: usize, value: u32) {
        bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn pcm_bank(version: u32) -> Vec<u8> {
        let table = if version == 2 { 76 } else { 80 };
        let data = table + 24;
        let mut bytes = vec![0; data + 4];
        bytes[..4].copy_from_slice(b"WBND");
        for (offset, value) in [
            (4, version),
            (8, 40),
            (12, table as u32 - 40),
            (16, table as u32),
            (20, 24),
            (32, data as u32),
            (36, 4),
            (40, 1),
            (44, 1),
            (64, 24),
            (68, 64),
            (table + 4, (1 << 31) | (22_050 << 5) | (1 << 2)),
            (table + 12, 4),
        ] {
            put32(&mut bytes, offset, value);
        }
        bytes[48..54].copy_from_slice(b"Weapon");
        bytes[data..].copy_from_slice(&[1, 0, 0xff, 0xff]);
        bytes
    }

    #[test]
    fn parses_v2_and_v3_wave_banks_and_wraps_pcm() {
        for version in [2, 3] {
            let bytes = pcm_bank(version);
            let bank = WaveBank::parse(&bytes).unwrap();
            assert_eq!(
                (bank.version, bank.name.as_str(), bank.tracks.len()),
                (version, "Weapon", 1)
            );
            let wav = bank.tracks[0].to_wav().unwrap();
            let info = parse_wav(&wav).unwrap();
            assert_eq!(
                (
                    info.format_tag,
                    info.channels,
                    info.sample_rate,
                    info.bits_per_sample
                ),
                (1, 1, 22_050, 16)
            );
            assert_eq!(&wav[info.data], &[1, 0, 0xff, 0xff]);
        }
    }

    #[test]
    fn rejects_truncated_banks_and_overflowing_counts_and_ranges() {
        let valid = pcm_bank(3);
        for end in 0..valid.len() {
            assert!(
                WaveBank::parse(&valid[..end]).is_err(),
                "accepted truncation at {end}"
            );
        }
        for offset in [44, 80 + 8, 80 + 12] {
            let mut corrupt = valid.clone();
            put32(&mut corrupt, offset, u32::MAX);
            assert!(WaveBank::parse(&corrupt).is_err());
        }
    }

    #[test]
    fn xbox_adpcm_keeps_predictors_interleaves_channels_and_skips_padding() {
        let mut block = [0u8; 72];
        block[..2].copy_from_slice(&100i16.to_le_bytes());
        block[4..6].copy_from_slice(&(-100i16).to_le_bytes());
        block[8] = 0x01;
        block[12] = 0x09;
        block[67] = 0x70;
        block[71] = 0xf0;
        let pcm = decode_xbox_adpcm(&block, 2).unwrap();
        let frames: Vec<_> = pcm
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&s| i16::from_le_bytes(s))
            .collect();
        assert_eq!(frames.len(), 64 * 2);
        assert_eq!(&frames[..6], &[100, -100, 101, -101, 101, -101]);
        assert_eq!(&frames[126..], &[101, -101]);

        assert!(decode_xbox_adpcm(&block[..71], 2).is_err());
        block[2] = 89;
        assert!(decode_xbox_adpcm(&block, 2).is_err());
    }

    #[test]
    fn cue_names_follow_sound_records_and_wave_bank_indexes() {
        for (version, header, stride, counts, bank_count) in
            [(5, 48, 16, 26, 30), (11, 56, 20, 28, 34)]
        {
            let record = header + stride;
            let banks = record + 20;
            let name = banks + 32;
            let mut bytes = vec![0; name + 5];
            bytes[..6].copy_from_slice(&[b'S', b'D', b'B', b'K', version, 0]);
            put32(&mut bytes, 8, banks as u32);
            bytes[counts] = 1;
            bytes[counts + 2] = 1;
            bytes[bank_count] = 2;
            put32(&mut bytes, header + 4, name as u32);
            bytes[record] = 2;
            bytes[record + 2] = 1;
            bytes[record + 11] = 8;
            bytes[banks..banks + 5].copy_from_slice(b"Other");
            bytes[banks + 16..banks + 22].copy_from_slice(b"Weapon");
            bytes[name..].copy_from_slice(b"Fire\0");
            let bank = SoundBank::parse(&bytes).unwrap();
            assert_eq!(bank.wave_cues("weapon", 3), vec![(2, "Fire")]);
            assert!(bank.wave_cues("Other", 3).is_empty());
            assert!(bank.wave_cues("Weapon", 2).is_empty());
        }
    }

    fn compact_bank(
        alignment: u32,
        compact_format: u32,
        entries: &[u32],
        names: &[&str],
        data: &[u8],
    ) -> Vec<u8> {
        let info_offset = 40usize;
        let info_size = 40usize;
        let table_offset = info_offset + info_size;
        let table_size = entries.len() * 4;
        let name_stride = 16usize;
        let names_offset = if names.is_empty() {
            0
        } else {
            table_offset + table_size
        };
        let names_size = names.len() * name_stride;
        let data_offset = table_offset + table_size + names_size;
        let mut bytes = vec![0u8; data_offset + data.len()];
        bytes[..4].copy_from_slice(b"WBND");
        for (offset, value) in [
            (4, 3u32),
            (8, info_offset as u32),
            (12, info_size as u32),
            (16, table_offset as u32),
            (20, table_size as u32),
            (24, names_offset as u32),
            (28, names_size as u32),
            (32, data_offset as u32),
            (36, data.len() as u32),
            (info_offset, 0x20001),
            (info_offset + 4, entries.len() as u32),
            (info_offset + 24, 4),
            (
                info_offset + 28,
                if names.is_empty() {
                    0
                } else {
                    name_stride as u32
                },
            ),
            (info_offset + 32, alignment),
            (info_offset + 36, compact_format),
        ] {
            put32(&mut bytes, offset, value);
        }
        bytes[info_offset + 8..info_offset + 15].copy_from_slice(b"Compact");
        for (i, &entry) in entries.iter().enumerate() {
            put32(&mut bytes, table_offset + i * 4, entry);
        }
        for (i, name) in names.iter().enumerate() {
            let start = names_offset + i * name_stride;
            bytes[start..start + name.len()].copy_from_slice(name.as_bytes());
        }
        bytes[data_offset..].copy_from_slice(data);
        bytes
    }

    #[test]
    fn parses_compact_v3_wave_banks_pcm_adpcm_and_unsupported_codec() {
        // 16-bit stereo PCM at 44100 Hz with alignment 512 and non-zero deviations.
        let pcm_fmt = (1 << 31) | (44_100 << 5) | (2 << 2);
        let mut pcm_data = vec![0xaa; 512 * 3];
        let t0 = [1u8, 0, 2, 0, 3, 0, 4, 0];
        let t1 = [5u8, 0, 6, 0, 7, 0, 8, 0, 9, 0, 10, 0, 11, 0, 12, 0];
        let t2 = [13u8, 0, 14, 0, 15, 0, 16, 0];
        pcm_data[..t0.len()].copy_from_slice(&t0);
        pcm_data[512..512 + t1.len()].copy_from_slice(&t1);
        pcm_data[1024..1024 + t2.len()].copy_from_slice(&t2);
        let entries = [
            (512 - t0.len() as u32) << 21,
            1 | ((512 - t1.len() as u32) << 21),
            2 | ((512 - t2.len() as u32) << 21),
        ];
        let bytes = compact_bank(512, pcm_fmt, &entries, &["One", "Two", "Three"], &pcm_data);
        let bank = WaveBank::parse(&bytes).unwrap();
        assert_eq!(
            (bank.version, bank.name.as_str(), bank.tracks.len()),
            (3, "Compact", 3)
        );
        for (i, expected) in [t0.as_slice(), t1.as_slice(), t2.as_slice()]
            .into_iter()
            .enumerate()
        {
            let wav = bank.tracks[i].to_wav().unwrap();
            let info = parse_wav(&wav).unwrap();
            assert_eq!(
                (
                    info.format_tag,
                    info.channels,
                    info.sample_rate,
                    info.bits_per_sample
                ),
                (1, 2, 44_100, 16)
            );
            assert_eq!(&wav[info.data], expected);
        }
        assert_eq!(bank.tracks[0].name.as_deref(), Some("One"));
        assert_eq!(bank.tracks[1].name.as_deref(), Some("Two"));
        assert_eq!(bank.tracks[2].name.as_deref(), Some("Three"));

        // Mono Xbox ADPCM at 22050 Hz: 36-byte and 72-byte blocks decode to 64 and 128 samples.
        let adpcm_fmt = (22_050 << 5) | (1 << 2) | 1;
        let mut adpcm_data = vec![0u8; 512 * 2];
        adpcm_data[..2].copy_from_slice(&100i16.to_le_bytes());
        adpcm_data[512..514].copy_from_slice(&(-50i16).to_le_bytes());
        let adpcm_entries = [(512 - 36) << 21, 1 | ((512 - 72) << 21)];
        let bytes = compact_bank(512, adpcm_fmt, &adpcm_entries, &[], &adpcm_data);
        let bank = WaveBank::parse(&bytes).unwrap();
        assert_eq!(bank.tracks.len(), 2);
        for (idx, expected_samples) in [(0, 64usize), (1, 128usize)] {
            let wav = bank.tracks[idx].to_wav().unwrap();
            let info = parse_wav(&wav).unwrap();
            assert_eq!(
                (
                    info.format_tag,
                    info.channels,
                    info.sample_rate,
                    info.bits_per_sample
                ),
                (1, 1, 22_050, 16)
            );
            assert_eq!(wav[info.data].len(), expected_samples * 2);
        }

        // Unknown/proprietary codec (e.g. WMA tag 2) returns ParseError::Unsupported.
        let wma_fmt = (1 << 31) | (44_100 << 5) | (2 << 2) | 2;
        let bytes = compact_bank(512, wma_fmt, &[0], &[], &[0u8; 512]);
        let bank = WaveBank::parse(&bytes).unwrap();
        assert!(matches!(
            bank.tracks[0].to_wav(),
            Err(ParseError::Unsupported(msg)) if msg.contains("unsupported WBND codec 2")
        ));
    }

    #[test]
    fn rejects_malformed_compact_wave_banks() {
        let fmt = (1 << 31) | (22_050 << 5) | (1 << 2);
        let data = vec![0u8; 1024];

        // Zero alignment.
        assert!(WaveBank::parse(&compact_bank(0, fmt, &[0], &[], &data)).is_err());

        // Descending offsets (track 1 starts before track 0).
        assert!(WaveBank::parse(&compact_bank(512, fmt, &[1, 0], &[], &data)).is_err());

        // Deviation exceeds span (513 > 512).
        assert!(WaveBank::parse(&compact_bank(512, fmt, &[513 << 21, 1], &[], &data)).is_err());

        // Deviation equals span (zero-length track).
        assert!(WaveBank::parse(&compact_bank(512, fmt, &[512 << 21, 1], &[], &data)).is_err());

        // Huge offset_units * alignment (overflows on 32-bit, out-of-bounds on 64-bit).
        assert!(
            WaveBank::parse(&compact_bank(u32::MAX, fmt, &[0x001f_ffff], &[], &data,)).is_err()
        );

        // Truncated info section (< 40 bytes).
        let mut short_info = compact_bank(512, fmt, &[0], &[], &data);
        put32(&mut short_info, 12, 36);
        assert!(WaveBank::parse(&short_info).is_err());

        // Wrong entry stride (< 4 bytes).
        let mut bad_stride = compact_bank(512, fmt, &[0], &[], &data);
        put32(&mut bad_stride, 40 + 24, 3);
        assert!(WaveBank::parse(&bad_stride).is_err());

        // Invalid compact format (0 channels / 0 sample rate) points at info_offset + 36 (76).
        let bad_channels = 22_050 << 5;
        assert!(matches!(
            WaveBank::parse(&compact_bank(512, bad_channels, &[0], &[], &data)),
            Err(ParseError::InvalidData { offset: 76, .. })
        ));
        let bad_rate = 1 << 2;
        assert!(matches!(
            WaveBank::parse(&compact_bank(512, bad_rate, &[0], &[], &data)),
            Err(ParseError::InvalidData { offset: 76, .. })
        ));
    }

    #[test]
    fn parses_compact_v3_2048_align_8bit_pcm_stereo_adpcm_and_max_deviation() {
        // 2048-byte alignment, 8-bit mono PCM, and maximum 11-bit deviation (0x7ff = 2047).
        let pcm8_fmt = (11_025 << 5) | (1 << 2);
        let mut pcm8_data = vec![0x55u8; 2048 * 2];
        pcm8_data[0] = 0x80;
        pcm8_data[2048] = 0x90;
        let entries = [0x7ff << 21, 1 | (0x7ff << 21)];
        let pcm8_bank = compact_bank(2048, pcm8_fmt, &entries, &[], &pcm8_data);
        let bank = WaveBank::parse(&pcm8_bank).unwrap();
        assert_eq!(bank.tracks.len(), 2);
        for (idx, expected) in [(0, &[0x80u8][..]), (1, &[0x90u8][..])] {
            let wav = bank.tracks[idx].to_wav().unwrap();
            let info = parse_wav(&wav).unwrap();
            assert_eq!(
                (
                    info.format_tag,
                    info.channels,
                    info.sample_rate,
                    info.bits_per_sample
                ),
                (1, 1, 11_025, 8)
            );
            assert_eq!(&wav[info.data], expected);
        }

        // Stereo Xbox ADPCM (72-byte block -> 64 stereo frames -> 256 bytes of 16-bit PCM).
        let stereo_adpcm_fmt = (48_000 << 5) | (2 << 2) | 1;
        let mut stereo_data = vec![0u8; 2048];
        stereo_data[..2].copy_from_slice(&120i16.to_le_bytes());
        stereo_data[4..6].copy_from_slice(&(-120i16).to_le_bytes());
        let stereo_entries = [(2048 - 72) << 21];
        let stereo_bank = compact_bank(2048, stereo_adpcm_fmt, &stereo_entries, &[], &stereo_data);
        let bank = WaveBank::parse(&stereo_bank).unwrap();
        let wav = bank.tracks[0].to_wav().unwrap();
        let info = parse_wav(&wav).unwrap();
        assert_eq!(
            (
                info.format_tag,
                info.channels,
                info.sample_rate,
                info.bits_per_sample
            ),
            (1, 2, 48_000, 16)
        );
        assert_eq!(wav[info.data].len(), 64 * 2 * 2);
    }
}
