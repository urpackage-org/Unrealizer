// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Sound and music IR: the payload bytes exactly as stored in the package,
//! tagged with the container format detected from their signature.
//!
//! Payloads are kept in their source container (RIFF WAVE, Ogg Vorbis,
//! tracker module) so extraction is lossless; `codecs::audio` decodes to
//! PCM WAV when a target needs it.

/// Container format of a sound or music payload, detected from its bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioFormat {
    /// RIFF WAVE (UE1/UE2 sounds, UE3 raw data, UE4/5 PCM/ADPCM).
    Wav,
    /// Ogg Vorbis stream (UE2/UE3 compressed PC data, UE4/5 "OGG" cooked data).
    Ogg,
    /// Bink Audio 2.0 stream (on-disk bytes `ABEU`, LE FourCC `'UEBA'`, UE5 default).
    Binka,
    /// RAD Audio stream (on-disk bytes `ADAR`, LE FourCC `'RADA'`, UE5.3+).
    Rada,
    /// Opus stream (`OggS` + `OpusHead`, `UEOPUS\0\0`, or `UE4OPUS\0`).
    Opus,
    /// Raw or explicitly tagged UE ADPCM blocks.
    Adpcm,
    /// Impulse Tracker module (`IMPM`).
    It,
    /// Scream Tracker 3 module (`SCRM` at offset 44).
    S3m,
    /// FastTracker 2 module (`Extended Module: `).
    Xm,
    /// ProTracker-style module (`M.K.` and friends at offset 1080).
    Mod,
    /// MPEG audio (`ID3` tag or frame sync).
    Mp3,
    /// Sony MSF console audio stream (PS3 UE3 `SoundNodeWave`).
    Msf,
    /// UE3 Xbox 360 `FXMAInfo` container (`fmt_sz`, `seek_sz`, `data_sz` + XMA2).
    Xma,
    /// Anything else, kept as raw bytes.
    Unknown,
}

fn is_ogg_opus(data: &[u8]) -> bool {
    if data.len() < 27 || &data[0..4] != b"OggS" {
        return false;
    }
    let segments = data[26] as usize;
    let body_start = 27 + segments;
    data.get(body_start..body_start + 8) == Some(b"OpusHead")
}

fn is_ue3_xma2(data: &[u8]) -> bool {
    if data.len() < 56 {
        return false;
    }
    let u32_be = |o: usize| u32::from_be_bytes([data[o], data[o + 1], data[o + 2], data[o + 3]]);
    let fmt_sz = u32_be(0) as usize;
    let seek_sz = u32_be(4) as usize;
    let data_sz = u32_be(8) as usize;
    let Some(total) = 12usize
        .checked_add(fmt_sz)
        .and_then(|n| n.checked_add(seek_sz))
        .and_then(|n| n.checked_add(data_sz))
    else {
        return false;
    };
    (44..=256).contains(&fmt_sz)
        && data_sz > 0
        && total == data.len()
        && matches!(data[12], 3 | 4)
        && data[13] >= 1
}

impl AudioFormat {
    /// Detect the container from the start of `data`.
    pub fn detect(data: &[u8]) -> Self {
        let at = |off: usize, magic: &[u8]| data.get(off..off + magic.len()) == Some(magic);
        if at(0, b"RIFF") && at(8, b"WAVE") {
            AudioFormat::Wav
        } else if at(0, b"ABEU") {
            AudioFormat::Binka
        } else if at(0, b"ADAR") {
            AudioFormat::Rada
        } else if at(0, b"UEOPUS\0\0") || at(0, b"UE4OPUS\0") || is_ogg_opus(data) {
            AudioFormat::Opus
        } else if at(0, b"OggS") {
            AudioFormat::Ogg
        } else if at(0, b"IMPM") {
            AudioFormat::It
        } else if at(44, b"SCRM") {
            AudioFormat::S3m
        } else if at(0, b"Extended Module: ") {
            AudioFormat::Xm
        } else if [b"M.K.", b"M!K!", b"FLT4", b"4CHN", b"6CHN", b"8CHN"]
            .iter()
            .any(|m| at(1080, *m))
        {
            AudioFormat::Mod
        } else if data.len() >= 64 && at(0, b"MSF") && matches!(data[3], 1..=4 | b'C') {
            AudioFormat::Msf
        } else if is_ue3_xma2(data) {
            AudioFormat::Xma
        } else if at(0, b"ID3") || (data.len() > 1 && data[0] == 0xFF && data[1] & 0xE0 == 0xE0) {
            AudioFormat::Mp3
        } else {
            AudioFormat::Unknown
        }
    }

