//! UE1/UE2 `UTexture` deserialization (UEViewer `UnTexture2.cpp`
//! `UTexture::Serialize`, OldUnreal `UnTex.h` `FMipmap`).
//!
//! Both generations serialize a texture export as a script-property tag list
//! followed by the native mip array; the only structural difference is that
//! UE1 may append a compressed-mipmap array when the `bHasComp` property is
//! set, and the two generations assign the `Format` property byte differently
//! for codes 6-7 (handled by `codecs::texture::resolve_format`).
//!
//! `Format` and `Palette` live in the tag list (the palette is an object
//! reference to a sibling `UPalette` export); the pixel data is the native
//! `TArray<FMipmap>` that follows. P8, raw RGB(A), L8, and DXT1/3/5 are
//! decoded to RGBA8.

use crate::assets::common::{
    ensure_count, export_class_name, export_reader, read_fname_text, read_lazy_count,
    skip_property_list, PkgReader,
};
use crate::codecs::texture::{decode_texture_data, resolve_format, TEXF_P8};
use crate::error::{ParseError, Result};
use crate::ir::{IrTexture, IrTextureMip};
use crate::package::primitives::read_fstring_compact;
use crate::package::{EngineGeneration, ExportEntry, ObjectRef, Package};

// UE1/UE2 `EPropType` ids (`info & 0xF`), mirrored from `common::skip_property_list`.
const PROP_BYTE: u8 = 1;
const PROP_INT: u8 = 2;
const PROP_BOOL: u8 = 3;
const PROP_FLOAT: u8 = 4;
const PROP_OBJECT: u8 = 5;
const PROP_NAME: u8 = 6;
const PROP_STRING: u8 = 7;
const PROP_CLASS: u8 = 8;
const PROP_ARRAY: u8 = 9;
const PROP_STRUCT: u8 = 10;
const PROP_VECTOR: u8 = 11;
const PROP_ROTATOR: u8 = 12;
const PROP_STR: u8 = 13;
const PROP_MAP: u8 = 14;
const PROP_FIXED_ARRAY: u8 = 15;

/// Properties this reader cares about on a UE1/UE2 texture export.
#[derive(Default)]
struct TextureProps {
    format: Option<u8>,
    palette: Option<ObjectRef>,
    b_has_comp: bool,
}

/// Find the first export whose class name matches (exact, case-insensitive).
fn find_export<'a>(pkg: &'a Package, class: &str) -> Result<&'a ExportEntry> {
    pkg.exports
        .iter()
        .find(|e| export_class_name(pkg, e).eq_ignore_ascii_case(class))
        .ok_or_else(|| ParseError::InvalidData {
            offset: 0,
            message: format!("no {class} export found in package"),
        })
}

/// Read a complete UE1/UE2 texture closure from a package: the first
/// `UTexture` export plus its referenced `UPalette` when the format is
/// paletted. `data` is the raw package byte stream the export offsets index
/// into.
pub fn read_texture(pkg: &Package, data: &[u8]) -> Result<IrTexture> {
    let export = find_export(pkg, "Texture")?;
    read_texture_export(pkg, export, data)
}

/// Read every `UTexture` export in the package, in export order. Each result
/// is a standalone `IrTexture` (palettes are resolved per texture).
pub fn read_all_textures(pkg: &Package, data: &[u8]) -> Result<Vec<IrTexture>> {
    pkg.exports
        .iter()
        .filter(|e| export_class_name(pkg, e).eq_ignore_ascii_case("Texture"))
        .map(|e| read_texture_export(pkg, e, data))
        .collect()
}

/// The raw `Format` property byte of a texture export, defaulting to
/// `TEXF_P8` when the tag is absent (the engine's default). Note this is the
/// on-disk code: UE1 codes 6/7 mean DXT3/DXT5 where UE2 means NODATA/DXT3.
pub fn texture_format(pkg: &Package, export: &ExportEntry, data: &[u8]) -> Result<u8> {
    let mut r = export_reader(pkg, export, data)?;
    Ok(read_texture_props(&mut r, pkg)?.format.unwrap_or(TEXF_P8))
}

