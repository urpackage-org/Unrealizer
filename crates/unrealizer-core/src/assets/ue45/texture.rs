// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Cooked UE4/UE5 `Texture2D` (CUE4Parse `UTexture.cs`, `UTexture2D.cs`,
//! `FTexturePlatformData.cs`, `FTexture2DMipMap.cs`).
//!
//! Mips whose bytes live in a `.ubulk` we were not given are skipped, so a
//! texture still exports at the largest size that is present.

use super::bulk::{read_bulk, read_bulk_inflated, BulkFiles};
use super::props::Props;
use super::props::{skip_object_guid, Ctx};
use crate::assets::ue4::texture::{expected_mip_bytes, format_from_pixel_format_string};
use crate::binary::BinaryReader;
use crate::codecs::texture::{self, TextureFormat};
use crate::error::{ParseError, Result};
use crate::ir::{IrTexture, IrTextureMip};
use crate::package::primitives::read_fstring_fixed;
use crate::package::{ExportEntry, Package};

const MAX_CPU_COPY_BYTES: i64 = 256 * 1024 * 1024;

struct CpuCopy<'a> {
    width: i32,
    height: i32,
    format: Option<TextureFormat>,
    data: &'a [u8],
}

/// Map `EPixelFormat` enum byte indices (CUE4Parse `EPixelFormat.cs`) to
/// [`TextureFormat`].
fn epixel_format_from_u8(v: u8) -> Option<TextureFormat> {
    match v {
        2 => Some(TextureFormat::Bgra8),      // PF_B8G8R8A8
        3 => Some(TextureFormat::G8),         // PF_G8
        5 => Some(TextureFormat::Dxt1),       // PF_DXT1
        6 => Some(TextureFormat::Dxt3),       // PF_DXT3
        7 => Some(TextureFormat::Dxt5),       // PF_DXT5
        10 => Some(TextureFormat::FloatRgba), // PF_FloatRGBA
        23 => Some(TextureFormat::Bc5),       // PF_BC5
        24 => Some(TextureFormat::V8U8),      // PF_V8U8
        37 => Some(TextureFormat::Rgba8),     // PF_R8G8B8A8
        39 => Some(TextureFormat::Bc4),       // PF_BC4
        45 => Some(TextureFormat::Etc1),      // PF_ETC1
        46 => Some(TextureFormat::Etc2Rgb),   // PF_ETC2_RGB
        47 => Some(TextureFormat::Etc2Rgba8), // PF_ETC2_RGBA
        56 => Some(TextureFormat::Bc7),       // PF_BC7
        _ => None,
    }
}

/// Read UE5.4+ `FTexturePlatformData::CPUCopy` (`FSharedImage`):
/// `SizeX: i32`, `SizeY: i32`, `SizeZ: i32`, `Format: EPixelFormat(u8)`,
/// `GammaSpace: u8`, `Size: i64`, `Data: [u8; Size]`.
fn read_shared_image<'a>(r: &mut BinaryReader<'a>) -> Result<CpuCopy<'a>> {
    let width = r.read_i32()?;
    let height = r.read_i32()?;
    let _size_z = r.read_i32()?;
    let fmt_byte = r.read_u8()?;
    let _gamma_space = r.read_u8()?;
    let len_pos = r.position();
    let raw_len = r.read_i64()?;
    if !(0..=MAX_CPU_COPY_BYTES).contains(&raw_len) {
        return Err(ParseError::InvalidData {
            offset: len_pos,
            message: format!("implausible FSharedImage byte length {raw_len}"),
        });
    }
    let data = r.read_bytes(raw_len as usize)?;
    Ok(CpuCopy {
        width,
        height,
        format: epixel_format_from_u8(fmt_byte),
        data,
    })
}

