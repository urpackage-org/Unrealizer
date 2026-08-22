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

use crate::binary::BinaryReader;
use crate::codecs::texture::{self, TextureFormat};
use crate::error::{ParseError, Result};
use crate::ir::{IrTexture, IrTextureMip};
use crate::package::compact_index::read_compact_index;
use crate::package::property_tag::{read_property_list, PropertyTag};
use crate::package::Package;

/// `BULKDATA_StoreInSeparateFile`: the payload lives in a separate texture
/// file cache (`.tfc`), not inline in this archive.
const BULKDATA_STORE_IN_SEPARATE_FILE: u32 = 0x1;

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

fn resolve_format(props: &[PropertyTag]) -> Result<TextureFormat> {
    let tag = props
        .iter()
        .find(|t| t.name == "Format")
        .ok_or_else(|| ParseError::InvalidData {
            offset: 0,
            message: "Texture2D has no Format property".into(),
        })?;
    let ordinal = tag.as_byte().ok_or_else(|| ParseError::InvalidData {
        offset: 0,
        message: "Format property has no value byte".into(),
    })?;
    format_from_ordinal(ordinal).ok_or(ParseError::UnsupportedCompression {
        codec: "UE3 EPixelFormat (HDR float / render-target / V8U8 formats aren't decoded)",
    })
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

    let mut r = BinaryReader::new(data);
    r.seek(export.serial_offset as u64);
    let props = read_property_list(&mut r, &package.names)?;
    let format = resolve_format(&props)?;

    let mip_count = read_compact_index(&mut r)?;
    if !(0..=MAX_MIP_LEVELS).contains(&mip_count) {
        return Err(ParseError::InvalidData {
            offset: r.position(),
            message: format!("implausible mip count {mip_count}"),
        });
    }

    let mut mips = Vec::with_capacity(mip_count as usize);
    for _ in 0..mip_count {
        let bulk_flags = r.read_u32()?;
        let element_count = r.read_i32()?;
        let _bulk_data_size_on_disk = r.read_i32()?;
        let _bulk_data_offset_in_file = r.read_i32()?;

        if bulk_flags & BULKDATA_STORE_IN_SEPARATE_FILE != 0 || element_count <= 0 {
            return Err(ParseError::UnsupportedCompression {
                codec: "UE3 streamed bulk data (texture file cache / .tfc)",
            });
        }

        let mip_bytes = r.read_bytes(element_count as usize)?;
        let width = r.read_i32()?;
        let height = r.read_i32()?;
        if width <= 0 || height <= 0 {
            return Err(ParseError::InvalidData {
                offset: r.position(),
                message: format!("implausible mip dimensions {width}x{height}"),
            });
        }
        let (width, height) = (width as u32, height as u32);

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

        let rgba8 = texture::decode(format, mip_bytes, width, height)?;
        mips.push(IrTextureMip::new(width, height, rgba8)?);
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
    use crate::package::compact_index::write_compact_index;
    use crate::package::{
        EngineGeneration, ExportEntry, NameTableEntry, ObjectRef, PackageHeader, PACKAGE_FILE_TAG,
    };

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
        // 0=None 1=Format 2=ByteProperty 3=EPixelFormat
        let ns = names(&["None", "Format", "ByteProperty", "EPixelFormat"]);

        let mut w = BinaryWriter::new();
        let offset = w.position();
        write_compact_index(&mut w, 1); // "Format"
        write_compact_index(&mut w, 2); // "ByteProperty"
        write_compact_index(&mut w, 1); // size
        write_compact_index(&mut w, 0); // array index
        write_compact_index(&mut w, 3); // enum name
        w.write_u8(7); // PF_DXT5
        write_compact_index(&mut w, 0); // "None" terminator

        write_compact_index(&mut w, 1); // mip count
        w.write_u32(0); // bulk data flags (inline)
        w.write_i32(16); // element count: one 4x4 DXT5 block = 16 bytes
        w.write_i32(16); // size on disk (unused)
        w.write_i32(-1); // offset in file (unused for inline)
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
        let ns = names(&["None", "Format", "ByteProperty", "EPixelFormat"]);
        let mut w = BinaryWriter::new();
        let offset = w.position();
        write_compact_index(&mut w, 1);
        write_compact_index(&mut w, 2);
        write_compact_index(&mut w, 1);
        write_compact_index(&mut w, 0);
        write_compact_index(&mut w, 3);
        w.write_u8(5); // PF_DXT1
        write_compact_index(&mut w, 0);

        write_compact_index(&mut w, 1); // mip count
        w.write_u32(BULKDATA_STORE_IN_SEPARATE_FILE);
        w.write_i32(8);
        w.write_i32(8);
        w.write_i32(1234); // offset into the .tfc, not this file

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
