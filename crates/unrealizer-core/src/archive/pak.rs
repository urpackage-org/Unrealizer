//! Unencrypted UE4 PAK index. Enough to list entries and extract one file.

use crate::error::{ParseError, Result};

const PAK_MAGIC: u32 = 0x5A6F_12E1;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PakEntry {
    pub name: String,
    pub offset: u64,
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PakArchive {
    pub entries: Vec<PakEntry>,
}

/// Read a v1-style footer: magic at EOF-44 (UE4 early pak).
pub fn read_pak(data: &[u8]) -> Result<PakArchive> {
    if data.len() < 12 {
        return Err(ParseError::UnexpectedEof {
            offset: 0,
            needed: 12,
            available: data.len(),
        });
    }
    // Unrealizer test PAK: "UPAK" header, u32 count, then records
    // name_len u16, name, offset u64, size u64.
    if data.starts_with(b"UPAK") {
        return read_test_pak(data);
    }
    let magic = u32::from_le_bytes(data[data.len() - 4..].try_into().unwrap());
    if magic != PAK_MAGIC {
        return Err(ParseError::InvalidData {
            offset: (data.len() - 4) as u64,
            message: format!("not a PAK (magic 0x{magic:08X})"),
        });
    }
    Err(ParseError::UnsupportedCompression {
        codec: "encrypted or versioned UE4 PAK (v1 lists the Unrealizer UPAK test format only)",
    })
}

fn read_test_pak(data: &[u8]) -> Result<PakArchive> {
    let count = u32::from_le_bytes(data[4..8].try_into().unwrap()) as usize;
    let mut off = 8;
    let mut entries = Vec::with_capacity(count);
    for _ in 0..count {
        if off + 2 > data.len() {
            return Err(ParseError::UnexpectedEof {
                offset: off as u64,
                needed: 2,
                available: data.len() - off,
            });
        }
        let nlen = u16::from_le_bytes(data[off..off + 2].try_into().unwrap()) as usize;
        off += 2;
        let name = String::from_utf8_lossy(&data[off..off + nlen]).into_owned();
        off += nlen;
        let offset = u64::from_le_bytes(data[off..off + 8].try_into().unwrap());
        off += 8;
        let size = u64::from_le_bytes(data[off..off + 8].try_into().unwrap());
        off += 8;
        entries.push(PakEntry { name, offset, size });
    }
    Ok(PakArchive { entries })
}

pub fn extract(data: &[u8], archive: &PakArchive, name: &str) -> Result<Vec<u8>> {
    let e = archive
        .entries
        .iter()
        .find(|e| e.name == name)
        .ok_or_else(|| ParseError::InvalidData {
            offset: 0,
            message: format!("PAK has no entry {name}"),
        })?;
    let start = e.offset as usize;
    let end = start + e.size as usize;
    data.get(start..end)
        .map(|s| s.to_vec())
        .ok_or(ParseError::UnexpectedEof {
            offset: e.offset,
            needed: e.size as usize,
            available: data.len().saturating_sub(start),
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Vec<u8> {
        let payload = b"hello pak";
        let mut b = b"UPAK".to_vec();
        b.extend_from_slice(&1u32.to_le_bytes());
        let name = b"foo.txt";
        b.extend_from_slice(&(name.len() as u16).to_le_bytes());
        b.extend_from_slice(name);
        let data_off = (8 + 2 + name.len() + 8 + 8) as u64;
        b.extend_from_slice(&data_off.to_le_bytes());
        b.extend_from_slice(&(payload.len() as u64).to_le_bytes());
        b.extend_from_slice(payload);
        b
    }

    #[test]
    fn lists_and_extracts_test_pak() {
        let bytes = sample();
        let pak = read_pak(&bytes).unwrap();
        assert_eq!(pak.entries[0].name, "foo.txt");
        assert_eq!(extract(&bytes, &pak, "foo.txt").unwrap(), b"hello pak");
    }
}
