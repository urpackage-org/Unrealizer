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
    /// UE2 `UTexture.bMasked` (alpha-tested cutout).
    pub masked: bool,
    /// UE2 `UTexture.bAlphaTexture` (alpha-blended).
    pub alpha_texture: bool,
    /// UE2 `UTexture.bTwoSided`.
    pub two_sided: bool,
}

impl IrTexture {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            width: 0,
            height: 0,
            mips: Vec::new(),
            srgb: true,
            masked: false,
            alpha_texture: false,
            two_sided: false,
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

    /// An Unreal (DirectX, Y-down) tangent-space normal map in glTF's
    /// convention: green flipped, linear, and Z rebuilt from X/Y when the
    /// source stores only two channels (blue empty, as in BC5/3Dc maps).
    /// Only the base mip is kept.
    pub fn to_gltf_normal(&self) -> Option<IrTexture> {
        let base = self.base()?;
        let two_channel = base.pixels.chunks_exact(4).all(|p| p[2] == 0);
        let pixels = base
            .pixels
            .chunks_exact(4)
            .flat_map(|p| {
                let z = if two_channel {
                    let x = p[0] as f32 / 127.5 - 1.0;
                    let y = p[1] as f32 / 127.5 - 1.0;
                    let z = (1.0 - x * x - y * y).max(0.0).sqrt();
                    ((z + 1.0) * 127.5).round() as u8
                } else {
                    p[2]
                };
                [p[0], 255 - p[1], z, 255]
            })
            .collect();
        let mut out = IrTexture::new(self.name.clone());
        out.srgb = false;
        out.push_mip(IrTextureMip::new(base.width, base.height, pixels).ok()?)
            .ok()?;
        Some(out)
    }

    pub fn base(&self) -> Option<&IrTextureMip> {
        self.mips.first()
    }

    /// A glTF emissive map from a UE3 emissive texture. Character materials
    /// often pack masks in the channels (UT3's Corrupt and Necris skins keep
    /// the glow in red and other masks in green and blue): then red is the
    /// glow mask and the colour comes from `diffuse`. A plain colour texture
    /// is kept as it is. `None` when nothing glows. Only the base mip is kept.
    pub fn ue3_glow(&self, diffuse: Option<&IrTexture>) -> Option<IrTexture> {
        let base = self.base()?;
        if !base
            .pixels
            .chunks_exact(4)
            .any(|p| p[0].max(p[1]).max(p[2]) > 8)
        {
            return None;
        }
        let mut out = IrTexture::new(format!("{}_Glow", self.name));
        if !channels_packed(&base.pixels) {
            let pixels = base
                .pixels
                .chunks_exact(4)
                .flat_map(|p| [p[0], p[1], p[2], 255])
                .collect();
            out.push_mip(IrTextureMip::new(base.width, base.height, pixels).ok()?)
                .ok()?;
            return Some(out);
        }
        let colour = diffuse.and_then(IrTexture::base);
        let (w, h) = (base.width as usize, base.height as usize);
        let mut pixels = Vec::with_capacity(w * h * 4);
        for y in 0..h {
            for x in 0..w {
                let mask = base.pixels[(y * w + x) * 4] as u32;
                let c = match colour {
                    Some(c) => {
                        let cx = x * c.width as usize / w;
                        let cy = y * c.height as usize / h;
                        let i = (cy * c.width as usize + cx) * 4;
                        [c.pixels[i], c.pixels[i + 1], c.pixels[i + 2]]
                    }
                    None => [255; 3],
                };
                pixels.extend(c.map(|v| (v as u32 * mask / 255) as u8));
                pixels.push(255);
            }
        }
        out.push_mip(IrTextureMip::new(base.width, base.height, pixels).ok()?)
            .ok()?;
        Some(out)
    }
}

/// Whether green or blue vary on their own, apart from red: separate masks
/// packed into one texture rather than one colour image.
fn channels_packed(pixels: &[u8]) -> bool {
    let n = (pixels.len() / 4) as f64;
    if n < 1.0 {
        return false;
    }
    let mut sum = [0f64; 3];
    let mut sq = [0f64; 3];
    let mut cross = [0f64; 2];
    for p in pixels.chunks_exact(4) {
        let v = [p[0] as f64, p[1] as f64, p[2] as f64];
        for c in 0..3 {
            sum[c] += v[c];
            sq[c] += v[c] * v[c];
        }
        cross[0] += v[0] * v[1];
        cross[1] += v[0] * v[2];
    }
    let var = |c: usize| (sq[c] / n - (sum[c] / n).powi(2)).max(0.0);
    let var_r = var(0);
    (1..3).any(|c| {
        let var_c = var(c);
        if var_c < 100.0 {
            return false;
        }
        let cov = cross[c - 1] / n - (sum[0] / n) * (sum[c] / n);
        let corr = cov / (var_r * var_c).sqrt().max(1e-9);
        corr < 0.5
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normal_maps_flip_green_and_rebuild_blue_for_two_channel_maps() {
        let mut t = IrTexture::new("T_N");
        t.push_mip(IrTextureMip::new(2, 1, vec![128, 64, 255, 255, 255, 128, 0, 0]).unwrap())
            .unwrap();
        // Blue present in one texel: a three-channel map, blue kept.
        let n = t.to_gltf_normal().unwrap();
        assert!(!n.srgb);
        assert_eq!(&n.base().unwrap().pixels[..4], &[128, 191, 255, 255]);
        let mut two = IrTexture::new("T_N2");
        two.push_mip(IrTextureMip::new(1, 1, vec![128, 128, 0, 0]).unwrap())
            .unwrap();
        // A flat (0, 0) normal rebuilds z = 1.
        assert_eq!(
            two.to_gltf_normal().unwrap().base().unwrap().pixels,
            [128, 127, 255, 255]
        );
    }

    fn tex(name: &str, w: u32, h: u32, px: Vec<u8>) -> IrTexture {
        let mut t = IrTexture::new(name);
        t.push_mip(IrTextureMip::new(w, h, px).unwrap()).unwrap();
        t
    }

    #[test]
    fn packed_ue3_emissive_glows_in_the_skin_colour_under_the_red_mask() {
        // Red is the glow mask; green and blue are unrelated masks.
        let e = tex(
            "E01",
            2,
            2,
            vec![
                255, 0, 200, 255, 0, 255, 0, 255, 0, 0, 255, 255, 0, 200, 0, 255,
            ],
        );
        let d = tex("D01", 1, 1, vec![40, 160, 220, 255]);
        let g = e.ue3_glow(Some(&d)).unwrap();
        assert_eq!(g.name, "E01_Glow");
        let px = &g.base().unwrap().pixels;
        assert_eq!(&px[..4], &[40, 160, 220, 255]);
        assert_eq!(&px[4..8], &[0, 0, 0, 255]);
    }

    #[test]
    fn colour_emissive_is_kept_and_black_is_dropped() {
        let e = tex("Lights", 2, 1, vec![255, 128, 0, 255, 0, 0, 0, 255]);
        let g = e.ue3_glow(None).unwrap();
        assert_eq!(&g.base().unwrap().pixels[..4], &[255, 128, 0, 255]);
        let black = tex("Off", 1, 1, vec![0, 0, 0, 255]);
        assert!(black.ue3_glow(None).is_none());
    }
}
