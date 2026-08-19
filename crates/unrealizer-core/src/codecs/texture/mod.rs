//! Texture codecs. Each codec decodes a source payload to tightly-packed
//! RGBA8; encoders are added as target-format serialization needs them.

pub mod dxt;
pub mod p8;

use crate::error::{ParseError, Result};
use dxt::{decode_dxt1, decode_dxt3, decode_dxt5};
pub use p8::decode_p8;

/// Unreal `ETextureFormat` ids shared by UE1-3 (`TEXF_*`).
pub const TEXF_P8: u8 = 0;
pub const TEXF_RGB8: u8 = 1;
pub const TEXF_RGBA8: u8 = 2;
pub const TEXF_DXT1: u8 = 3;
pub const TEXF_DXT3: u8 = 4;
pub const TEXF_DXT5: u8 = 5;

/// Decode one texture payload of Unreal format `format` to tightly-packed
/// RGBA8. `palette` is required for `TEXF_P8` and ignored otherwise.
pub fn decode_texture_data(
    format: u8,
    data: &[u8],
    width: usize,
    height: usize,
    palette: Option<&[[u8; 4]]>,
) -> Result<Vec<u8>> {
    match format {
        TEXF_P8 => {
            let palette = palette.ok_or_else(|| ParseError::InvalidData {
                offset: 0,
                message: "P8 texture has no palette".into(),
            })?;
            decode_p8(data, palette, width, height)
        }
        // Raw 24/32-bit RGB(A) (UE1 TEXF_RGB8/RGBA8).
        TEXF_RGB8 => decode_rgb8(data, width, height),
        TEXF_RGBA8 => decode_rgba8(data, width, height),
        TEXF_DXT1 => decode_dxt1(data, width, height),
        TEXF_DXT3 => decode_dxt3(data, width, height),
        TEXF_DXT5 => decode_dxt5(data, width, height),
        other => Err(ParseError::Unsupported(format!(
            "texture format {other} is not implemented"
        ))),
    }
}

/// Expand tightly-packed 24-bit RGB to RGBA8.
fn decode_rgb8(data: &[u8], width: usize, height: usize) -> Result<Vec<u8>> {
    let pixel_count = width
        .checked_mul(height)
        .ok_or(ParseError::InvalidData {
            offset: 0,
            message: "texture dimensions overflow".into(),
        })?;
    let needed = pixel_count
        .checked_mul(3)
        .ok_or(ParseError::InvalidData {
            offset: 0,
            message: "texture dimensions overflow".into(),
        })?;
    if data.len() < needed {
        return Err(ParseError::InvalidData {
            offset: 0,
            message: format!(
                "RGB8 data has {} bytes, need {needed} for {width}x{height}",
                data.len()
            ),
        });
    }
    let mut rgba = Vec::with_capacity(pixel_count * 4);
    for px in data[..needed].chunks_exact(3) {
        rgba.extend_from_slice(&[px[0], px[1], px[2], 255]);
    }
    Ok(rgba)
}

/// Copy tightly-packed 32-bit RGBA (validating the length).
fn decode_rgba8(data: &[u8], width: usize, height: usize) -> Result<Vec<u8>> {
    let needed = width
        .checked_mul(height)
        .and_then(|n| n.checked_mul(4))
        .ok_or(ParseError::InvalidData {
            offset: 0,
            message: "texture dimensions overflow".into(),
        })?;
    if data.len() < needed {
        return Err(ParseError::InvalidData {
            offset: 0,
            message: format!(
                "RGBA8 data has {} bytes, need {needed} for {width}x{height}",
                data.len()
            ),
        });
    }
    Ok(data[..needed].to_vec())
}
