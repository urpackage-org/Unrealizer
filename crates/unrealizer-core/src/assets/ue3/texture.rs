//! UE3 `UTexture2D` deserialization.
//!
//! Like UE1/2, the property loop runs first (`package::property_tag`),
//! then `UTexture2D::Serialize` appends a custom tail: a compact-index
//! counted `Mips` array of `FTexture2DMipMap { Data: FByteBulkData, SizeX:
//! i32, SizeY: i32 }`.
//!
//! Scope boundary: only *inline* bulk data is supported — i.e. the mip's
//! pixel bytes stored directly in this archive stream, which covers
//! uncooked/editor packages and many simple cooked ones. Streamed bulk
//! data (`BULKDATA_StoreInSeparateFile`, pointing into a separate texture
//! file cache `.tfc`) is detected and reported as a clear
//! `UnsupportedCompression` error rather than misread as garbage — the
//! `.tfc` format itself isn't implemented. `EPixelFormat`'s ordinal-to-name
//! mapping is widely reproduced across UE3/UDK headers and modding tools
//! (higher confidence than the UE1/2 `Format` heuristics — see
//! `_config/prior-art.md`), but is still unverified against real UE3
//! package samples, none of which exist in `test-assets/` yet.

use crate::binary::{BinaryReader, Endianness};
use crate::codecs::texture::{self, TextureFormat};
use crate::compression::{self, CompressionCodec};
use crate::error::{ParseError, Result};
use crate::ir::{IrTexture, IrTextureMip};
use crate::package::property_tag::PropertyTag;
use crate::package::{NameTableEntry, Package};

/// `BULKDATA_StoreInSeparateFile`: the payload lives in a separate texture
/// file cache (`.tfc`), not inline in this archive.
const BULKDATA_STORE_IN_SEPARATE_FILE: u32 = 0x1;
const BULKDATA_COMPRESSED_ZLIB: u32 = 0x02;
const BULKDATA_COMPRESSED_LZO: u32 = 0x10;
/// `BULKDATA_Unused`: no payload (e.g. a mip the cooker dropped).
const BULKDATA_UNUSED: u32 = 0x20;
const BULKDATA_COMPRESSED_LZX: u32 = 0x80;

const MAX_MIP_LEVELS: i32 = 32;

/// UE3 `EPixelFormat` ordinals. See the module doc comment for confidence
/// level; unmapped values (HDR float formats, render-target-only formats,
/// signed normal-map formats) return `None`.
fn format_from_ordinal(ordinal: u8) -> Option<TextureFormat> {
    match ordinal {
        2 => Some(TextureFormat::Bgra8), // PF_A8R8G8B8
        3 => Some(TextureFormat::G8),    // PF_G8
        5 => Some(TextureFormat::Dxt1),
        6 => Some(TextureFormat::Dxt3),
        7 => Some(TextureFormat::Dxt5),
        24 => Some(TextureFormat::Bc5), // PF_BC5
        _ => None,
    }
}

fn format_from_name(name: &str) -> Option<TextureFormat> {
    match name {
        "PF_A8R8G8B8" | "PF_B8G8R8A8" => Some(TextureFormat::Bgra8),
        "PF_G8" => Some(TextureFormat::G8),
        "PF_DXT1" => Some(TextureFormat::Dxt1),
        "PF_DXT3" => Some(TextureFormat::Dxt3),
        "PF_DXT5" => Some(TextureFormat::Dxt5),
        "PF_BC5" => Some(TextureFormat::Bc5),
        _ => None,
    }
}

fn resolve_format(props: &[PropertyTag]) -> Result<TextureFormat> {
    let tag = props
        .iter()
        .find(|t| t.name == "Format")
        .ok_or_else(|| ParseError::InvalidData {
            offset: 0,
            message: "Texture2D has no Format property".into(),
        })?;
    // When the ByteProperty payload holds an 8-byte FName, `read_cooked_property_list`
    // has already resolved the enum name from the package name table.
    if let Some(name) = tag.enum_name.as_deref() {
        if let Some(fmt) = format_from_name(name) {
            return Ok(fmt);
        }
    }
    let ordinal = tag.as_byte().ok_or_else(|| ParseError::InvalidData {
        offset: 0,
        message: "Format property has no value byte".into(),
    })?;
    format_from_ordinal(ordinal).ok_or(ParseError::UnsupportedCompression {
        codec: "UE3 EPixelFormat (HDR float / render-target / V8U8 formats aren't decoded)",
    })
}