/// Read one `UTexture` export and its closure into an `IrTexture`.
pub fn read_texture_export(pkg: &Package, export: &ExportEntry, data: &[u8]) -> Result<IrTexture> {
    let mut r = export_reader(pkg, export, data)?;

    let props = read_texture_props(&mut r, pkg)?;
    let raw_format = props.format.unwrap_or(TEXF_P8);
    let format = resolve_format(pkg.header.generation, raw_format)?;

    let palette = match props.palette {
        Some(ObjectRef::Export(index)) => Some(read_palette_export(pkg, data, index)?),
        Some(ObjectRef::Import(_)) | Some(ObjectRef::Null) | None => None,
    };
    if format == TEXF_P8 && palette.is_none() {
        return Err(ParseError::InvalidData {
            offset: 0,
            message: "P8 texture has no palette export reference".into(),
        });
    }

    // Native `TArray<FMipmap>`, each: TLazyArray<byte> data, then
    // USize/VSize (i32) and UBits/VBits (byte).
    let mip_count = ensure_count(r.read_array_count()?, "mipmaps")?;
    let mut texture = IrTexture::new(export.object_name.clone());
    for _ in 0..mip_count {
        let data_len = ensure_count(read_lazy_count(&mut r)?, "mip data")?;
        let indices = r.read_bytes(data_len)?.to_vec();
        let width = r.read_i32()?;
        let height = r.read_i32()?;
        let _ubits = r.read_u8()?;
        let _vbits = r.read_u8()?;

        let width = u32::try_from(width).map_err(|_| ParseError::InvalidData {
            offset: 0,
            message: format!("negative mip width {width}"),
        })?;
        let height = u32::try_from(height).map_err(|_| ParseError::InvalidData {
            offset: 0,
            message: format!("negative mip height {height}"),
        })?;

        let pixels = decode_texture_data(
            format,
            &indices,
            width as usize,
            height as usize,
            palette.as_deref(),
        )?;
        texture.push_mip(IrTextureMip {
            width,
            height,
            pixels,
        })?;
    }

    // UE1-only compressed mipmap copy: after the readable mips, a second
    // `TArray<FMipmap>` is serialized when the `bHasComp` property is set
    // (UEViewer `UTexture::Serialize`). The payloads are the same layout, so
    // skip them structurally to keep the reader aligned.
    if props.b_has_comp && pkg.header.generation == EngineGeneration::Ue1 {
        let comp_count = ensure_count(r.read_array_count()?, "compressed mipmaps")?;
        for _ in 0..comp_count {
            let data_len = ensure_count(read_lazy_count(&mut r)?, "compressed mip data")?;
            r.read_bytes(data_len)?;
            r.skip(8 + 2)?; // USize, VSize, UBits, VBits
        }
    }

    if texture.base().map(|m| m.width == 0 || m.height == 0).unwrap_or(true) {
        return Err(ParseError::InvalidData {
            offset: 0,
            message: "texture has no non-empty base mip".into(),
        });
    }

    Ok(texture)
}

