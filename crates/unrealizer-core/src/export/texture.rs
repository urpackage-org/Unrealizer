// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Texture export to interchange file formats. PNG and TGA go through the
//! `image` crate; EXR goes through the `exr` crate.
//!
//! EXR export here is a straightforward `u8/255.0` upcast of the RGBA8 IR
//! to `f32`, not true HDR: `codecs::texture`'s BC6H decoder (the one HDR
//! source format this crate reads) already clamps to LDR RGBA8 before
//! the data ever reaches `IrTexture` (see `codecs::texture::block`'s
//! module doc comment), so there's no HDR data left to preserve by the
//! time export runs. Real HDR round-tripping would need a parallel f32 IR
//! path, deferred as follow-up.

use std::io::Cursor;
use std::path::Path;

use exr::prelude::{Image, SpecificChannels, Vec2, WritableImage};
use image::{ImageFormat, RgbaImage};

use crate::error::{ParseError, Result};
use crate::files::write_atomic;
use crate::ir::IrTextureMip;

fn to_rgba_image(mip: &IrTextureMip) -> Result<RgbaImage> {
    RgbaImage::from_raw(mip.width, mip.height, mip.pixels.clone()).ok_or_else(|| {
        ParseError::InvalidData {
            offset: 0,
            message: format!(
                "mip buffer doesn't match its declared {}x{} dimensions",
                mip.width, mip.height
            ),
        }
    })
}

fn write_failed(path: &Path, error: impl std::fmt::Display) -> ParseError {
    ParseError::InvalidData {
        offset: 0,
        message: format!("failed to write {}: {error}", path.display()),
    }
}

/// Encode in memory, then write: a picture that can't be saved must leave an
/// existing file at `path` alone.
fn save_via_image_crate(mip: &IrTextureMip, path: &Path, format: ImageFormat) -> Result<()> {
    let mut encoded = Cursor::new(Vec::new());
    to_rgba_image(mip)?
        .write_to(&mut encoded, format)
        .map_err(|e| write_failed(path, e))?;
    write_atomic(path, encoded.get_ref()).map_err(|e| write_failed(path, e))
}

pub fn save_png(mip: &IrTextureMip, path: &Path) -> Result<()> {
    save_via_image_crate(mip, path, ImageFormat::Png)
}

pub fn save_tga(mip: &IrTextureMip, path: &Path) -> Result<()> {
    save_via_image_crate(mip, path, ImageFormat::Tga)
}

pub fn save_exr(mip: &IrTextureMip, path: &Path) -> Result<()> {
    mip.validate()?;
    let (width, height) = (mip.width as usize, mip.height as usize);
    let channels = SpecificChannels::rgba(|Vec2(x, y): Vec2<usize>| {
        let i = (y * width + x) * 4;
        let px = &mip.pixels[i..i + 4];
        (
            px[0] as f32 / 255.0,
            px[1] as f32 / 255.0,
            px[2] as f32 / 255.0,
            px[3] as f32 / 255.0,
        )
    });
    // `exr`'s own file writer deletes the destination when a write fails.
    let mut encoded = Cursor::new(Vec::new());
    Image::from_channels((width, height), channels)
        .write()
        .to_buffered(&mut encoded)
        .map_err(|e| write_failed(path, e))?;
    write_atomic(path, encoded.get_ref()).map_err(|e| write_failed(path, e))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn checkerboard_mip() -> IrTextureMip {
        let mut rgba = Vec::new();
        for y in 0..4u32 {
            for x in 0..4u32 {
                let on = (x + y) % 2 == 0;
                rgba.extend_from_slice(if on {
                    &[255, 255, 255, 255]
                } else {
                    &[0, 0, 0, 255]
                });
            }
        }
        IrTextureMip::new(4, 4, rgba).unwrap()
    }

    #[test]
    fn exports_png_and_reads_back_identical_pixels() {
        let dir =
            std::env::temp_dir().join(format!("unrealizer-export-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("test.png");

        let mip = checkerboard_mip();
        save_png(&mip, &path).unwrap();

        let loaded = image::open(&path).unwrap().to_rgba8();
        assert_eq!(loaded.into_raw(), mip.pixels);

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn exports_tga_and_reads_back_identical_pixels() {
        let dir =
            std::env::temp_dir().join(format!("unrealizer-export-test-tga-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("test.tga");

        let mip = checkerboard_mip();
        save_tga(&mip, &path).unwrap();

        let loaded = image::open(&path).unwrap().to_rgba8();
        assert_eq!(loaded.into_raw(), mip.pixels);

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn exports_exr_without_error_and_produces_a_nonempty_file() {
        let dir =
            std::env::temp_dir().join(format!("unrealizer-export-test-exr-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("test.exr");

        let mip = checkerboard_mip();
        save_exr(&mip, &path).unwrap();
        assert!(std::fs::metadata(&path).unwrap().len() > 0);

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_failed_save_keeps_the_file_that_was_there() {
        let dir = std::env::temp_dir().join(format!(
            "unrealizer-export-test-keep-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();

        // TGA sides stop at 65535 pixels.
        let tga = dir.join("wide.tga");
        std::fs::write(&tga, b"mine").unwrap();
        let wide = IrTextureMip::new(65_536, 1, vec![0; 65_536 * 4]).unwrap();
        assert!(save_tga(&wide, &tga).is_err());
        assert_eq!(std::fs::read(&tga).unwrap(), b"mine");

        // A read-only EXR must not be deleted.
        let exr = dir.join("locked.exr");
        std::fs::write(&exr, b"mine").unwrap();
        let mut permissions = std::fs::metadata(&exr).unwrap().permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(&exr, permissions).unwrap();
        // Root ignores the read-only flag, so only a failed save is checked.
        if save_exr(&checkerboard_mip(), &exr).is_err() {
            assert_eq!(std::fs::read(&exr).unwrap(), b"mine");
        }

        // No extension still means the format that was asked for.
        let png = dir.join("picture");
        save_png(&checkerboard_mip(), &png).unwrap();
        assert!(std::fs::read(&png).unwrap().starts_with(b"\x89PNG"));

        std::fs::remove_dir_all(&dir).ok();
    }
}