fn read_fname(r: &mut BinaryReader, names: &[NameTableEntry]) -> Result<String> {
    let offset = r.position();
    let index = r.read_i32()?;
    let _number = r.read_i32()?;
    names
        .get(index.max(0) as usize)
        .map(|n| n.name.clone())
        .ok_or(ParseError::IndexOutOfRange {
            offset,
            index: index as i64,
            len: names.len(),
        })
}

/// Cooked UE3 property list: i32 FNames, i32 size/array index, no compact index.
fn read_cooked_property_list(
    r: &mut BinaryReader,
    names: &[NameTableEntry],
    version: i32,
) -> Result<Vec<PropertyTag>> {
    let mut tags = Vec::new();
    loop {
        let name = read_fname(r, names)?;
        if name == "None" {
            break;
        }
        let prop_type = read_fname(r, names)?;
        let size = r.read_i32()?;
        let array_index = r.read_i32()?;
        let mut enum_name = None;
        // FPropertyTag tail: BoolValue (int32 below ArVer 673, then byte),
        // EnumName for ByteProperty from ArVer 633.
        if prop_type == "ByteProperty" && version >= 633 {
            let _enum = read_fname(r, names)?;
        }
        let (value, bool_value) = if prop_type == "BoolProperty" {
            let v = if version < 673 {
                r.read_i32()? != 0
            } else {
                r.read_u8()? != 0
            };
            (Vec::new(), v)
        } else if prop_type == "StructProperty" {
            let _struct = read_fname(r, names)?;
            (r.read_bytes(size.max(0) as usize)?.to_vec(), false)
        } else {
            let bytes = r.read_bytes(size.max(0) as usize)?.to_vec();
            if prop_type == "ByteProperty" && bytes.len() == 8 {
                let raw: [u8; 4] = bytes[..4].try_into().unwrap();
                let idx = match r.endianness() {
                    Endianness::Little => i32::from_le_bytes(raw),
                    Endianness::Big => i32::from_be_bytes(raw),
                };
                enum_name = names.get(idx.max(0) as usize).map(|n| n.name.clone());
            }
            (bytes, false)
        };
        tags.push(PropertyTag {
            name,
            prop_type,
            struct_name: None,
            enum_name,
            array_index,
            value,
            bool_value,
        });
    }
    Ok(tags)
}

/// Read an `FByteBulkData`: `None` when the payload is not in this archive
/// (stored in a `.tfc` texture file cache, or unused).
pub(crate) fn read_bulk_payload(r: &mut BinaryReader) -> Result<Option<Vec<u8>>> {
    let flags = r.read_u32()?;
    let element_count = r.read_i32()?;
    let size_on_disk = r.read_i32()?;
    let _offset = r.read_i32()?;
    if flags & (BULKDATA_STORE_IN_SEPARATE_FILE | BULKDATA_UNUSED) != 0 {
        return Ok(None);
    }
    if element_count <= 0 {
        return Ok(Some(Vec::new()));
    }
    let on_disk = if size_on_disk > 0 {
        size_on_disk as usize
    } else {
        element_count as usize
    };
    let raw = r.read_bytes(on_disk)?.to_vec();
    let endianness = r.endianness();
    if flags & BULKDATA_COMPRESSED_LZO != 0 {
        return compression::decompress_ue3_chunk(
            &raw,
            element_count as usize,
            CompressionCodec::Lzo,
            endianness,
        )
        .map(Some);
    }
    if flags & BULKDATA_COMPRESSED_ZLIB != 0 {
        return compression::decompress_ue3_chunk(
            &raw,
            element_count as usize,
            CompressionCodec::Zlib,
            endianness,
        )
        .map(Some);
    }
    if flags & BULKDATA_COMPRESSED_LZX != 0 {
        return compression::decompress_ue3_chunk(
            &raw,
            element_count as usize,
            CompressionCodec::Lzx,
            endianness,
        )
        .map(Some);
    }
    Ok(Some(raw))
}

