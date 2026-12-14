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
        if flags & 0x20000 != 0 {
            return Err(invalid(info_offset, "compact WBND entries are unsupported"));
        }
        let count = u32_at(info, 4)? as usize;
        let name = fixed_name(slice(info, 8, 16)?).to_owned();
        let stride = u32_at(info, 24)? as usize;
        if stride < 24 || count == 0 || count > table.len() / stride {
            return Err(invalid(table_offset, "invalid WBND entry size or count"));
        }
        let name_stride = u32_at(info, 28)? as usize;
        if !names.is_empty() && (name_stride == 0 || count > names.len() / name_stride) {
            return Err(invalid(names_offset, "invalid WBND entry name table"));
        }
        let mut tracks = Vec::new();
        for i in 0..count {
            let entry = i * stride;
            let format = u32_at(table, entry + 4)?;
            let offset = u32_at(table, entry + 8)? as usize;
            let length = u32_at(table, entry + 12)? as usize;
            let samples = slice(data, offset, length).map_err(|_| {
                invalid(
                    table_offset + entry + 8,
                    "WBND track lies outside wave data",
                )
            })?;
            let channels = ((format >> 2) & 7) as u16;
            let sample_rate = (format >> 5) & 0x03ff_ffff;
            if channels == 0 || sample_rate == 0 || samples.is_empty() {
                return Err(invalid(
                    table_offset + entry + 4,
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
            tag => Err(invalid(
                self.offset,
                format!("unsupported WBND codec {tag}"),
            )),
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
}
