//! Extract embedded PCM from UE1/UE2 `.uax` sound exports.

use crate::error::{ParseError, Result};
use crate::ir::sound::IrSound;
use crate::package::{ExportEntry, Package};

/// Find a RIFF WAVE payload inside an export's serial bytes.
pub fn read_sound(_pkg: &Package, export: &ExportEntry, data: &[u8]) -> Result<IrSound> {
    let start = export.serial_offset.max(0) as usize;
    let end = start.saturating_add(export.serial_size.max(0) as usize);
    let slice = data
        .get(start..end.min(data.len()))
        .ok_or(ParseError::UnexpectedEof {
            offset: start as u64,
            needed: export.serial_size.max(0) as usize,
            available: data.len().saturating_sub(start),
        })?;
    let wav = extract_riff(slice).ok_or_else(|| ParseError::InvalidData {
        offset: start as u64,
        message: format!("export {} has no RIFF WAVE payload", export.object_name),
    })?;
    Ok(IrSound::new(export.object_name.clone(), wav))
}

pub fn read_first_sound(pkg: &Package, data: &[u8]) -> Result<IrSound> {
    for e in &pkg.exports {
        if let Ok(s) = read_sound(pkg, e, data) {
            return Ok(s);
        }
    }
    Err(ParseError::InvalidData {
        offset: 0,
        message: "no Sound export with a RIFF WAVE payload".into(),
    })
}

fn extract_riff(bytes: &[u8]) -> Option<Vec<u8>> {
    let start = bytes.windows(4).position(|w| w == b"RIFF")?;
    if start + 8 > bytes.len() {
        return None;
    }
    let size = u32::from_le_bytes(bytes[start + 4..start + 8].try_into().ok()?) as usize;
    let end = start.checked_add(8)?.checked_add(size)?;
    if end > bytes.len() || &bytes[start + 8..start + 12] != b"WAVE" {
        return None;
    }
    Some(bytes[start..end].to_vec())
}