fn expected_mip_bytes(format: TextureFormat, width: u32, height: u32) -> usize {
    let (w, h) = (width as usize, height as usize);
    match format {
        TextureFormat::G8 => w * h,
        TextureFormat::Bgra8 => w * h * 4,
        TextureFormat::Dxt1 | TextureFormat::Bc4 => w.div_ceil(4) * h.div_ceil(4) * 8,
        TextureFormat::Dxt3 | TextureFormat::Dxt5 | TextureFormat::Bc5 => {
            w.div_ceil(4) * h.div_ceil(4) * 16
        }
        _ => 0,
    }
}

pub fn read_texture(data: &[u8], package: &Package, export_index: usize) -> Result<IrTexture> {
    let export = package
        .exports
        .get(export_index)
        .ok_or(ParseError::IndexOutOfRange {
            offset: 0,
            index: export_index as i64,
            len: package.exports.len(),
        })?;

    let endianness = if package.reverse_bytes {
        Endianness::Big
    } else {
        Endianness::Little
    };
    let mut r = BinaryReader::with_endianness(data, endianness);
    r.seek(export.serial_offset as u64);
    if package.header.version >= 322 {
        let _net_index = r.read_i32()?;
    }
    let props = read_cooked_property_list(&mut r, &package.names, package.header.version)?;
    let format = resolve_format(&props)?;
    let _source_art = read_bulk_payload(&mut r)?;

    let mip_count = r.read_i32()?;
    if !(0..=MAX_MIP_LEVELS).contains(&mip_count) {
        return Err(ParseError::InvalidData {
            offset: r.position(),
            message: format!("implausible mip count {mip_count}"),
        });
    }

    // Cooked packages may keep only the lower mips inline (the top ones live
    // in a `.tfc` or were dropped); decode the inline chain that remains.
    let mut mips = Vec::with_capacity(mip_count as usize);
    let mut external = false;
    for _ in 0..mip_count {
        let payload = read_bulk_payload(&mut r)?;
        let width = r.read_i32()?;
        let height = r.read_i32()?;
        let Some(mip_bytes) = payload.filter(|b| !b.is_empty()) else {
            external = true;
            continue;
        };
        if width <= 0 || height <= 0 {
            return Err(ParseError::InvalidData {
                offset: r.position(),
                message: format!("implausible mip dimensions {width}x{height}"),
            });
        }
        let (width, height) = (width as u32, height as u32);
        let mip_bytes = if package.reverse_bytes && package.header.version == 514 {
            match texture::xbox360::untile_xbox360(format, &mip_bytes, width, height) {
                Ok(untiled) => untiled,
                // Small tail mips (<= 16px) can share a packed mip tail.
                Err(ParseError::InvalidData { .. })
                    if !mips.is_empty() && (width <= 16 || height <= 16) =>
                {
                    break
                }
                Err(e) => return Err(e),
            }
        } else {
            mip_bytes
        };

        let expected = expected_mip_bytes(format, width, height);
        if mip_bytes.len() != expected {
            return Err(ParseError::InvalidData {
                offset: r.position(),
                message: format!(
                    "mip data is {} bytes, expected {expected} for {width}x{height} \
                     (the assumed UE3 bulk-data layout may not match this package — see the module doc comment)",
                    mip_bytes.len()
                ),
            });
        }

        let rgba8 = texture::decode(format, &mip_bytes, width, height)?;
        mips.push(IrTextureMip::new(width, height, rgba8)?);
    }

    if mips.is_empty() && external {
        return Err(ParseError::UnsupportedCompression {
            codec: "UE3 streamed bulk data (texture file cache / .tfc)",
        });
    }
    if mips.is_empty() {
        return Err(ParseError::InvalidData {
            offset: r.position(),
            message: "texture has no mip levels".into(),
        });
    }

    let mut texture = IrTexture::new(export.object_name.clone());
    for mip in mips {
        texture.push_mip(mip)?;
    }
    Ok(texture)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::binary::BinaryWriter;
    use crate::package::{
        EngineGeneration, ExportEntry, NameTableEntry, ObjectRef, PackageHeader, PACKAGE_FILE_TAG,
    };

    fn write_fname(w: &mut BinaryWriter, index: i32) {
        w.write_i32(index);
        w.write_i32(0);
    }

    fn names(strings: &[&str]) -> Vec<NameTableEntry> {
        strings
            .iter()
            .map(|s| NameTableEntry {
                name: (*s).to_string(),
                ..Default::default()
            })
            .collect()
    }

    fn dummy_header() -> PackageHeader {
        PackageHeader {
            tag: PACKAGE_FILE_TAG,
            generation: EngineGeneration::Ue3,
            version: 500,
            licensee_version: 0,
            legacy_file_version: 0,
            file_version_ue4: 0,
            file_version_ue5: 0,
            total_header_size: 0,
            custom_versions: Vec::new(),
            folder_name: "None".into(),
            package_flags: 0,
            name_count: 0,
            name_offset: 0,
            export_count: 0,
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
        }
    }

    fn dummy_export(offset: usize) -> ExportEntry {
        ExportEntry {
            class: ObjectRef::Null,
            super_field: ObjectRef::Null,
            archetype: ObjectRef::Null,
            outer: ObjectRef::Null,
            object_name: "Tex0".into(),
            flags: 0,
            serial_size: 0,
            serial_offset: offset as i64,
        }
    }

    #[test]
    fn reads_dxt5_texture_with_inline_bulk_data() {
        // 0=None 1=Format 2=ByteProperty 3=PF_DXT5
        let ns = names(&["None", "Format", "ByteProperty", "PF_DXT5"]);

        let mut w = BinaryWriter::new();
        let offset = w.position();
        w.write_i32(0); // NetIndex
        write_fname(&mut w, 1); // Format
        write_fname(&mut w, 2); // ByteProperty
        w.write_i32(8);
        w.write_i32(0);
        write_fname(&mut w, 3); // PF_DXT5 value
        write_fname(&mut w, 0); // None
                                // empty SourceArt bulk
        w.write_u32(0);
        w.write_i32(0);
        w.write_i32(0);
        w.write_i32(0);

        w.write_i32(1); // mip count
        w.write_u32(0); // bulk data flags (inline)
        w.write_i32(16); // element count: one 4x4 DXT5 block = 16 bytes
        w.write_i32(16); // size on disk
        w.write_i32(-1); // offset
        w.write_bytes(&[0u8; 16]);
        w.write_i32(4);
        w.write_i32(4);

        let data = w.into_bytes();
        let package = Package {
            header: dummy_header(),
            names: ns,
            imports: Vec::new(),
            exports: vec![dummy_export(offset as usize)],
            reverse_bytes: false,
        };

        let texture = read_texture(&data, &package, 0).unwrap();
        assert_eq!(texture.width, 4);
        assert_eq!(texture.height, 4);
    }

    #[test]
    fn streamed_bulk_data_reports_clear_unsupported_error() {
        let ns = names(&["None", "Format", "ByteProperty", "PF_DXT1"]);
        let mut w = BinaryWriter::new();
        let offset = w.position();
        w.write_i32(0);
        write_fname(&mut w, 1);
        write_fname(&mut w, 2);
        w.write_i32(8);
        w.write_i32(0);
        write_fname(&mut w, 3);
        write_fname(&mut w, 0);
        w.write_u32(0);
        w.write_i32(0);
        w.write_i32(0);
        w.write_i32(0);

        w.write_i32(1); // mip count
        w.write_u32(BULKDATA_STORE_IN_SEPARATE_FILE);
        w.write_i32(8);
        w.write_i32(8);
        w.write_i32(1234); // offset into the .tfc, not this file
        w.write_i32(4); // SizeX
        w.write_i32(4); // SizeY

        let data = w.into_bytes();
        let package = Package {
            header: dummy_header(),
            names: ns,
            imports: Vec::new(),
            exports: vec![dummy_export(offset as usize)],
            reverse_bytes: false,
        };

        let err = read_texture(&data, &package, 0).unwrap_err();
        assert!(matches!(err, ParseError::UnsupportedCompression { .. }));
    }
}
