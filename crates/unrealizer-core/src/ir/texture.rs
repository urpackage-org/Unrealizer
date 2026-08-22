//! Texture IR: the canonical form every engine texture reader produces and
//! every exporter/serializer consumes. Textures are decoded to tightly-packed
//! RGBA8 at the reader boundary (per `shared/conversion-rules.md`, source
//! codecs are always decoded before conversion), so the IR never carries
//! engine-specific palettes or block-compressed payloads.

use crate::error::{ParseError, Result};

/// One mip level of a texture, always tightly-packed RGBA8.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IrTextureMip {
    pub width: u32,
    pub height: u32,
    /// `width * height * 4` bytes, RGBA8, row-major top-to-bottom.
    pub pixels: Vec<u8>,
}

impl IrTextureMip {
    /// Build a mip level, validating that the pixel buffer is exactly
    /// `width * height * 4` bytes.
    pub fn new(width: u32, height: u32, pixels: Vec<u8>) -> Result<Self> {
        let mip = Self {
            width,
            height,
            pixels,
        };
        mip.validate()?;
        Ok(mip)
    }

    pub fn pixel_count(&self) -> usize {
        self.width as usize * self.height as usize
    }

    pub fn validate(&self) -> Result<()> {
        let expected = self
            .pixel_count()
            .checked_mul(4)
            .ok_or(ParseError::InvalidData {
                offset: 0,
                message: "texture dimensions overflow".into(),
            })?;
        if self.pixels.len() != expected {
            return Err(ParseError::InvalidData {
                offset: 0,
                message: format!(
                    "RGBA8 mip {}x{} has {} bytes, expected {expected}",
                    self.width,
                    self.height,
                    self.pixels.len()
                ),
            });
        }
        Ok(())
    }
}

/// A decoded texture and its mip chain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IrTexture {
    pub name: String,
    /// Base (mip 0) dimensions.
    pub width: u32,
    pub height: u32,
    /// Mip levels in descending size order (index 0 = base).
    pub mips: Vec<IrTextureMip>,
    /// Whether the source engine treats this texture's color data as
    /// sRGB-encoded (as opposed to linear, e.g. normal maps).
    pub srgb: bool,
}

impl IrTexture {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            width: 0,
            height: 0,
            mips: Vec::new(),
            srgb: true,
        }
    }

    /// Push a mip level, keeping the base dimensions in sync with mip 0.
    pub fn push_mip(&mut self, mip: IrTextureMip) -> Result<()> {
        mip.validate()?;
        if self.mips.is_empty() {
            self.width = mip.width;
            self.height = mip.height;
        }
        self.mips.push(mip);
        Ok(())
    }

    pub fn base(&self) -> Option<&IrTextureMip> {
        self.mips.first()
    }
}
