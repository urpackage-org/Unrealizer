// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
/// GPU/engine texture formats this crate can decode (and, where noted,
/// encode) to/from RGBA8.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextureFormat {
    /// 8-bit paletted (UE1/2 `TEXF_P8`). Handled separately in `p8.rs`
    /// since it needs a palette, not covered by this enum's dispatch.
    P8,
    /// 8-bit grayscale, replicated to RGB with full alpha.
    G8,
    /// 3 bytes/pixel, no alpha channel (forced to fully opaque).
    Rgb8,
    Rgba8,
    Bgra8,
    /// 16-bit signed normal/offset map (`PF_V8U8`, signed dU/dV).
    V8U8,
    /// 64-bit IEEE-754 binary16 RGBA (`PF_FloatRGBA`), tone-mapped/clamped to RGBA8.
    FloatRgba,
    /// S3TC / BC1-3, decode+encode via `texpresso`.
    Dxt1,
    Dxt3,
    Dxt5,
    /// BC4/5, decode+encode via `texpresso`.
    Bc4,
    Bc5,
    /// BC6H (HDR), decode-only via pure-Rust `codecs::texture::bc6h`
    /// (already tonemapped/clamped to LDR RGBA8 — see `block.rs`).
    Bc6h {
        signed: bool,
    },
    /// BC7, decode-only via `texture2ddecoder`; encoding BC7 well requires
    /// partition/endpoint search this crate doesn't implement (see the
    /// `encode` doc comment in `mod.rs`).
    Bc7,
    Etc1,
    Etc2Rgb,
    Etc2Rgba1,
    Etc2Rgba8,
    Astc {
        block_width: u32,
        block_height: u32,
    },
    Pvrtc2Bpp,
    Pvrtc4Bpp,
}

impl TextureFormat {
    /// Bytes per pixel for the uncompressed formats; `None` for block-
    /// compressed formats (whose per-image size depends on block count and
    /// padding, computed separately).
    pub fn uncompressed_bytes_per_pixel(self) -> Option<usize> {
        match self {
            TextureFormat::G8 => Some(1),
            TextureFormat::V8U8 => Some(2),
            TextureFormat::Rgb8 => Some(3),
            TextureFormat::Rgba8 | TextureFormat::Bgra8 => Some(4),
            TextureFormat::FloatRgba => Some(8),
            _ => None,
        }
    }
}
