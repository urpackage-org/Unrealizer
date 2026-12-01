//! Audio codecs: RIFF WAVE parsing/writing and Ogg Vorbis → PCM decoding.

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
        let frame = (self.channels as usize * self.bits_per_sample as usize / 8).max(1);
        (self.data.len() / frame) as f64 / self.sample_rate.max(1) as f64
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
        pos = body + size + (size & 1);
    }
    Err(bad("WAV has no data chunk"))
}

/// A canonical 44-byte-header PCM WAV.
pub fn write_pcm_wav(channels: u16, sample_rate: u32, bits: u16, samples: &[u8]) -> Vec<u8> {
    let block_align = channels * bits / 8;
    let mut out = Vec::with_capacity(44 + samples.len() + 1);
    out.extend(b"RIFF");
    out.extend((36 + samples.len() as u32 + (samples.len() as u32 & 1)).to_le_bytes());
    out.extend(b"WAVEfmt ");
    out.extend(16u32.to_le_bytes());
    out.extend(1u16.to_le_bytes());
    out.extend(channels.to_le_bytes());
    out.extend(sample_rate.to_le_bytes());
    out.extend((sample_rate * block_align as u32).to_le_bytes());
    out.extend(block_align.to_le_bytes());
    out.extend(bits.to_le_bytes());
    out.extend(b"data");
    out.extend((samples.len() as u32).to_le_bytes());
    out.extend_from_slice(samples);
    if samples.len() & 1 == 1 {
        out.push(0);
    }
    out
}

/// Decode an Ogg Vorbis stream to a 16-bit PCM WAV.
pub fn ogg_vorbis_to_wav(bytes: &[u8]) -> Result<Vec<u8>> {
    let err = |e: lewton::VorbisError| bad(format!("Ogg Vorbis decode failed: {e}"));
    let mut reader =
        lewton::inside_ogg::OggStreamReader::new(std::io::Cursor::new(bytes)).map_err(err)?;
    let channels = reader.ident_hdr.audio_channels as u16;
    let sample_rate = reader.ident_hdr.audio_sample_rate;
    let mut pcm = Vec::new();
    while let Some(packet) = reader.read_dec_packet_itl().map_err(err)? {
        pcm.extend(packet.iter().flat_map(|s| s.to_le_bytes()));
    }
    Ok(write_pcm_wav(channels, sample_rate, 16, &pcm))
}

/// The sound as a WAV file: WAV passes through, Ogg Vorbis is decoded.
/// Tracker modules and unknown payloads need an external renderer.
pub fn to_wav(sound: &IrSound) -> Result<Vec<u8>> {
    match sound.format {
        AudioFormat::Wav => Ok(sound.data.clone()),
        AudioFormat::Ogg => ogg_vorbis_to_wav(&sound.data),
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
}