pub fn read_texture(
    pkg: &Package,
    export: &ExportEntry,
    data: &[u8],
    ubulk: Option<&[u8]>,
) -> Result<IrTexture> {
    let ctx = Ctx::new(pkg)?;
    let mut r = BinaryReader::new(data);
    r.seek(export.serial_offset as u64);
    let props = ctx.read_object_props(&mut r, "Texture2D")?;
    skip_object_guid(&mut r)?;
    let files = BulkFiles {
        data,
        ubulk,
        start: pkg.header.bulk_data_start_offset,
        ue4: ctx.ue4,
    };
    let strip = r.read_bytes(2)?; // UTexture FStripDataFlags
                                  // UE4 editor packages: FTextureSource bulk data (the imported source art).
    let source = if ctx.editor_data() && ctx.ue5 == 0 && strip[0] & 1 == 0 {
        read_bulk_inflated(&mut r, &files)?
    } else {
        None
    };
    r.skip(2)?; // UTexture2D FStripDataFlags
    if !r.read_bool32()? {
        if let Some(source) = source {
            return read_texture_source(&export.object_name, &props, &source);
        }
        return Err(ParseError::Unsupported(
            "this texture is not cooked (editor asset): only cooked game textures are read".into(),
        ));
    }
    let with_mips = !ctx.at_least(5, 3) || r.read_bool32()?;
    if ctx.name(&mut r)? == "None" {
        return Err(ParseError::Unsupported(
            "texture has no cooked platform data".into(),
        ));
    }
    r.skip(if ctx.at_least(4, 20) { 8 } else { 4 })?; // SkipOffset

    // FTexturePlatformData
    if ctx.at_least(5, 2) {
        if r.read_u8()? != 0 {
            return Err(ParseError::Unsupported(
                "texture platform data refers to derived data (not cooked into the package)".into(),
            ));
        }
        r.skip(15)?;
    } else if ctx.at_least(5, 0) {
        r.skip(16)?;
    }
    r.skip(8)?; // SizeX, SizeY
    let packed = r.read_u32()?;
    let at = r.position();
    let pf = read_fstring_fixed(&mut r)?;
    let format = format_from_pixel_format_string(&pf).ok_or_else(|| ParseError::InvalidData {
        offset: at,
        message: format!("unsupported texture pixel format {pf:?}"),
    })?;
    if packed & (1 << 30) != 0 {
        r.skip(8)?; // FOptTexturePlatformData
    }
    let cpu_copy = if packed & (1 << 29) != 0 {
        Some(read_shared_image(&mut r)?)
    } else {
        None
    };
    r.skip(4)?; // FirstMipToSerialize
    let n = r.read_i32()?;
    if !(0..=32).contains(&n) {
        return Err(ParseError::InvalidData {
            offset: r.position(),
            message: format!("implausible mip count {n}"),
        });
    }
    let mut tex = IrTexture::new(export.object_name.clone());
    for _ in 0..n {
        if !ctx.at_least(5, 0) {
            r.skip(4)?; // bCooked
        }
        let bytes = if with_mips {
            read_bulk(&mut r, &files)?
        } else {
            None
        };
        let w = r.read_i32()?;
        let h = r.read_i32()?;
        if ctx.at_least(4, 20) {
            r.skip(4)?; // SizeZ
        }
        let Some(bytes) = bytes else {
            if tex.mips.is_empty() {
                continue; // streamed and not given: try the next size down
            }
            break;
        };
        if w <= 0 || h <= 0 {
            return Err(ParseError::InvalidData {
                offset: r.position(),
                message: format!("implausible mip size {w}x{h}"),
            });
        }
        let (w, h) = (w as u32, h as u32);
        let want = expected_mip_bytes(format, w, h);
        if want != 0 && bytes.len() < want {
            return Err(ParseError::InvalidData {
                offset: r.position(),
                message: format!(
                    "{w}x{h} {pf} mip has {} bytes, expected {want}",
                    bytes.len()
                ),
            });
        }
        let bytes = if want != 0 { &bytes[..want] } else { bytes };
        tex.push_mip(IrTextureMip::new(
            w,
            h,
            texture::decode(format, bytes, w, h)?,
        )?)?;
    }
    if tex.mips.is_empty() {
        let had_cpu_copy = cpu_copy.is_some();
        if let Some(cpu) = cpu_copy {
            if cpu.width > 0 && cpu.height > 0 {
                if let Some(cpu_fmt) = cpu.format {
                    let (w, h) = (cpu.width as u32, cpu.height as u32);
                    let want = expected_mip_bytes(cpu_fmt, w, h);
                    if want == 0 || cpu.data.len() >= want {
                        let bytes = if want != 0 {
                            &cpu.data[..want]
                        } else {
                            cpu.data
                        };
                        tex.push_mip(IrTextureMip::new(
                            w,
                            h,
                            texture::decode(cpu_fmt, bytes, w, h)?,
                        )?)?;
                    }
                }
            }
        }
        if tex.mips.is_empty() {
            return Err(ParseError::Unsupported(if had_cpu_copy {
                "neither inline GPU mips nor a decodable FSharedImage CPU copy are present (needs .ubulk)".into()
            } else {
                "none of this texture's mips are in the package (they need its .ubulk)".into()
            }));
        }
    }
    Ok(tex)
}

