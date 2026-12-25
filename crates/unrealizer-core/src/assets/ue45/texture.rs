// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! UE4/UE5 `Texture2D`, `TextureCube`, `TextureCubeArray`, and `Texture2DArray`
//! deserialization (cooked `FTexturePlatformData` and uncooked editor
//! `FTextureSource`, `FByteBulkData`, `FEditorBulkData`, `FPackageTrailer`,
//! `FCompressedBuffer`, and `TSCF_UEDELTA`).
//!
//! Mips whose bytes live in a `.ubulk` we were not given are skipped, so a
//! texture still exports at the largest size that is present.

use super::bulk::{read_bulk_inflated, BulkFiles};
use super::props::{skip_object_guid, Ctx, Prop, Props};
use crate::assets::common::export_class_name;
use crate::assets::ue4::texture::{expected_mip_bytes, format_from_pixel_format_string};
use crate::binary::BinaryReader;
use crate::codecs::texture::{self, TextureFormat};
use crate::error::{ParseError, Result};
use crate::ir::{IrTexture, IrTextureMip, TextureKind};
use crate::package::primitives::read_fstring_fixed;
use crate::package::{ExportEntry, Package, PACKAGE_FILE_TAG};

const MAX_CPU_COPY_BYTES: i64 = 256 * 1024 * 1024;
const MAX_EDITOR_BULK_BYTES: u64 = 512 * 1024 * 1024;
const MAX_COOKED_SLICES: u32 = 2048;
const VER_UE4_ARRAY_PROPERTY_INNER_TAGS: i32 = 282;
const VER_UE4_STRUCT_GUID_IN_PROPERTY_TAG: i32 = 441;
const VER_UE4_PROPERTY_GUID_IN_PROPERTY_TAG: i32 = 503;
const VER_UE4_PROPERTY_TAG_SET_MAP_SUPPORT: i32 = 509;
const VER_UE5_PROPERTY_TAG_EXTENSION: i32 = 1011;
const VER_UE5_PROPERTY_TAG_COMPLETE_TYPE_NAME: i32 = 1012;

// `FEditorBulkData::EFlags`
const EBD_IS_VIRTUALIZED: u32 = 1 << 0;
const EBD_HAS_PAYLOAD_SIDECAR_FILE: u32 = 1 << 1;
const EBD_REFERENCES_LEGACY_FILE: u32 = 1 << 2;
const EBD_LEGACY_FILE_IS_COMPRESSED: u32 = 1 << 3;
const EBD_STORED_IN_PACKAGE_TRAILER: u32 = 1 << 9;
const EBD_IS_COOKED: u32 = 1 << 10;
const EBD_WAS_DETACHED: u32 = 1 << 11;

// `FPackageTrailer` tags
const TRAILER_HEADER_TAG: u64 = 0xD1C4_3B2E_80A5_F697;
const TRAILER_FOOTER_TAG: u64 = 0x29BF_CA04_5138_DE76;
const COMPRESSED_BUFFER_MAGIC: u32 = 0xB775_6362;

struct CpuCopy<'a> {
    width: i32,
    height: i32,
    size_z: i32,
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
    let size_z = r.read_i32()?;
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
        size_z,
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
    read_texture_with_optional(pkg, export, data, ubulk, None)
}

