// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Texture IR: the canonical form every engine texture reader produces and
//! every exporter/serializer consumes. Textures are decoded to tightly-packed
//! RGBA8 at the reader boundary (source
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

/// Dimensionality / binding kind of an [`IrTexture`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TextureKind {
    #[default]
    Tex2D,
    Cube,
    Array2D,
}

/// A decoded texture and its mip chain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IrTexture {
    pub name: String,
    /// Base (mip 0) dimensions.
    pub width: u32,
    pub height: u32,
    /// Mip levels in descending size order (index 0 = base) for layer/face 0.
    pub mips: Vec<IrTextureMip>,
    /// Texture dimensionality (`Tex2D`, `Cube` with 6 faces, or `Array2D` with N slices).
    pub kind: TextureKind,
    /// Per-layer (face/slice) mip chains; layer 0 mirrors `mips` when populated.
    pub layers: Vec<Vec<IrTextureMip>>,
    /// Whether the source engine treats this texture's color data as
    /// sRGB-encoded (as opposed to linear, e.g. normal maps).
    pub srgb: bool,
    /// UE2 `UTexture.bMasked` (alpha-tested cutout).
    pub masked: bool,
    /// UE2 `UTexture.bAlphaTexture` (alpha-blended).
    pub alpha_texture: bool,
    /// UE2 `UTexture.bTwoSided`.
    pub two_sided: bool,
    /// Size that surface UVs are measured in, when it differs from mip 0.
    /// UE1 S3TC copies (UT99 Disc 2) can be larger than `USize`/`VSize`.
    pub mapping_size: Option<(u32, u32)>,
}

impl IrTexture {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            width: 0,
            height: 0,
            mips: Vec::new(),
            kind: TextureKind::Tex2D,
            layers: Vec::new(),
            srgb: true,
            masked: false,
            alpha_texture: false,
            two_sided: false,
            mapping_size: None,
        }
    }

    /// Push a mip level, keeping the base dimensions in sync with mip 0.
    pub fn push_mip(&mut self, mip: IrTextureMip) -> Result<()> {
        if self.layers.len() > 1 {
            return Err(ParseError::InvalidData {
                offset: 0,
                message: "cannot append 2D mip to multi-layer texture".into(),
            });
        }
        mip.validate()?;
        if self.mips.is_empty() {
            self.width = mip.width;
            self.height = mip.height;
        }
        if self.layers.len() == 1 {
            self.layers[0].push(mip.clone());
        }
        self.mips.push(mip);
        Ok(())
    }

    /// Push one layer (cubemap face or 2D array slice) with its mip chain.
    /// When `layers` is empty, layer 0 is mirrored to `width`, `height`, and `mips`
    /// so single-layer `Tex2D` consumers continue to work unchanged.
    pub fn push_layer(&mut self, mips: Vec<IrTextureMip>) -> Result<()> {
        if mips.is_empty() {
            return Err(ParseError::InvalidData {
                offset: 0,
                message: "cannot push empty mip chain as texture layer".into(),
            });
        }
        for mip in &mips {
            mip.validate()?;
        }
        if self.layers.is_empty() {
            let base = &mips[0];
            self.width = base.width;
            self.height = base.height;
            self.mips = mips.clone();
        }
        self.layers.push(mips);
        Ok(())
    }

    /// Number of layers/faces stored on this texture (1 for a non-empty `Tex2D`).
    pub fn layer_count(&self) -> usize {
        if !self.layers.is_empty() {
            self.layers.len()
        } else {
            usize::from(!self.mips.is_empty())
        }
    }

    /// Mip chain for `layer`, falling back to `mips` for layer 0 when `layers` is empty.
    pub fn layer_mips(&self, layer: usize) -> Option<&[IrTextureMip]> {
        if !self.layers.is_empty() {
            self.layers.get(layer).map(Vec::as_slice)
        } else if layer == 0 && !self.mips.is_empty() {
            Some(&self.mips)
        } else {
            None
        }
    }

    /// Base mip (mip 0) for `layer`.
    pub fn layer_base(&self, layer: usize) -> Option<&IrTextureMip> {
        self.layer_mips(layer)?.first()
    }

    /// An Unreal (DirectX, Y-down) tangent-space normal map in glTF's
    /// convention: green flipped, linear, and Z rebuilt from X/Y when the
    /// source stores only two channels (blue fixed at 0 for BC5 or 255 for V8U8).
    /// Only the base mip is kept.
    pub fn to_gltf_normal(&self) -> Option<IrTexture> {
        let base = self.base()?;
        let texels = base.pixels.as_chunks::<4>().0;
        let two_channel = texels.iter().all(|p| p[2] == 0) || texels.iter().all(|p| p[2] == 255);
        let pixels = texels
            .iter()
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

    /// A glTF emissive map from a UE3 emissive texture. With `red_mask`
    /// (UT3 character materials, which give the glow a colour parameter)
    /// only the red channel glows, as grey; green and blue hold other masks
    /// (reflection) there. Otherwise the texture's colour is kept. `None`
    /// when nothing glows. Only the base mip is kept.
    pub fn ue3_glow(&self, red_mask: bool) -> Option<IrTexture> {
        let base = self.base()?;
        let pixels: Vec<u8> = base
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|p| {
                if red_mask {
                    [p[0], p[0], p[0], 255]
                } else {
                    [p[0], p[1], p[2], 255]
                }
            })
            .collect();
        if !pixels
            .as_chunks::<4>()
            .0
            .iter()
            .any(|p| p[0].max(p[1]).max(p[2]) > 8)
        {
            return None;
        }
        let mut out = IrTexture::new(format!("{}_Glow", self.name));
        out.srgb = self.srgb;
        out.push_mip(IrTextureMip::new(base.width, base.height, pixels).ok()?)
            .ok()?;
        Some(out)
    }
}

