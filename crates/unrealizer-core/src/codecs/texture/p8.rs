//! P8: Unreal's 8-bit paletted texture format (UE1/UE2). Each pixel is a
//! single byte indexing a 256-entry RGBA palette.

use crate::error::{ParseError, Result};

/// Decode a P8 image to tightly-packed RGBA8. `indices` must contain at
/// least `width * height` bytes; trailing bytes (mip padding) are ignored.
pub fn decode_p8(
    indices: &[u8],
    palette: &[[u8; 4]],
    width: usize,
    height: usize,
) -> Result<Vec<u8>> {
    let pixel_count = width
        .checked_mul(height)
        .ok_or(ParseError::InvalidData {
            offset: 0,
            message: "texture dimensions overflow".into(),
        })?;

    if indices.len() < pixel_count {
        return Err(ParseError::InvalidData {
            offset: 0,
            message: format!(
                "P8 data has {} bytes, need {pixel_count} for {width}x{height}",
                indices.len()
            ),
        });
    }

    let mut rgba = Vec::with_capacity(pixel_count * 4);
    for &index in indices.iter().take(pixel_count) {
        let color = palette
            .get(index as usize)
            .copied()
            .unwrap_or([0, 0, 0, 255]);
        rgba.extend_from_slice(&color);
    }
    Ok(rgba)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_indices_through_palette() {
        let palette = [[10, 20, 30, 40], [255, 0, 0, 255]];
        let indices = [0u8, 1, 0];
        let rgba = decode_p8(&indices, &palette, 3, 1).unwrap();
        assert_eq!(
            rgba,
            vec![10, 20, 30, 40, 255, 0, 0, 255, 10, 20, 30, 40]
        );
    }

    #[test]
    fn out_of_range_index_falls_back_to_black() {
        let rgba = decode_p8(&[5], &[[1, 2, 3, 4]], 1, 1).unwrap();
        assert_eq!(rgba, vec![0, 0, 0, 255]);
    }

    #[test]
    fn truncated_data_errors() {
        assert!(decode_p8(&[0, 1], &[[0, 0, 0, 0]], 4, 1).is_err());
    }
}