/// Mip 0 of an uncooked `FTextureSource`: PNG, or raw BGRA8 / G8.
fn read_texture_source(name: &str, props: &Props, bytes: &[u8]) -> Result<IrTexture> {
    let src = props.get("Source").and_then(|p| p.as_struct());
    let get = |k: &str| src.and_then(|s| s.get(k));
    let int = |k: &str| get(k).and_then(|p| p.as_i64()).unwrap_or(0);
    let format = get("Format").and_then(|p| p.as_str()).unwrap_or("");
    let format = format.rsplit("::").next().unwrap_or(format);
    let (w, h) = (int("SizeX"), int("SizeY"));
    if !(1..=16384).contains(&w) || !(1..=16384).contains(&h) || int("NumSlices") > 1 {
        return Err(ParseError::Unsupported(format!(
            "texture source {w}x{h} with {} slices is not a 2D image",
            int("NumSlices")
        )));
    }
    let (w, h) = (w as u32, h as u32);
    let pixels = if get("bPNGCompressed").and_then(|p| p.as_i64()) == Some(1) {
        let img = image::load_from_memory_with_format(bytes, image::ImageFormat::Png)
            .map_err(|e| ParseError::Unsupported(format!("texture source PNG: {e}")))?
            .to_rgba8();
        if img.dimensions() != (w, h) {
            return Err(ParseError::Unsupported(format!(
                "texture source PNG is {:?}, expected {w}x{h}",
                img.dimensions()
            )));
        }
        let mut px = img.into_raw();
        if format == "TSF_BGRA8" {
            // The PNG holds the BGRA bytes as-is: red and blue are swapped.
            px.as_chunks_mut::<4>()
                .0
                .iter_mut()
                .for_each(|p| p.swap(0, 2));
        }
        px
    } else {
        let (fmt, bpp) = match format {
            "TSF_BGRA8" => (TextureFormat::Bgra8, 4),
            "TSF_G8" => (TextureFormat::G8, 1),
            other => {
                return Err(ParseError::Unsupported(format!(
                    "uncooked texture source format {other:?} is not decoded"
                )))
            }
        };
        let want = (w * h) as usize * bpp;
        let mip = bytes.get(..want).ok_or_else(|| ParseError::InvalidData {
            offset: 0,
            message: format!("texture source has {} bytes, expected {want}", bytes.len()),
        })?;
        texture::decode(fmt, mip, w, h)?
    };
    let mut tex = IrTexture::new(name);
    tex.push_mip(IrTextureMip::new(w, h, pixels)?)?;
    Ok(tex)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::binary::BinaryWriter;
    use crate::package::{
        EngineGeneration, ExportEntry, NameTableEntry, ObjectRef, PackageHeader, PACKAGE_FILE_TAG,
    };

    fn ue54_texture_pkg(
        packed_extra: u32,
        cpu_copy: Option<(i32, i32, u8, &[u8])>,
        inline_gpu_mip: Option<(i32, i32, &[u8])>,
    ) -> (Package, ExportEntry, Vec<u8>) {
        let mut w = BinaryWriter::new();
        // Tagged None terminator for UTexture2D object props.
        w.write_i32(0); // Name index 0 ("None")
        w.write_i32(0); // Number
        w.write_i32(0); // skip_object_guid -> has_guid = false (bool32)
        w.write_u16(0); // UTexture FStripDataFlags
        w.write_u16(0); // UTexture2D FStripDataFlags
        w.write_i32(1); // bCooked = true
        w.write_i32(1); // with_mips = true (UE5.3+)
        w.write_i32(1); // Name index 1 ("PF_B8G8R8A8")
        w.write_i32(0);
        w.write_u64(0); // SkipOffset
        w.write_u8(0); // not derived data
        w.write_bytes(&[0u8; 15]); // PlaceholderToDerivedData
        let (sx, sy) = inline_gpu_mip
            .map(|(x, y, _)| (x, y))
            .or(cpu_copy.map(|(x, y, _, _)| (x, y)))
            .unwrap_or((1, 1));
        w.write_i32(sx);
        w.write_i32(sy);
        w.write_u32((1 << 29) | packed_extra);
        crate::package::primitives::write_fstring_fixed(&mut w, "PF_B8G8R8A8");
        if let Some((cx, cy, fmt, bytes)) = cpu_copy {
            w.write_i32(cx);
            w.write_i32(cy);
            w.write_i32(1); // SizeZ
            w.write_u8(fmt);
            w.write_u8(1); // GammaSpace
            w.write_i64(bytes.len() as i64);
            w.write_bytes(bytes);
        } else {
            w.write_i32(0);
            w.write_i32(0);
            w.write_i32(0);
            w.write_u8(0);
            w.write_u8(0);
            w.write_i64(0);
        }
        w.write_i32(0); // FirstMipToSerialize
        if let Some((mx, my, bytes)) = inline_gpu_mip {
            w.write_i32(1); // mip count = 1
                            // UE5 FByteBulkData (INLINE): flags = 0x21? Let's use 0 (inline, non-streamed)
            w.write_u32(0); // flags = 0 -> inline
            w.write_i32(bytes.len() as i32); // element_count
            w.write_i32(bytes.len() as i32); // size_on_disk
            w.write_i64(0); // offset
            w.write_bytes(bytes);
            w.write_i32(mx);
            w.write_i32(my);
            w.write_i32(1); // SizeZ
        } else {
            w.write_i32(0); // 0 mips
        }
        let data = w.into_bytes();
        let export = ExportEntry {
            class: ObjectRef::Null,
            super_field: ObjectRef::Null,
            archetype: ObjectRef::Null,
            outer: ObjectRef::Null,
            object_name: "T_CpuCopyTest".into(),
            flags: 0,
            serial_size: data.len() as i64,
            serial_offset: 0,
        };
        let pkg = Package {
            header: PackageHeader {
                tag: PACKAGE_FILE_TAG,
                generation: EngineGeneration::Ue5,
                version: 1012,
                licensee_version: 0,
                legacy_file_version: -8,
                file_version_ue4: 522,
                file_version_ue5: 1012,
                total_header_size: 0,
                custom_versions: Vec::new(),
                folder_name: String::new(),
                package_flags: 0,
                name_count: 2,
                name_offset: 0,
                export_count: 1,
                export_offset: 0,
                import_count: 0,
                import_offset: 0,
                depends_offset: None,
                guid: None,
                generations: Vec::new(),
                engine_version: None,
                cooker_version: None,
                compression_flags: None,
                compressed_chunks: Vec::new(),
                bulk_data_start_offset: 0,
                soft_object_path_count: 0,
                unversioned: false,
            },
            names: ["None", "PF_B8G8R8A8"]
                .into_iter()
                .map(|n| NameTableEntry {
                    name: n.into(),
                    flags: 0,
                    non_case_preserving_hash: 0,
                    case_preserving_hash: 0,
                })
                .collect(),
            imports: Vec::new(),
            exports: vec![export.clone()],
            reverse_bytes: false,
            source_dir: None,
        };
        (pkg, export, data)
    }

    #[test]
    fn reads_ue54_texture_with_cpu_copy_and_gpu_mip() {
        let cpu_pixels = [0u8, 0, 255, 255]; // BGRA red
        let gpu_pixels = [0u8, 255, 0, 255]; // BGRA green
        let (pkg, export, data) =
            ue54_texture_pkg(0, Some((1, 1, 2, &cpu_pixels)), Some((1, 1, &gpu_pixels)));
        let tex = read_texture(&pkg, &export, &data, None).unwrap();
        assert_eq!((tex.width, tex.height), (1, 1));
        assert_eq!(tex.mips[0].pixels, vec![0, 255, 0, 255]); // GPU green mip decoded cleanly
    }

    #[test]
    fn falls_back_to_cpu_copy_when_no_gpu_mips_present() {
        let cpu_pixels = [255u8, 0, 0, 255]; // BGRA blue -> RGBA [0, 0, 255, 255]
        let (pkg, export, data) = ue54_texture_pkg(0, Some((1, 1, 2, &cpu_pixels)), None);
        let tex = read_texture(&pkg, &export, &data, None).unwrap();
        assert_eq!((tex.width, tex.height), (1, 1));
        assert_eq!(tex.mips[0].pixels, vec![0, 0, 255, 255]);
    }

    #[test]
    fn epixel_format_u8_maps_float_rgba_and_v8u8_only() {
        assert_eq!(epixel_format_from_u8(10), Some(TextureFormat::FloatRgba));
        assert_eq!(epixel_format_from_u8(23), Some(TextureFormat::Bc5));
        assert_eq!(epixel_format_from_u8(24), Some(TextureFormat::V8U8));
        // 12 is PF_ShadowDepth, not PF_V8U8
        assert_eq!(epixel_format_from_u8(12), None);
    }

    fn source_props(format: &str, w: i64, h: i64, png: bool) -> Props {
        use crate::assets::ue45::props::Prop;
        let src = Props(vec![
            ("SizeX".into(), Prop::Int(w)),
            ("SizeY".into(), Prop::Int(h)),
            ("NumSlices".into(), Prop::Int(1)),
            ("Format".into(), Prop::Name(format.into())),
            ("bPNGCompressed".into(), Prop::Bool(png)),
        ]);
        Props(vec![(
            "Source".into(),
            Prop::Struct("TextureSource".into(), src),
        )])
    }

    #[test]
    fn texture_source_png_bgra8_swaps_red_and_blue() {
        let img = image::RgbaImage::from_raw(2, 1, vec![10, 20, 30, 255, 1, 2, 3, 4]).unwrap();
        let mut png = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let props = source_props("TSF_BGRA8", 2, 1, true);
        let tex = read_texture_source("T", &props, &png).unwrap();
        assert_eq!(tex.mips[0].pixels, [30, 20, 10, 255, 3, 2, 1, 4]);
        // Wrong size is rejected rather than silently stretched.
        assert!(read_texture_source("T", &source_props("TSF_BGRA8", 4, 4, true), &png).is_err());
    }

    #[test]
    fn texture_source_raw_g8_and_unknown_format() {
        let props = source_props("ETextureSourceFormat::TSF_G8", 2, 2, false);
        let tex = read_texture_source("T", &props, &[0, 64, 128, 255]).unwrap();
        assert_eq!((tex.width, tex.height), (2, 2));
        assert_eq!(&tex.mips[0].pixels[4..8], &[64, 64, 64, 255]);
        let props = source_props("TSF_RGBA16F", 2, 2, false);
        assert!(read_texture_source("T", &props, &[0; 64]).is_err());
    }
}