/// [`read_texture`] with the package's `.uptnl`, which holds optional top mips.
pub fn read_texture_with_optional(
    pkg: &Package,
    export: &ExportEntry,
    data: &[u8],
    ubulk: Option<&[u8]>,
    uptnl: Option<&[u8]>,
) -> Result<IrTexture> {
    let ctx = Ctx::new(pkg)?;
    let class = export_class_name(pkg, export);
    let off = u64::try_from(export.serial_offset).map_err(|_| ParseError::InvalidData {
        offset: 0,
        message: format!("negative serial offset on {}", export.object_name),
    })?;
    let end = if export.serial_size > 0 {
        off.saturating_add(export.serial_size as u64)
            .min(data.len() as u64) as usize
    } else {
        data.len()
    };
    let mut r = BinaryReader::new(&data[..end]);
    r.seek(off);
    // UE 5.4+ (VER_UE5_PROPERTY_TAG_EXTENSION = 1011) serializes
    // EClassSerializationControlExtension before root UObject tagged properties.
    if !ctx.unversioned_props && ctx.ue5 >= 1011 {
        let ext = r.read_u8()?;
        if ext & 0x02 != 0 {
            r.read_u8()?; // EOverriddenPropertyOperation
        }
    }
    let props_start = r.position();
    let props = ctx.read_object_props(&mut r, &class)?;
    let props_end = r.position();
    skip_object_guid(&mut r)?;
    let files = BulkFiles {
        data,
        ubulk,
        uptnl,
        start: pkg.header.bulk_data_start_offset,
        ue4: ctx.ue4,
    };
    let strip = r.read_bytes(2)?; // UTexture FStripDataFlags
    let source = if ctx.editor_data() && strip[0] & 1 == 0 {
        // FUE5MainStreamObjectVersion (697DD581-E64F-41AB-AA4A-51ECBEB7B628):
        // TextureSourceVirtualization = 42 switches FByteBulkData -> FEditorBulkData.
        let main_ver = ctx.custom_version(0x697D_D581, 0xE64F_41AB, 0xAA4A_51EC, 0xBEB7_B628);
        let use_editor_bulk = match main_ver {
            Some(v) => v >= 42,
            None => ctx.at_least(5, 1),
        };
        if use_editor_bulk {
            read_editor_bulk(&mut r, data)?
        } else {
            read_bulk_inflated(&mut r, &files)?
        }
    } else {
        None
    };
    r.skip(2)?; // UTexture2D / UTextureCube / UTexture2DArray FStripDataFlags
    if !r.read_bool32()? {
        if let Some(source) = source {
            let layer_format_override = if !ctx.unversioned_props {
                let src = props.get("Source").and_then(|p| p.as_struct());
                let has_valid_format = src
                    .and_then(|s| s.get("Format"))
                    .and_then(prop_to_tsf)
                    .is_some();
                let has_layer_format = src.and_then(|s| s.get("LayerFormat")).is_some();
                if !has_valid_format && has_layer_format {
                    recover_layer_format_fname(&ctx, &data[..props_end as usize], props_start)?
                } else {
                    None
                }
            } else {
                None
            };
            return read_texture_source_with_fallback(
                &export.object_name,
                &class,
                &props,
                &source,
                layer_format_override.as_deref(),
            );
        }
        return Err(ParseError::Unsupported(
            "this texture is not cooked (editor asset): no source bulk data present".into(),
        ));
    }
    // Only UTexture2D (and its subclasses) serializes `bSerializeMipData` in UE5.3+;
    // UTextureCube, UTextureCubeArray, UTexture2DArray, and UVolumeTexture call
    // SerializeCookedPlatformData directly.
    let with_mips = if !matches!(
        class.as_str(),
        "TextureCube" | "TextureCubeArray" | "Texture2DArray" | "VolumeTexture"
    ) {
        !ctx.at_least(5, 3) || r.read_bool32()?
    } else {
        true
    };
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
    let is_cube =
        class == "TextureCube" || class == "TextureCubeArray" || (packed & (1 << 31)) != 0;
    let packed_slices = (packed & ((1 << 29) - 1)).max(1);
    let at = r.position();
    let pf = read_fstring_fixed(&mut r)?;
    let format = format_from_pixel_format_string(&pf).ok_or_else(|| ParseError::InvalidData {
        offset: at,
        message: format!("unsupported texture pixel format {pf:?}"),
    })?;
    if with_mips && (packed & (1 << 30) != 0) {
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

    let mut per_layer_mips: Vec<Vec<IrTextureMip>> = Vec::new();
    let mut final_kind = TextureKind::Tex2D;
    for _ in 0..n {
        if !ctx.at_least(5, 0) {
            r.skip(4)?; // bCooked
        }
        let bytes = if with_mips {
            read_bulk_inflated(&mut r, &files)?
        } else {
            None
        };
        let w = r.read_i32()?;
        let h = r.read_i32()?;
        let size_z = if ctx.at_least(4, 20) {
            r.read_i32()?
        } else {
            1
        };
        let Some(bytes) = bytes else {
            if per_layer_mips.is_empty() || per_layer_mips[0].is_empty() {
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
        let num_slices: u32 = if is_cube {
            if class == "TextureCubeArray" {
                (size_z.max(1) as u32).max(packed_slices).max(6)
            } else {
                6.max(packed_slices)
            }
        } else if class == "Texture2DArray" || packed_slices > 1 || size_z > 1 {
            (size_z.max(1) as u32).max(packed_slices)
        } else {
            1
        };
        let slice_want = expected_mip_bytes(format, w, h);
        if num_slices > MAX_COOKED_SLICES || (slice_want == 0 && num_slices as usize > bytes.len())
        {
            return Err(ParseError::InvalidData {
                offset: r.position(),
                message: format!(
                    "implausible cooked slice count {num_slices} for {w}x{h} {pf} ({} bytes)",
                    bytes.len()
                ),
            });
        }
        let total_want =
            slice_want
                .checked_mul(num_slices as usize)
                .ok_or_else(|| ParseError::InvalidData {
                    offset: r.position(),
                    message: format!("mip size overflow for {w}x{h}x{num_slices}"),
                })?;
        if slice_want != 0 && bytes.len() < total_want {
            return Err(ParseError::InvalidData {
                offset: r.position(),
                message: format!(
                    "{w}x{h}x{num_slices} {pf} mip has {} bytes, expected {total_want}",
                    bytes.len()
                ),
            });
        }
        if per_layer_mips.is_empty() {
            per_layer_mips.resize_with(num_slices as usize, Vec::new);
            final_kind = if is_cube {
                TextureKind::Cube
            } else if class == "Texture2DArray" || num_slices > 1 {
                TextureKind::Array2D
            } else {
                TextureKind::Tex2D
            };
        }
        let slice_count = per_layer_mips.len();
        let fallback_slice_len = if slice_want == 0 {
            bytes.len() / slice_count
        } else {
            slice_want
        };
        for (s, layer) in per_layer_mips.iter_mut().enumerate() {
            let start = s * fallback_slice_len;
            let end = start + fallback_slice_len;
            let slice_bytes = bytes
                .get(start..end)
                .ok_or_else(|| ParseError::InvalidData {
                    offset: r.position(),
                    message: format!(
                        "mip slice {s} ({start}..{end}) out of bounds ({})",
                        bytes.len()
                    ),
                })?;
            layer.push(IrTextureMip::new(
                w,
                h,
                texture::decode(format, slice_bytes, w, h)?,
            )?);
        }
    }

    let mut tex = IrTexture::new(export.object_name.clone());
    if !per_layer_mips.is_empty() && !per_layer_mips[0].is_empty() {
        tex.kind = final_kind;
        if final_kind == TextureKind::Tex2D && per_layer_mips.len() == 1 {
            for mip in per_layer_mips.into_iter().next().unwrap_or_default() {
                tex.push_mip(mip)?;
            }
        } else {
            for layer in per_layer_mips {
                tex.push_layer(layer)?;
            }
        }
        return Ok(tex);
    }

    let had_cpu_copy = cpu_copy.is_some();
    if let Some(cpu) = cpu_copy {
        if cpu.width > 0 && cpu.height > 0 {
            if let Some(cpu_fmt) = cpu.format {
                let (w, h) = (cpu.width as u32, cpu.height as u32);
                let num_slices: u32 = if is_cube {
                    if class == "TextureCubeArray" {
                        (cpu.size_z.max(1) as u32).max(packed_slices).max(6)
                    } else {
                        6.max(packed_slices)
                    }
                } else if class == "Texture2DArray" || packed_slices > 1 || cpu.size_z > 1 {
                    (cpu.size_z.max(1) as u32).max(packed_slices)
                } else {
                    1
                };
                if num_slices > MAX_COOKED_SLICES {
                    return Err(ParseError::InvalidData {
                        offset: r.position(),
                        message: format!(
                            "implausible cooked FSharedImage slice count {num_slices}"
                        ),
                    });
                }
                let slice_want = expected_mip_bytes(cpu_fmt, w, h);
                let total_want = slice_want.saturating_mul(num_slices as usize);
                if (slice_want == 0 && cpu.data.len() >= num_slices as usize)
                    || (slice_want != 0 && cpu.data.len() >= total_want)
                {
                    let slice_len = if slice_want == 0 {
                        cpu.data.len() / num_slices as usize
                    } else {
                        slice_want
                    };
                    let kind = if is_cube {
                        TextureKind::Cube
                    } else if class == "Texture2DArray" || num_slices > 1 {
                        TextureKind::Array2D
                    } else {
                        TextureKind::Tex2D
                    };
                    tex.kind = kind;
                    if kind == TextureKind::Tex2D && num_slices == 1 {
                        tex.push_mip(IrTextureMip::new(
                            w,
                            h,
                            texture::decode(cpu_fmt, &cpu.data[..slice_len], w, h)?,
                        )?)?;
                    } else {
                        for s in 0..num_slices as usize {
                            let chunk = &cpu.data[s * slice_len..(s + 1) * slice_len];
                            let mip =
                                IrTextureMip::new(w, h, texture::decode(cpu_fmt, chunk, w, h)?)?;
                            tex.push_layer(vec![mip])?;
                        }
                    }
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
    Ok(tex)
}

/// Read UE5.1+ `FEditorBulkData` and decompress its `FCompressedBuffer`
/// (either inline at `OffsetInFile` or via `FPackageTrailer` at EOF).
pub(super) fn read_editor_bulk(r: &mut BinaryReader, data: &[u8]) -> Result<Option<Vec<u8>>> {
    let at = r.position();
    let flags = r.read_u32()?;
    r.skip(16)?; // BulkDataId: FGuid
    let payload_id_slice = r.read_bytes(20)?;
    let mut payload_id = [0u8; 20];
    payload_id.copy_from_slice(payload_id_slice);
    let payload_size = r.read_i64()?;

    let offset_in_file = if (flags & EBD_STORED_IN_PACKAGE_TRAILER) == 0
        && (flags & EBD_IS_VIRTUALIZED) == 0
        && (flags & EBD_IS_COOKED) == 0
    {
        Some(r.read_i64()?)
    } else {
        None
    };

    if payload_size == 0 || (flags & EBD_WAS_DETACHED) != 0 {
        return Ok(None);
    }

    if (flags & EBD_STORED_IN_PACKAGE_TRAILER) != 0 {
        if let Some(payload) = find_payload_in_package_trailer(data, &payload_id)? {
            return Ok(Some(payload));
        }
        if (flags & EBD_HAS_PAYLOAD_SIDECAR_FILE) != 0 {
            return Err(ParseError::Unsupported(
                "editor bulk data payload is stored in an external .upayload sidecar file".into(),
            ));
        }
        return Ok(None);
    }

    if (flags & EBD_HAS_PAYLOAD_SIDECAR_FILE) != 0 {
        return Err(ParseError::Unsupported(
            "editor bulk data payload is stored in an external .upayload sidecar file".into(),
        ));
    }

    if (flags & EBD_IS_VIRTUALIZED) != 0 {
        return Ok(None);
    }

    let Some(off) = offset_in_file else {
        return Ok(None);
    };
    if off < 0 {
        return Ok(None);
    }
    let off_usize = usize::try_from(off).map_err(|_| ParseError::InvalidData {
        offset: at,
        message: format!("invalid FEditorBulkData OffsetInFile {off}"),
    })?;

    if (flags & EBD_REFERENCES_LEGACY_FILE) != 0 {
        let len = usize::try_from(payload_size).map_err(|_| ParseError::InvalidData {
            offset: at,
            message: format!("invalid legacy bulk payload size {payload_size}"),
        })?;
        if (flags & EBD_LEGACY_FILE_IS_COMPRESSED) != 0 {
            let compressed = data
                .get(off_usize..)
                .ok_or_else(|| ParseError::InvalidData {
                    offset: at,
                    message: format!("legacy bulk offset {off_usize} out of range"),
                })?;
            return inflate_legacy_compressed_chunks(compressed, len).map(Some);
        }
        let end = off_usize
            .checked_add(len)
            .ok_or_else(|| ParseError::InvalidData {
                offset: at,
                message: "legacy bulk range overflow".into(),
            })?;
        let slice = data
            .get(off_usize..end)
            .ok_or_else(|| ParseError::InvalidData {
                offset: at,
                message: format!(
                    "legacy bulk payload {off_usize}..{end} out of bounds ({})",
                    data.len()
                ),
            })?;
        return Ok(Some(slice.to_vec()));
    }

    decompress_compressed_buffer(data, off_usize).map(Some)
}

/// Inflate Unreal `FCompressedChunkInfo` chunked Zlib stream used by
/// `EBD_REFERENCES_LEGACY_FILE | EBD_LEGACY_FILE_IS_COMPRESSED`
/// (UE5.8 `EditorBulkData.cpp:1584`, `Archive.cpp:790-797`, matching `bulk::inflate_chunks`).
fn inflate_legacy_compressed_chunks(data: &[u8], expected_len: usize) -> Result<Vec<u8>> {
    const MAX_OUT: i64 = 512 << 20;
    let mut r = BinaryReader::new(data);
    let bad = |r: &BinaryReader, m: String| ParseError::InvalidData {
        offset: r.position(),
        message: m,
    };
    let tag = r.read_i64()?;
    let block = r.read_i64()?;
    r.skip(8)?; // summed compressed size
    let total = r.read_i64()?;
    if tag as u32 != PACKAGE_FILE_TAG || block <= 0 || !(0..=MAX_OUT).contains(&total) {
        return Err(bad(
            &r,
            format!("bad compressed legacy bulk header (block {block}, size {total})"),
        ));
    }
    let blocks = usize::try_from((total as u64).div_ceil(block as u64))
        .map_err(|_| bad(&r, "compressed legacy bulk block count overflow".into()))?;
    if blocks.saturating_mul(16) > r.remaining() {
        return Err(bad(
            &r,
            format!(
                "compressed legacy bulk claims {blocks} blocks in {} bytes",
                r.remaining()
            ),
        ));
    }
    let mut sizes = Vec::with_capacity(blocks);
    for _ in 0..blocks {
        let (c, u) = (r.read_i64()?, r.read_i64()?);
        if c < 0 || !(0..=block).contains(&u) {
            return Err(bad(
                &r,
                format!("bad compressed legacy bulk block ({c} / {u})"),
            ));
        }
        sizes.push((c as usize, u as usize));
    }
    let mut out = Vec::with_capacity(total as usize);
    for (c, u) in sizes {
        out.extend(crate::compression::decompress(
            crate::compression::CompressionCodec::Zlib,
            r.read_bytes(c)?,
            u,
        )?);
    }
    if out.len() != total as usize || out.len() != expected_len {
        return Err(bad(
            &r,
            format!(
                "inflated legacy bulk {} bytes, expected {total} (payload {expected_len})",
                out.len()
            ),
        ));
    }
    Ok(out)
}

/// Read a local payload from the package's EOF `FPackageTrailer`.
/// Returns `Ok(None)` if the entry is virtualized or not found locally.
fn find_payload_in_package_trailer(data: &[u8], id: &[u8; 20]) -> Result<Option<Vec<u8>>> {
    if data.len() < 20 {
        return Err(ParseError::InvalidData {
            offset: 0,
            message: "package too small for FPackageTrailer footer".into(),
        });
    }
    let footer_pos = data.len() - 20;
    let mut fr = BinaryReader::new(data);
    fr.seek(footer_pos as u64);
    let footer_tag = fr.read_u64()?;
    let trailer_len = fr.read_u64()?;
    let package_tag = fr.read_u32()?;
    if package_tag != PACKAGE_FILE_TAG || footer_tag != TRAILER_FOOTER_TAG {
        return Err(ParseError::InvalidData {
            offset: footer_pos as u64,
            message: format!(
                "invalid FPackageTrailer footer (tag=0x{footer_tag:016X}, pkg=0x{package_tag:08X})"
            ),
        });
    }
    let trailer_len_usize = usize::try_from(trailer_len)
        .ok()
        .filter(|&l| l >= 28 && l <= data.len())
        .ok_or_else(|| ParseError::InvalidData {
            offset: footer_pos as u64,
            message: format!("implausible FPackageTrailer length {trailer_len}"),
        })?;
    let trailer_pos = data.len() - trailer_len_usize;
    let mut tr = BinaryReader::new(data);
    tr.seek(trailer_pos as u64);
    let header_tag = tr.read_u64()?;
    if header_tag != TRAILER_HEADER_TAG {
        return Err(ParseError::InvalidData {
            offset: trailer_pos as u64,
            message: format!("invalid FPackageTrailer header tag 0x{header_tag:016X}"),
        });
    }
    let version = tr.read_u32()?;
    if version > 2 {
        return Err(ParseError::Unsupported(format!(
            "unsupported FPackageTrailer version {version}"
        )));
    }
    let header_len = tr.read_u32()? as usize;
    let payloads_data_len = tr.read_u64()?;
    let legacy_access_mode = if version < 1 {
        Some(tr.read_u8()?)
    } else {
        None
    };
    let num_payloads = tr.read_i32()?;
    if num_payloads < 0 {
        return Err(ParseError::InvalidData {
            offset: trailer_pos as u64,
            message: format!("negative FPackageTrailer NumPayloads {num_payloads}"),
        });
    }
    let payloads_base =
        trailer_pos
            .checked_add(header_len)
            .ok_or_else(|| ParseError::InvalidData {
                offset: trailer_pos as u64,
                message: "FPackageTrailer header overflow".into(),
            })?;
    let payloads_end = payloads_base
        .checked_add(usize::try_from(payloads_data_len).unwrap_or(usize::MAX))
        .ok_or_else(|| ParseError::InvalidData {
            offset: trailer_pos as u64,
            message: "FPackageTrailer payload region overflow".into(),
        })?;
    if payloads_end > data.len() {
        return Err(ParseError::InvalidData {
            offset: trailer_pos as u64,
            message: format!(
                "FPackageTrailer payloads exceed file size ({payloads_end} > {})",
                data.len()
            ),
        });
    }

    for _ in 0..num_payloads {
        let entry_id = tr.read_bytes(20)?;
        let entry_offset = tr.read_i64()?;
        let compressed_size = tr.read_u64()?;
        let raw_size = tr.read_u64()?;
        if version >= 2 {
            let _flags = tr.read_u16()?;
            let _filter_flags = tr.read_u16()?;
        }
        let access_mode = if version >= 1 {
            tr.read_u8()?
        } else if entry_offset != -1 {
            legacy_access_mode.unwrap_or(0)
        } else {
            2
        };

        if entry_id == id {
            return match access_mode {
                0 => {
                    if entry_offset < 0 {
                        return Ok(None);
                    }
                    let abs = payloads_base
                        .checked_add(usize::try_from(entry_offset).unwrap_or(usize::MAX))
                        .filter(|&p| p < payloads_end)
                        .ok_or_else(|| ParseError::InvalidData {
                            offset: trailer_pos as u64,
                            message: format!(
                                "FPackageTrailer local payload offset {entry_offset} out of bounds"
                            ),
                        })?;
                    super::bulk::decode_trailer_payload(
                        &data[..payloads_end],
                        abs,
                        compressed_size,
                        raw_size,
                        decompress_compressed_buffer,
                    )
                    .map(Some)
                }
                1 => Err(ParseError::Unsupported(
                    "FPackageTrailer payload is referenced in an external workspace domain file"
                        .into(),
                )),
                2 => Ok(None),
                other => Err(ParseError::InvalidData {
                    offset: tr.position(),
                    message: format!("unknown FPackageTrailer access mode {other}"),
                }),
            };
        }
    }
    Ok(None)
}

/// Decompress a UE5 `FCompressedBuffer` starting at `offset` inside `data`.
fn decompress_compressed_buffer(data: &[u8], offset: usize) -> Result<Vec<u8>> {
    let hdr = data
        .get(offset..offset + 64)
        .ok_or_else(|| ParseError::InvalidData {
            offset: offset as u64,
            message: format!(
                "truncated FCompressedBuffer header at {offset} (file len {})",
                data.len()
            ),
        })?;
    let magic = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
    if magic != COMPRESSED_BUFFER_MAGIC {
        return Err(ParseError::InvalidData {
            offset: offset as u64,
            message: format!("bad FCompressedBuffer magic 0x{magic:08X}"),
        });
    }
    let method = hdr[8];
    let block_size_exp = hdr[11];
    let block_count = u32::from_be_bytes([hdr[12], hdr[13], hdr[14], hdr[15]]) as usize;
    let total_raw_size = u64::from_be_bytes([
        hdr[16], hdr[17], hdr[18], hdr[19], hdr[20], hdr[21], hdr[22], hdr[23],
    ]);
    let total_compressed_size = u64::from_be_bytes([
        hdr[24], hdr[25], hdr[26], hdr[27], hdr[28], hdr[29], hdr[30], hdr[31],
    ]);

    if total_compressed_size < 64 || total_raw_size > MAX_EDITOR_BULK_BYTES {
        return Err(ParseError::InvalidData {
            offset: offset as u64,
            message: format!(
                "implausible FCompressedBuffer sizes (raw={total_raw_size}, compressed={total_compressed_size})"
            ),
        });
    }
    let comp_len = usize::try_from(total_compressed_size).map_err(|_| ParseError::InvalidData {
        offset: offset as u64,
        message: "FCompressedBuffer compressed size overflow".into(),
    })?;
    let end = offset
        .checked_add(comp_len)
        .ok_or_else(|| ParseError::InvalidData {
            offset: offset as u64,
            message: "FCompressedBuffer end offset overflow".into(),
        })?;
    let body = data
        .get(offset + 64..end)
        .ok_or_else(|| ParseError::InvalidData {
            offset: offset as u64,
            message: format!(
                "FCompressedBuffer {offset}..{end} exceeds buffer length {}",
                data.len()
            ),
        })?;

    let raw_len = total_raw_size as usize;
    if raw_len == 0 {
        return Ok(Vec::new());
    }

    match method {
        0 => {
            if body.len() < raw_len {
                return Err(ParseError::InvalidData {
                    offset: offset as u64,
                    message: format!(
                        "uncompressed FCompressedBuffer has {} bytes, expected {raw_len}",
                        body.len()
                    ),
                });
            }
            Ok(body[..raw_len].to_vec())
        }
        3 | 4 => {
            let codec = if method == 3 { "Oodle" } else { "LZ4" };
            if block_size_exp >= 31 {
                return Err(ParseError::InvalidData {
                    offset: offset as u64,
                    message: format!(
                        "implausible FCompressedBuffer block exponent {block_size_exp}"
                    ),
                });
            }
            let block_max = 1usize << block_size_exp;
            let meta_bytes = block_count
                .checked_mul(4)
                .ok_or_else(|| ParseError::InvalidData {
                    offset: offset as u64,
                    message: "FCompressedBuffer block table overflow".into(),
                })?;
            if body.len() < meta_bytes {
                return Err(ParseError::InvalidData {
                    offset: offset as u64,
                    message: "FCompressedBuffer truncated block size table".into(),
                });
            }
            let mut pos = meta_bytes;
            let mut out = Vec::with_capacity(raw_len);
            for i in 0..block_count {
                let c_size = u32::from_be_bytes([
                    body[i * 4],
                    body[i * 4 + 1],
                    body[i * 4 + 2],
                    body[i * 4 + 3],
                ]) as usize;
                let remaining = raw_len.saturating_sub(out.len());
                let raw_block = remaining.min(block_max);
                let chunk_end = pos
                    .checked_add(c_size)
                    .ok_or_else(|| ParseError::InvalidData {
                        offset: offset as u64,
                        message: "FCompressedBuffer block offset overflow".into(),
                    })?;
                let chunk = body
                    .get(pos..chunk_end)
                    .ok_or_else(|| ParseError::InvalidData {
                        offset: offset as u64,
                        message: format!(
                            "FCompressedBuffer block {i} ({pos}..{chunk_end}) truncated"
                        ),
                    })?;
                pos = chunk_end;
                if c_size >= raw_block {
                    out.extend_from_slice(&chunk[..raw_block]);
                } else {
                    let dec = crate::compression::decompress_named(codec, chunk, raw_block)?;
                    out.extend_from_slice(&dec);
                }
            }
            if out.len() != raw_len {
                return Err(ParseError::InvalidData {
                    offset: offset as u64,
                    message: format!(
                        "FCompressedBuffer decoded {} bytes, expected {raw_len}",
                        out.len()
                    ),
                });
            }
            Ok(out)
        }
        other => Err(ParseError::Unsupported(format!(
            "unsupported FCompressedBuffer compression method {other}"
        ))),
    }
}

#[derive(Clone, Copy)]
enum DeltaElem {
    U8,
    U16,
    U32,
}

fn delta_compute_num_cuts(num_items: usize) -> usize {
    const MIN_PIXELS_PER_CUT: usize = 32768;
    const MAX_NUM_CUTS: usize = 512;
    if num_items <= MIN_PIXELS_PER_CUT {
        return 1;
    }
    let mut num_cuts = num_items / MIN_PIXELS_PER_CUT;
    while num_cuts > MAX_NUM_CUTS {
        num_cuts >>= 1;
    }
    num_cuts.max(1)
}

#[derive(Clone, Copy)]
struct DeltaTile {
    start_x: usize,
    strip_w: usize,
    start_y: usize,
    cut_h: usize,
}

fn undo_ue_delta_tile(
    in_slice: &[u8],
    out_slice: &mut [u8],
    stride_bytes: usize,
    tile: DeltaTile,
    bpp: usize,
    elem: DeltaElem,
) {
    let row_bytes = tile.strip_w * bpp;
    let x_byte = tile.start_x * bpp;
    // Row 0 of each tile is copied verbatim.
    let r0 = tile.start_y * stride_bytes + x_byte;
    out_slice[r0..r0 + row_bytes].copy_from_slice(&in_slice[r0..r0 + row_bytes]);

    for y in 1..tile.cut_h {
        let cur = (tile.start_y + y) * stride_bytes + x_byte;
        let prev = (tile.start_y + y - 1) * stride_bytes + x_byte;
        let in_row = &in_slice[cur..cur + row_bytes];
        match elem {
            DeltaElem::U8 => {
                for i in 0..row_bytes {
                    let up = out_slice[prev + i];
                    out_slice[cur + i] = in_row[i].wrapping_add(up);
                }
            }
            DeltaElem::U16 => {
                for i in (0..row_bytes).step_by(2) {
                    let a = u16::from_le_bytes([in_row[i], in_row[i + 1]]);
                    let b = u16::from_le_bytes([out_slice[prev + i], out_slice[prev + i + 1]]);
                    let v = a.wrapping_add(b).wrapping_sub(0x8080);
                    let bytes = v.to_le_bytes();
                    out_slice[cur + i] = bytes[0];
                    out_slice[cur + i + 1] = bytes[1];
                }
            }
            DeltaElem::U32 => {
                for i in (0..row_bytes).step_by(4) {
                    let a = u32::from_le_bytes([
                        in_row[i],
                        in_row[i + 1],
                        in_row[i + 2],
                        in_row[i + 3],
                    ]);
                    let b = u32::from_le_bytes([
                        out_slice[prev + i],
                        out_slice[prev + i + 1],
                        out_slice[prev + i + 2],
                        out_slice[prev + i + 3],
                    ]);
                    let v = a.wrapping_add(b).wrapping_sub(0x8080_8080);
                    let bytes = v.to_le_bytes();
                    out_slice[cur + i..cur + i + 4].copy_from_slice(&bytes);
                }
            }
        }
    }
}

/// Inverse UE5.5+ `FImageCoreDelta` (`TSCF_UEDELTA`) transform across all mips and slices.
fn undo_ue_delta(
    data: &[u8],
    w: u32,
    h: u32,
    num_slices: u32,
    num_mips: u32,
    bpp: usize,
    elem: DeltaElem,
) -> Vec<u8> {
    const MIN_PIXELS_FOR_ANY_CUT: usize = 136 * 136;
    const CUT_STRIDE_BYTES: usize = 4096;

    let mut out = vec![0u8; data.len()];
    let mut offset = 0usize;
    for mip_idx in 0..num_mips {
        let mw = (w >> mip_idx).max(1) as usize;
        let mh = (h >> mip_idx).max(1) as usize;
        let slice_bytes = mw * mh * bpp;
        let stride_bytes = mw * bpp;
        for _ in 0..num_slices {
            let in_slice = &data[offset..offset + slice_bytes];
            let out_slice = &mut out[offset..offset + slice_bytes];
            if mw * mh <= MIN_PIXELS_FOR_ANY_CUT {
                undo_ue_delta_tile(
                    in_slice,
                    out_slice,
                    stride_bytes,
                    DeltaTile {
                        start_x: 0,
                        strip_w: mw,
                        start_y: 0,
                        cut_h: mh,
                    },
                    bpp,
                    elem,
                );
            } else if stride_bytes <= CUT_STRIDE_BYTES {
                let num_cuts1 = delta_compute_num_cuts(mw * mh);
                let num_rows_per_cut = mh.div_ceil(num_cuts1);
                let num_cuts = mh.div_ceil(num_rows_per_cut);
                for cut_idx in 0..num_cuts {
                    let start_y = cut_idx * num_rows_per_cut;
                    let cut_h = num_rows_per_cut.min(mh - start_y);
                    undo_ue_delta_tile(
                        in_slice,
                        out_slice,
                        stride_bytes,
                        DeltaTile {
                            start_x: 0,
                            strip_w: mw,
                            start_y,
                            cut_h,
                        },
                        bpp,
                        elem,
                    );
                }
            } else {
                let num_horiz_init = stride_bytes.div_ceil(CUT_STRIDE_BYTES);
                let horiz_part_bytes =
                    (((stride_bytes + (num_horiz_init / 2)) / num_horiz_init) + 63) & !63;
                let horiz_part_pixels = (horiz_part_bytes / bpp).max(1);
                let num_horiz = mw.div_ceil(horiz_part_pixels);
                for h_idx in 0..num_horiz {
                    let start_x = h_idx * horiz_part_pixels;
                    let strip_w = horiz_part_pixels.min(mw - start_x);
                    let num_cuts1 = delta_compute_num_cuts(strip_w * mh);
                    let num_rows_per_cut = mh.div_ceil(num_cuts1);
                    let num_cuts = mh.div_ceil(num_rows_per_cut);
                    for cut_idx in 0..num_cuts {
                        let start_y = cut_idx * num_rows_per_cut;
                        let cut_h = num_rows_per_cut.min(mh - start_y);
                        undo_ue_delta_tile(
                            in_slice,
                            out_slice,
                            stride_bytes,
                            DeltaTile {
                                start_x,
                                strip_w,
                                start_y,
                                cut_h,
                            },
                            bpp,
                            elem,
                        );
                    }
                }
            }
            offset += slice_bytes;
        }
    }
    out
}

fn tsf_from_ordinal(v: i64) -> Option<&'static str> {
    match v {
        1 => Some("TSF_G8"),
        2 => Some("TSF_BGRA8"),
        3 => Some("TSF_BGRE8"),
        4 => Some("TSF_RGBA16"),
        5 => Some("TSF_RGBA16F"),
        6 => Some("TSF_RGBA8"),
        7 => Some("TSF_RGBE8"),
        8 => Some("TSF_G16"),
        9 => Some("TSF_RGBA32F"),
        10 => Some("TSF_R16F"),
        11 => Some("TSF_R32F"),
        _ => None,
    }
}

fn prop_to_tsf_name_only(p: &Prop) -> Option<String> {
    match p {
        Prop::Name(s) | Prop::Str(s) => {
            let short = s.rsplit("::").next().unwrap_or(s);
            if short.is_empty() || short == "TSF_Invalid" || short == "None" {
                None
            } else {
                Some(short.to_string())
            }
        }
        _ => None,
    }
}

fn prop_to_tsf(p: &Prop) -> Option<String> {
    match p {
        Prop::Name(_) | Prop::Str(_) => prop_to_tsf_name_only(p),
        Prop::Int(v) => tsf_from_ordinal(*v).map(str::to_string),
        _ => None,
    }
}

fn skip_tagged_type_tree(r: &mut BinaryReader, ctx: &Ctx, depth: usize) -> Result<String> {
    if depth >= 64 {
        return Err(ParseError::InvalidData {
            offset: r.position(),
            message: "property type tree nesting exceeds limit (64)".into(),
        });
    }
    let name = ctx.name(r)?;
    let n = r.read_i32()?;
    if !(0..=16).contains(&n) {
        return Err(ParseError::InvalidData {
            offset: r.position(),
            message: format!("property type `{name}` has {n} inner types"),
        });
    }
    for _ in 0..n {
        skip_tagged_type_tree(r, ctx, depth + 1)?;
    }
    Ok(name)
}

/// Scan tagged properties starting at `offset` in `data` for a property named `target_name`
/// with type `target_type`, returning its serialized value slice.
fn find_tagged_prop_slice<'a>(
    ctx: &Ctx,
    data: &'a [u8],
    offset: u64,
    target_name: &str,
    target_type: &str,
) -> Result<Option<&'a [u8]>> {
    let mut r = BinaryReader::new(data);
    r.seek(offset);
    for _ in 0..100_000 {
        let name = ctx.name(&mut r)?;
        if name == "None" {
            return Ok(None);
        }
        let type_name;
        let size;
        if ctx.ue5 >= VER_UE5_PROPERTY_TAG_COMPLETE_TYPE_NAME {
            type_name = skip_tagged_type_tree(&mut r, ctx, 0)?;
            size = r.read_i32()?;
            let flags = r.read_u8()?;
            if flags & 0x01 != 0 {
                r.read_i32()?;
            }
            if flags & 0x02 != 0 {
                r.skip(16)?;
            }
            if flags & 0x04 != 0 {
                let ext = r.read_u8()?;
                if ext & 0x02 != 0 {
                    r.skip(2)?;
                }
            }
        } else {
            type_name = ctx.name(&mut r)?;
            size = r.read_i32()?;
            r.read_i32()?;
            match type_name.as_str() {
                "StructProperty" => {
                    ctx.name(&mut r)?;
                    if ctx.ue4 >= VER_UE4_STRUCT_GUID_IN_PROPERTY_TAG {
                        r.skip(16)?;
                    }
                }
                "BoolProperty" => {
                    r.read_u8()?;
                }
                "ByteProperty" | "EnumProperty" | "OptionalProperty" => {
                    ctx.name(&mut r)?;
                }
                "ArrayProperty" if ctx.ue4 >= VER_UE4_ARRAY_PROPERTY_INNER_TAGS => {
                    ctx.name(&mut r)?;
                }
                "SetProperty" if ctx.ue4 >= VER_UE4_PROPERTY_TAG_SET_MAP_SUPPORT => {
                    ctx.name(&mut r)?;
                }
                "MapProperty" if ctx.ue4 >= VER_UE4_PROPERTY_TAG_SET_MAP_SUPPORT => {
                    ctx.name(&mut r)?;
                    ctx.name(&mut r)?;
                }
                _ => {}
            }
            if ctx.ue4 >= VER_UE4_PROPERTY_GUID_IN_PROPERTY_TAG && r.read_u8()? != 0 {
                r.skip(16)?;
            }
            if ctx.ue5 >= VER_UE5_PROPERTY_TAG_EXTENSION {
                let ext = r.read_u8()?;
                if ext & 0x02 != 0 {
                    r.skip(2)?;
                }
            }
        }
        if size < 0 || size as usize > r.remaining() {
            return Err(ParseError::InvalidData {
                offset: r.position(),
                message: format!("property `{name}` claims {size} bytes"),
            });
        }
        let val_bytes = r.read_bytes(size as usize)?;
        if name == target_name && type_name == target_type {
            return Ok(Some(val_bytes));
        }
    }
    Ok(None)
}

/// Recover `Source.LayerFormat[0]`'s `FName` string directly from the export's tagged bytes
/// when `Format` is absent/invalid (UE5.4+ `props.rs` reads `ArrayProperty(ByteProperty)` as `u8`).
fn recover_layer_format_fname(
    ctx: &Ctx,
    props_bytes: &[u8],
    props_start: u64,
) -> Result<Option<String>> {
    let Some(source_slice) =
        find_tagged_prop_slice(ctx, props_bytes, props_start, "Source", "StructProperty")?
    else {
        return Ok(None);
    };
    let Some(lf_slice) =
        find_tagged_prop_slice(ctx, source_slice, 0, "LayerFormat", "ArrayProperty")?
    else {
        return Ok(None);
    };
    let mut ar = BinaryReader::new(lf_slice);
    let count = ar.read_i32()?;
    if count <= 0 {
        return Ok(None);
    }
    let expected = (count as usize)
        .checked_mul(8)
        .and_then(|b| b.checked_add(4));
    if expected != Some(lf_slice.len()) {
        return Ok(None);
    }
    let fname = ctx.name(&mut ar)?;
    let short = fname.rsplit("::").next().unwrap_or(&fname);
    if short.is_empty() || short == "TSF_Invalid" || short == "None" {
        Ok(None)
    } else {
        Ok(Some(short.to_string()))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SourceCompression {
    None,
    Png,
    Jpeg,
    UeJpeg,
    UeDelta,
}

fn parse_source_compression(src: Option<&Props>) -> Result<SourceCompression> {
    let get = |k: &str| src.and_then(|s| s.get(k));
    let comp = match get("CompressionFormat") {
        Some(Prop::Name(s)) | Some(Prop::Str(s)) => match s.rsplit("::").next().unwrap_or(s) {
            "" | "None" | "TSCF_None" => SourceCompression::None,
            "TSCF_PNG" => SourceCompression::Png,
            "TSCF_JPEG" => SourceCompression::Jpeg,
            "TSCF_UEJPEG" => SourceCompression::UeJpeg,
            "TSCF_UEDELTA" => SourceCompression::UeDelta,
            other => {
                return Err(ParseError::Unsupported(format!(
                    "uncooked texture source compression {other:?} is not supported"
                )));
            }
        },
        Some(Prop::Int(v)) => match v {
            0 => SourceCompression::None,
            1 => SourceCompression::Png,
            2 => SourceCompression::Jpeg,
            3 => SourceCompression::UeJpeg,
            4 => SourceCompression::UeDelta,
            other => {
                return Err(ParseError::Unsupported(format!(
                    "uncooked texture source compression ordinal {other} is not supported"
                )));
            }
        },
        _ => SourceCompression::None,
    };
    if comp == SourceCompression::None && get("bPNGCompressed").and_then(|p| p.as_i64()) == Some(1)
    {
        return Ok(SourceCompression::Png);
    }
    Ok(comp)
}

fn source_format_info(format: &str) -> Result<(usize, DeltaElem)> {
    match format {
        "TSF_G8" => Ok((1, DeltaElem::U8)),
        "TSF_BGRA8"
        | "TSF_RGBA8"
        | "TSF_RGBA8_DEPRECATED"
        | "TSF_BGRE8"
        | "TSF_RGBE8"
        | "TSF_RGBE8_DEPRECATED" => Ok((4, DeltaElem::U8)),
        "TSF_G16" | "TSF_R16F" => Ok((2, DeltaElem::U16)),
        "TSF_RGBA16" | "TSF_RGBA16F" => Ok((8, DeltaElem::U16)),
        "TSF_R32F" => Ok((4, DeltaElem::U32)),
        "TSF_RGBA32F" => Ok((16, DeltaElem::U32)),
        other => Err(ParseError::Unsupported(format!(
            "uncooked texture source format {other:?} is not decoded"
        ))),
    }
}

fn decode_source_slice(format: &str, bytes: &[u8], w: u32, h: u32) -> Result<Vec<u8>> {
    match format {
        "TSF_G8" => texture::decode(TextureFormat::G8, bytes, w, h),
        "TSF_BGRA8" => texture::decode(TextureFormat::Bgra8, bytes, w, h),
        "TSF_RGBA8" | "TSF_RGBA8_DEPRECATED" => texture::decode(TextureFormat::Rgba8, bytes, w, h),
        "TSF_G16" => texture::decode_g16(bytes, w as usize, h as usize),
        "TSF_RGBA16" => texture::decode_rgba16(bytes, w, h),
        "TSF_RGBA16F" => texture::decode(TextureFormat::FloatRgba, bytes, w, h),
        "TSF_RGBA32F" => texture::decode_float32_rgba(bytes, w, h),
        "TSF_R16F" => texture::decode_r16f(bytes, w, h),
        "TSF_R32F" => texture::decode_r32f(bytes, w, h),
        "TSF_BGRE8" => texture::decode_bgre8(bytes, w, h),
        "TSF_RGBE8" | "TSF_RGBE8_DEPRECATED" => texture::decode_rgbe8(bytes, w, h),
        other => Err(ParseError::Unsupported(format!(
            "uncooked texture source format {other:?} is not decoded"
        ))),
    }
}

fn decode_compressed_source_image(
    format: &str,
    swap_bgra: bool,
    dyn_img: image::DynamicImage,
    w: u32,
    h: u32,
    num_slices: u32,
) -> Result<Vec<Vec<IrTextureMip>>> {
    let expected_h = h
        .checked_mul(num_slices)
        .ok_or_else(|| ParseError::InvalidData {
            offset: 0,
            message: "compressed texture source height overflow".into(),
        })?;
    let dims = (dyn_img.width(), dyn_img.height());
    let actual_slices = if num_slices == 1 && dims == (w, h) {
        1
    } else if num_slices > 1 && dims == (w, expected_h) {
        num_slices
    } else {
        return Err(ParseError::Unsupported(format!(
            "texture source image is {dims:?}, expected ({w}, {expected_h})"
        )));
    };

    let rgba_all: Vec<u8> = match format {
        "TSF_G16" => {
            let luma = dyn_img.to_luma16();
            let mut out = Vec::with_capacity(
                (dims.0 as usize)
                    .saturating_mul(dims.1 as usize)
                    .saturating_mul(4),
            );
            for p in luma.as_raw() {
                let g = (*p >> 8) as u8;
                out.extend_from_slice(&[g, g, g, 255]);
            }
            out
        }
        "TSF_RGBA16" => {
            let rgba16 = dyn_img.to_rgba16();
            let mut out = Vec::with_capacity(
                (dims.0 as usize)
                    .saturating_mul(dims.1 as usize)
                    .saturating_mul(4),
            );
            for c in rgba16.as_raw() {
                out.push((*c >> 8) as u8);
            }
            out
        }
        "TSF_G8" => {
            let luma = dyn_img.to_luma8();
            let mut out = Vec::with_capacity(
                (dims.0 as usize)
                    .saturating_mul(dims.1 as usize)
                    .saturating_mul(4),
            );
            for &g in luma.as_raw() {
                out.extend_from_slice(&[g, g, g, 255]);
            }
            out
        }
        "TSF_BGRA8" => {
            let mut px = dyn_img.to_rgba8().into_raw();
            if swap_bgra {
                // UE stores BGRA bytes directly into PNG RGBA channels: swap R and B
                // (UE5.8 Texture.cpp:3399 only transposes when CompressionFormat == TSCF_PNG).
                px.as_chunks_mut::<4>()
                    .0
                    .iter_mut()
                    .for_each(|p| p.swap(0, 2));
            }
            px
        }
        "TSF_RGBA8" | "TSF_RGBA8_DEPRECATED" => dyn_img.to_rgba8().into_raw(),
        "TSF_BGRE8" => {
            let raw = dyn_img.to_rgba8().into_raw();
            texture::decode_bgre8(&raw, dims.0, dims.1)?
        }
        "TSF_RGBE8" | "TSF_RGBE8_DEPRECATED" => {
            let raw = dyn_img.to_rgba8().into_raw();
            texture::decode_rgbe8(&raw, dims.0, dims.1)?
        }
        other => {
            return Err(ParseError::Unsupported(format!(
                "compressed texture source format {other:?} is not decoded"
            )));
        }
    };

    let slice_bytes = (w as usize).saturating_mul(h as usize).saturating_mul(4);
    let mut layers = Vec::with_capacity(actual_slices as usize);
    for s in 0..actual_slices as usize {
        let px = rgba_all[s * slice_bytes..(s + 1) * slice_bytes].to_vec();
        layers.push(vec![IrTextureMip::new(w, h, px)?]);
    }
    Ok(layers)
}

/// Uncooked `FTextureSource`: raw, PNG, or `TSCF_UEDELTA` across all
/// `ETextureSourceFormat`s, mips, and slices (`Texture2D`, `TextureCube`, `Texture2DArray`).
#[cfg(test)]
fn read_texture_source(name: &str, class: &str, props: &Props, bytes: &[u8]) -> Result<IrTexture> {
    read_texture_source_with_fallback(name, class, props, bytes, None)
}

fn read_texture_source_with_fallback(
    name: &str,
    class: &str,
    props: &Props,
    bytes: &[u8],
    layer_format_override: Option<&str>,
) -> Result<IrTexture> {
    let src = props.get("Source").and_then(|p| p.as_struct());
    let get = |k: &str| src.and_then(|s| s.get(k));
    let int = |k: &str| get(k).and_then(|p| p.as_i64()).unwrap_or(0);
    if let Some(num_layers) = get("NumLayers").and_then(|p| p.as_i64()) {
        if num_layers > 1 {
            return Err(ParseError::Unsupported(format!(
                "uncooked texture source with NumLayers={num_layers} (> 1) is not supported"
            )));
        }
    }
    if get("Blocks").is_some_and(|p| !p.as_array().is_empty())
        || get("BlockDataOffsets").is_some_and(|p| p.as_array().len() > 1)
    {
        return Err(ParseError::Unsupported(
            "uncooked UDIM texture source with multiple Blocks is not supported".into(),
        ));
    }
    let format = get("Format")
        .and_then(prop_to_tsf)
        .or_else(|| layer_format_override.map(str::to_string))
        .or_else(|| {
            get("LayerFormat")
                .and_then(|p| p.as_array().first())
                .and_then(prop_to_tsf_name_only)
        })
        .unwrap_or_default();
    let (w, h) = (int("SizeX"), int("SizeY"));
    let raw_slices = get("NumSlices").and_then(|p| p.as_i64()).unwrap_or(1);
    let raw_mips = get("NumMips").and_then(|p| p.as_i64()).unwrap_or(1);
    if !(1..=16384).contains(&w)
        || !(1..=16384).contains(&h)
        || !(1..=2048).contains(&raw_slices)
        || !(1..=32).contains(&raw_mips)
    {
        return Err(ParseError::Unsupported(format!(
            "texture source {w}x{h} with {raw_slices} slices and {raw_mips} mips is out of range"
        )));
    }
    let (w, h, num_slices, num_mips) = (w as u32, h as u32, raw_slices as u32, raw_mips as u32);
    let mut comp = parse_source_compression(src)?;
    if comp == SourceCompression::UeJpeg {
        return Err(ParseError::Unsupported(
            "uncooked texture source compression TSCF_UEJPEG is not supported".into(),
        ));
    }
    if comp == SourceCompression::Jpeg {
        return Err(ParseError::Unsupported(
            "uncooked texture source CompressionFormat TSCF_JPEG is not supported".into(),
        ));
    }

    let (bpp, delta_elem) = source_format_info(&format)?;
    let mut total_raw_bytes = 0usize;
    for mip_idx in 0..num_mips {
        let mw = (w >> mip_idx).max(1) as usize;
        let mh = (h >> mip_idx).max(1) as usize;
        total_raw_bytes = total_raw_bytes
            .checked_add(mw * mh * (num_slices as usize) * bpp)
            .ok_or_else(|| ParseError::InvalidData {
                offset: 0,
                message: "texture source byte length overflow".into(),
            })?;
    }

    // Handle historical UE5 bug where CompressionFormat == TSCF_PNG without PNG data.
    if comp == SourceCompression::Png
        && get("bPNGCompressed").and_then(|p| p.as_i64()) != Some(1)
        && !bytes.starts_with(b"\x89PNG")
        && bytes.len() == total_raw_bytes
    {
        comp = SourceCompression::None;
    }

    let kind = if class == "TextureCube" || class == "TextureCubeArray" {
        TextureKind::Cube
    } else if class == "Texture2DArray" || num_slices > 1 {
        TextureKind::Array2D
    } else {
        TextureKind::Tex2D
    };

    let layers: Vec<Vec<IrTextureMip>> = match comp {
        SourceCompression::Png => {
            let img = image::load_from_memory_with_format(bytes, image::ImageFormat::Png)
                .map_err(|e| ParseError::Unsupported(format!("texture source PNG: {e}")))?;
            let swap_bgra = format == "TSF_BGRA8";
            decode_compressed_source_image(&format, swap_bgra, img, w, h, num_slices)?
        }
        SourceCompression::Jpeg => {
            return Err(ParseError::Unsupported(
                "uncooked texture source CompressionFormat TSCF_JPEG is not supported".into(),
            ));
        }
        SourceCompression::UeDelta | SourceCompression::None => {
            let slice_in = bytes
                .get(..total_raw_bytes)
                .ok_or_else(|| ParseError::InvalidData {
                    offset: 0,
                    message: format!(
                        "texture source has {} bytes, expected {total_raw_bytes}",
                        bytes.len()
                    ),
                })?;
            let decoded_buf;
            let raw = if comp == SourceCompression::UeDelta {
                decoded_buf = undo_ue_delta(slice_in, w, h, num_slices, num_mips, bpp, delta_elem);
                decoded_buf.as_slice()
            } else {
                slice_in
            };
            let mut per_slice: Vec<Vec<IrTextureMip>> = (0..num_slices)
                .map(|_| Vec::with_capacity(num_mips as usize))
                .collect();
            let mut off = 0usize;
            for mip_idx in 0..num_mips {
                let mw = (w >> mip_idx).max(1);
                let mh = (h >> mip_idx).max(1);
                let slice_bytes = (mw as usize) * (mh as usize) * bpp;
                for slice_vec in &mut per_slice {
                    let pixels =
                        decode_source_slice(&format, &raw[off..off + slice_bytes], mw, mh)?;
                    slice_vec.push(IrTextureMip::new(mw, mh, pixels)?);
                    off += slice_bytes;
                }
            }
            per_slice
        }
        SourceCompression::UeJpeg => unreachable!(),
    };

    let mut tex = IrTexture::new(name);
    tex.kind = kind;
    if kind == TextureKind::Tex2D && layers.len() == 1 {
        for mip in layers.into_iter().next().unwrap_or_default() {
            tex.push_mip(mip)?;
        }
    } else {
        for layer in layers {
            tex.push_layer(layer)?;
        }
    }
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
        w.write_u8(0); // EClassSerializationControlExtension::NoExtension (UE 5.4+)
                       // Tagged None terminator for UTexture2D object props.
        w.write_i32(0); // Name index 0 ("None")
        w.write_i32(0); // Number
        w.write_i32(0); // skip_object_guid -> has_guid = false (bool32)
        w.write_u16(1); // UTexture FStripDataFlags (EditorDataStripped)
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
                package_flags: 0x8000_0000, // PKG_FILTER_EDITOR_ONLY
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
    fn inline_mip_cannot_borrow_dimensions_from_next_export() {
        let (pkg, mut export, data) = ue54_texture_pkg(0, None, Some((1, 1, &[0, 0, 255, 255])));
        export.serial_size -= 12;
        assert!(read_texture(&pkg, &export, &data, None).is_err());
        export.serial_size += 12;
        let tex = read_texture(&pkg, &export, &data, None).unwrap();
        assert_eq!(tex.mips[0].pixels, [255, 0, 0, 255]);
    }

    #[test]
    fn optional_top_mip_comes_from_uptnl() {
        // Bulk flags: at end of file, separate file, optional, no offset fix-up.
        let mut header = 0x10901u32.to_le_bytes().to_vec();
        header.extend([4i32, 4].iter().flat_map(|v| v.to_le_bytes()));
        header.extend(2i64.to_le_bytes());
        let uptnl = [9, 9, 1, 2, 3, 4];
        for (file, expected) in [
            (Some(&uptnl[..]), Some(&uptnl[2..])),
            (Some(&uptnl[..3]), None),
            (None, None),
        ] {
            let files = BulkFiles {
                data: &header,
                ubulk: None,
                uptnl: file,
                start: 0,
                ue4: 522,
            };
            let got = read_bulk_inflated(&mut BinaryReader::new(&header), &files).unwrap();
            assert_eq!(got.as_deref(), expected);
        }
    }

    #[test]
    fn a_compressed_mip_is_inflated() {
        use std::io::Write;
        let pixels = [0u8, 0, 255, 255]; // BGRA red
        let mut zlib = flate2::write::ZlibEncoder::new(Vec::new(), Default::default());
        zlib.write_all(&pixels).unwrap();
        let packed = zlib.finish().unwrap();
        let (small, full) = (packed.len() as i64, pixels.len() as i64);
        // Tag, block size, both total sizes, then both sizes of the only block.
        let head = [PACKAGE_FILE_TAG as i64, 1 << 17, small, full, small, full];
        let mut chunk: Vec<u8> = head.iter().flat_map(|v| v.to_le_bytes()).collect();
        chunk.extend(packed);
        let (pkg, export, mut data) = ue54_texture_pkg(0, None, Some((1, 1, &chunk)));
        // The 20-byte bulk header sits before the payload and the mip's size.
        let flags = data.len() - 12 - chunk.len() - 20;
        data[flags] = 2; // BULKDATA_SerializeCompressedZLIB
        let tex = read_texture(&pkg, &export, &data, None).unwrap();
        assert_eq!(tex.mips[0].pixels, [255, 0, 0, 255]);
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
        let tex = read_texture_source("T", "Texture2D", &props, &png).unwrap();
        assert_eq!(tex.mips[0].pixels, [30, 20, 10, 255, 3, 2, 1, 4]);
        // Wrong size is rejected rather than silently stretched.
        assert!(read_texture_source(
            "T",
            "Texture2D",
            &source_props("TSF_BGRA8", 4, 4, true),
            &png
        )
        .is_err());
    }

    #[test]
    fn texture_source_raw_g8_rgba16f_and_unknown_format() {
        let props = source_props("ETextureSourceFormat::TSF_G8", 2, 2, false);
        let tex = read_texture_source("T", "Texture2D", &props, &[0, 64, 128, 255]).unwrap();
        assert_eq!((tex.width, tex.height), (2, 2));
        assert_eq!(&tex.mips[0].pixels[4..8], &[64, 64, 64, 255]);
        let props_f16 = source_props("TSF_RGBA16F", 2, 2, false);
        let tex_f16 = read_texture_source("T", "Texture2D", &props_f16, &[0; 32]).unwrap();
        assert_eq!((tex_f16.width, tex_f16.height), (2, 2));
        let props_bad = source_props("TSF_Invalid", 2, 2, false);
        assert!(read_texture_source("T", "Texture2D", &props_bad, &[0; 64]).is_err());
    }

    #[test]
    fn texture_source_png_multislice_rejects_single_slice_image() {
        use crate::assets::ue45::props::Prop;
        let img = image::RgbaImage::from_raw(2, 2, vec![255u8; 16]).unwrap();
        let mut png = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        for (class, slices) in [("TextureCube", 6i64), ("Texture2DArray", 2i64)] {
            let src = Props(vec![
                ("SizeX".into(), Prop::Int(2)),
                ("SizeY".into(), Prop::Int(2)),
                ("NumSlices".into(), Prop::Int(slices)),
                ("Format".into(), Prop::Name("TSF_RGBA8".into())),
                ("bPNGCompressed".into(), Prop::Bool(true)),
            ]);
            let props = Props(vec![(
                "Source".into(),
                Prop::Struct("TextureSource".into(), src),
            )]);
            let err = read_texture_source("T", class, &props, &png).unwrap_err();
            assert!(
                matches!(err, ParseError::Unsupported(_)),
                "expected Unsupported for 1-slice PNG with {class} NumSlices={slices}, got {err:?}"
            );
        }
    }
}
