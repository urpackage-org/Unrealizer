//! PCM sound IR. Source codecs are decoded to WAV bytes before conversion.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IrSound {
    pub name: String,
    /// RIFF WAVE bytes.
    pub wav: Vec<u8>,
}

impl IrSound {
    pub fn new(name: impl Into<String>, wav: Vec<u8>) -> Self {
        IrSound {
            name: name.into(),
            wav,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackerFormat {
    It,
    S3m,
    Xm,
    Mod,
    Unknown,
}

impl TrackerFormat {
    pub fn detect(data: &[u8]) -> Self {
        let it = data.windows(4).position(|w| w == b"IMPM");
        let s3m = data.windows(4).position(|w| w == b"SCRM");
        let xm = data.windows(17).position(|w| w == b"Extended Module:");
        let first = [
            (it, TrackerFormat::It),
            (s3m, TrackerFormat::S3m),
            (xm, TrackerFormat::Xm),
        ]
        .into_iter()
        .filter_map(|(pos, kind)| pos.map(|p| (p, kind)))
        .min_by_key(|(p, _)| *p);
        first.map(|(_, k)| k).unwrap_or(TrackerFormat::Unknown)
    }
}
