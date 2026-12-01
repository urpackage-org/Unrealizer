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
    /// Ogg stream (UE2/UE3 compressed PC data, UE4/5 "OGG" cooked data).
    Ogg,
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
    /// Anything else, kept as raw bytes (console XMA/MSF, Bink Audio, ...).
    Unknown,
}

impl AudioFormat {
    /// Detect the container from the start of `data`.
    pub fn detect(data: &[u8]) -> Self {
        let at = |off: usize, magic: &[u8]| data.get(off..off + magic.len()) == Some(magic);
        if at(0, b"RIFF") && at(8, b"WAVE") {
            AudioFormat::Wav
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
            AudioFormat::It => "it",
            AudioFormat::S3m => "s3m",
            AudioFormat::Xm => "xm",
            AudioFormat::Mod => "mod",
            AudioFormat::Mp3 => "mp3",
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
}

impl IrSound {
    pub fn new(name: impl Into<String>, class: impl Into<String>, data: Vec<u8>) -> Self {
        IrSound {
            name: name.into(),
            class: class.into(),
            format: AudioFormat::detect(&data),
            data,
        }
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
    }
}