/// A reflected environment added on top of a lit surface, as UE2's
/// `Shader.Specular` (a `TexEnvMap` cubemap) times `SpecularityMask.alpha`.
#[derive(Debug, Clone, PartialEq)]
pub struct IrReflection {
    /// The cubemap unwrapped to latitude-longitude (sRGB): `u` follows the
    /// azimuth `atan2(y, x)`, `v` runs from +Z (top) to -Z, Unreal axes.
    pub env: IrTexture,
    /// Reflection strength per texel in R (linear, mesh UVs).
    pub mask: IrTexture,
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
    fn v8u8_normals_rebuild_solid_blue() {
        use crate::codecs::texture::{decode, TextureFormat};

        let px = decode(TextureFormat::V8U8, &[127, 0, 0, 0], 2, 1).unwrap();
        let n = tex("Bump", 2, 1, px).to_gltf_normal().unwrap();
        assert_eq!(
            n.base().unwrap().pixels,
            [255, 127, 128, 255, 128, 127, 255, 255]
        );
    }

    #[test]
    fn ut3_character_glow_is_the_red_mask_only() {
        // Red is the glow mask; green (reflection) and blue are ignored.
        let e = tex("E01", 2, 1, vec![200, 0, 90, 255, 0, 255, 0, 255]);
        let g = e.ue3_glow(true).unwrap();
        assert_eq!(g.name, "E01_Glow");
        let px = &g.base().unwrap().pixels;
        assert_eq!(&px[..4], &[200, 200, 200, 255]);
        assert_eq!(&px[4..8], &[0, 0, 0, 255]);
    }

    #[test]
    fn colour_emissive_is_kept_and_black_is_dropped() {
        let e = tex("Lights", 2, 1, vec![255, 128, 0, 255, 0, 0, 0, 255]);
        let g = e.ue3_glow(false).unwrap();
        assert_eq!(&g.base().unwrap().pixels[..4], &[255, 128, 0, 255]);
        let black = tex("Off", 1, 1, vec![0, 0, 0, 255]);
        assert!(black.ue3_glow(false).is_none());
    }

    #[test]
    fn layer_helpers_sync_layer_zero_and_preserve_tex2d_compat() {
        let mut tex2d = tex("Flat", 1, 1, vec![10, 20, 30, 255]);
        assert_eq!(tex2d.kind, TextureKind::Tex2D);
        assert_eq!(tex2d.layer_count(), 1);
        assert_eq!(tex2d.layer_base(0).unwrap().pixels, vec![10, 20, 30, 255]);
        assert!(tex2d.layer_mips(1).is_none());
        assert!(tex2d.layer_base(1).is_none());
        tex2d.kind = TextureKind::Tex2D;

        let mut cube = IrTexture::new("EnvCube");
        cube.kind = TextureKind::Cube;
        assert_eq!(cube.layer_count(), 0);
        for face in 0..6u8 {
            let m0 = IrTextureMip::new(2, 2, vec![face; 16]).unwrap();
            let m1 = IrTextureMip::new(1, 1, vec![face; 4]).unwrap();
            cube.push_layer(vec![m0, m1]).unwrap();
        }
        assert_eq!(cube.width, 2);
        assert_eq!(cube.height, 2);
        assert_eq!(cube.mips.len(), 2);
        assert_eq!(cube.layer_count(), 6);
        assert_eq!(cube.base().unwrap().pixels[0], 0);
        assert_eq!(cube.layer_base(5).unwrap().pixels[0], 5);
        assert_eq!(cube.layer_mips(3).unwrap().len(), 2);
    }

    #[test]
    fn push_layer_and_push_mip_enforce_layer_invariants() {
        let mut t = IrTexture::new("BadEmpty");
        assert!(matches!(
            t.push_layer(Vec::new()),
            Err(ParseError::InvalidData { .. })
        ));

        let m0 = IrTextureMip::new(2, 2, vec![1; 16]).unwrap();
        let m1 = IrTextureMip::new(1, 1, vec![2; 4]).unwrap();
        t.push_layer(vec![m0]).unwrap();
        t.push_mip(m1).unwrap();
        assert_eq!(t.mips.len(), 2);
        assert_eq!(t.layer_mips(0).unwrap().len(), 2);
        assert_eq!(t.layer_mips(0).unwrap()[1].pixels, vec![2, 2, 2, 2]);

        let m_layer2 = IrTextureMip::new(2, 2, vec![3; 16]).unwrap();
        t.push_layer(vec![m_layer2]).unwrap();
        let m_extra = IrTextureMip::new(1, 1, vec![4; 4]).unwrap();
        assert!(matches!(
            t.push_mip(m_extra),
            Err(ParseError::InvalidData { .. })
        ));
    }
}