    /// File extension for the payload as stored.
    pub fn extension(self) -> &'static str {
        match self {
            AudioFormat::Wav => "wav",
            AudioFormat::Ogg => "ogg",
            AudioFormat::Binka => "binka",
            AudioFormat::Rada => "rada",
            AudioFormat::Opus => "opus",
            AudioFormat::Adpcm => "adpcm",
            AudioFormat::It => "it",
            AudioFormat::S3m => "s3m",
            AudioFormat::Xm => "xm",
            AudioFormat::Mod => "mod",
            AudioFormat::Mp3 => "mp3",
            AudioFormat::Msf => "msf",
            AudioFormat::Xma => "xma",
            AudioFormat::Unknown => "bin",
        }
    }

    /// Tracker modules (UE1/UE2 `Music`): note data, not sampled audio.
    pub fn is_tracker(self) -> bool {
        matches!(
            self,
            AudioFormat::It | AudioFormat::S3m | AudioFormat::Xm | AudioFormat::Mod
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IrSound {
    pub name: String,
    /// Source class: `Sound`, `Music`, `SoundNodeWave` or `SoundWave`.
    pub class: String,
    /// Detected container of `data`.
    pub format: AudioFormat,
    /// Payload bytes as stored in the package.
    pub data: Vec<u8>,
    /// Optional sample rate hint (used for headerless formats like raw ADPCM).
    pub sample_rate: Option<u32>,
    /// Optional channel count hint (used for headerless formats like raw ADPCM).
    pub channels: Option<u16>,
    /// Optional UE ADPCM layout hint (`Some(true)` = channel-planar,
    /// `Some(false)` = block-interleaved, `None` = infer from header).
    pub adpcm_planar: Option<bool>,
}

impl IrSound {
    pub fn new(name: impl Into<String>, class: impl Into<String>, data: Vec<u8>) -> Self {
        let format = AudioFormat::detect(&data);
        Self::with_format(name, class, format, data)
    }

    pub fn with_format(
        name: impl Into<String>,
        class: impl Into<String>,
        format: AudioFormat,
        data: Vec<u8>,
    ) -> Self {
        IrSound {
            name: name.into(),
            class: class.into(),
            format,
            data,
            sample_rate: None,
            channels: None,
            adpcm_planar: None,
        }
    }

    pub fn with_audio_meta(
        mut self,
        sample_rate: Option<u32>,
        channels: Option<u16>,
        adpcm_planar: Option<bool>,
    ) -> Self {
        self.sample_rate = sample_rate;
        self.channels = channels;
        self.adpcm_planar = adpcm_planar;
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_containers_by_signature() {
        let mut s3m = vec![0u8; 48];
        s3m[44..48].copy_from_slice(b"SCRM");
        assert_eq!(AudioFormat::detect(&s3m), AudioFormat::S3m);
        assert_eq!(AudioFormat::detect(b"IMPMsong"), AudioFormat::It);
        assert_eq!(AudioFormat::detect(b"OggS\0\x02"), AudioFormat::Ogg);
        assert_eq!(
            AudioFormat::detect(b"RIFF\0\0\0\0WAVEfmt "),
            AudioFormat::Wav
        );
        assert_eq!(AudioFormat::detect(b"nothing"), AudioFormat::Unknown);
        assert!(AudioFormat::S3m.is_tracker());
        assert!(!AudioFormat::Ogg.is_tracker());

        let mut msf = vec![0u8; 64];
        msf[..4].copy_from_slice(b"MSF\x02");
        assert_eq!(AudioFormat::detect(&msf), AudioFormat::Msf);
        assert_eq!(AudioFormat::Msf.extension(), "msf");

        let mut xma = vec![0u8; 12 + 44 + 8 + 16];
        xma[0..4].copy_from_slice(&44u32.to_be_bytes());
        xma[4..8].copy_from_slice(&8u32.to_be_bytes());
        xma[8..12].copy_from_slice(&16u32.to_be_bytes());
        xma[12] = 4;
        xma[13] = 1;
        assert_eq!(AudioFormat::detect(&xma), AudioFormat::Xma);
        assert_eq!(AudioFormat::Xma.extension(), "xma");
    }
}