/// Parse the script-property tag list, capturing `Format` (byte), `Palette`
/// (object reference) and `bHasComp` (bool) and skipping everything else with
/// the correct per-type payload width.
fn read_texture_props(r: &mut PkgReader<'_>, pkg: &Package) -> Result<TextureProps> {
    let mut props = TextureProps::default();

    loop {
        let name = read_fname_text(r, pkg)?;
        if name.eq_ignore_ascii_case("none") {
            return Ok(props);
        }

        let info = r.read_u8()?;
        let type_id = info & 0x0F;
        let is_array = info & 0x80 != 0;

        // Struct properties carry their struct type FName *before* the size
        // field (UEViewer `FPropertyTag::operator<<`).
        if type_id == PROP_STRUCT {
            let _struct_name = read_fname_text(r, pkg)?;
        }
        let data_size = read_data_size(r, info)?;

        if type_id != PROP_BOOL && is_array {
            skip_array_index(r)?;
        }

        match (type_id, name.as_str()) {
            (PROP_BYTE, "Format") => props.format = Some(r.read_u8()?),
            (PROP_OBJECT, "Palette") => {
                props.palette = Some(ObjectRef::from_raw(r.read_compact_index()?))
            }
            // UE1/UE2 store a bool's value in the tag's array flag
            // (UEViewer `FPropertyTag`: `BoolValue = IsArray`).
            (PROP_BOOL, "bHasComp") => props.b_has_comp = is_array,
            _ => skip_property_value(r, type_id, data_size)?,
        }
    }
}

/// Decode the tag's `DataSize` from info bits 4-6 (UEViewer `FPropertyTag`).
fn read_data_size(r: &mut PkgReader<'_>, info: u8) -> Result<i32> {
    Ok(match (info >> 4) & 0x07 {
        0 => 1,
        1 => 2,
        2 => 4,
        3 => 12,
        4 => 16,
        5 => r.read_u8()? as i32,
        6 => r.read_u16()? as i32,
        7 => r.read_i32()?,
        _ => unreachable!(),
    })
}

/// Skip a property tag's variable-length array index (UEViewer `FPropertyTag`).
fn skip_array_index(r: &mut PkgReader<'_>) -> Result<()> {
    let b = r.read_u8()?;
    if b >= 128 {
        let _b2 = r.read_u8()?;
        if b & 0x40 != 0 {
            r.read_u8()?;
            r.read_u8()?;
        }
    }
    Ok(())
}

/// Skip one property value payload, keyed by its type id. `data_size` is the
/// tag-declared size and is only trusted for fixed-size (struct/fixed-array)
/// payloads; variable-size types are read by their own encoding.
fn skip_property_value(r: &mut PkgReader<'_>, type_id: u8, data_size: i32) -> Result<()> {
    match type_id {
        PROP_BYTE => r.skip(1),
        PROP_INT | PROP_FLOAT => r.skip(4),
        PROP_BOOL => Ok(()),
        PROP_OBJECT | PROP_CLASS => {
            r.read_compact_index()?;
            Ok(())
        }
        PROP_NAME => {
            r.read_fname_index()?;
            Ok(())
        }
        PROP_STRING | PROP_STR => {
            read_fstring_compact(r.reader_mut())?;
            Ok(())
        }
        PROP_STRUCT | PROP_FIXED_ARRAY => r.skip(data_size as u64),
        PROP_VECTOR | PROP_ROTATOR => r.skip(12),
        PROP_ARRAY | PROP_MAP => Err(ParseError::Unsupported(format!(
            "UE1/UE2 texture property type {type_id}"
        ))),
        _ => r.skip(data_size as u64),
    }
}

/// Read the referenced `UPalette` export's 256 RGBA colors.
fn read_palette_export(pkg: &Package, data: &[u8], export_index: u32) -> Result<Vec<[u8; 4]>> {
    let export = pkg
        .exports
        .get(export_index as usize)
        .ok_or_else(|| ParseError::InvalidData {
            offset: 0,
            message: format!("palette export index {export_index} out of range"),
        })?;

    let mut r = export_reader(pkg, export, data)?;
    skip_property_list(&mut r, pkg)?; // UPalette has no script properties

    let count = ensure_count(r.read_array_count()?, "palette colors")?;
    if count != 256 {
        return Err(ParseError::InvalidData {
            offset: 0,
            message: format!("UE1 palette has {count} colors, expected 256"),
        });
    }

    let mut palette = Vec::with_capacity(count);
    for _ in 0..count {
        let color = r.read_fcolor()?;
        palette.push([color.r, color.g, color.b, color.a]);
    }
    Ok(palette)
}
