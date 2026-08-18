//! End-to-end test for the UE1 `UTexture` reader: a synthetic package with a
//! P8 texture and its referenced `UPalette` export, exercising read -> IR ->
//! PNG export.

use unrealizer_core::assets::ue1;
use unrealizer_core::binary::BinaryWriter;
use unrealizer_core::export::png;
use unrealizer_core::package::compact_index::write_compact_index;
use unrealizer_core::package::{Package, PACKAGE_FILE_TAG};

fn ci(b: &mut Vec<u8>, v: i32) {
    let mut w = BinaryWriter::new();
    write_compact_index(&mut w, v);
    b.extend_from_slice(&w.into_bytes());
}

fn fstring(b: &mut Vec<u8>, s: &str) {
    ci(b, s.len() as i32 + 1);
    b.extend_from_slice(s.as_bytes());
    b.push(0);
}

fn fname(b: &mut Vec<u8>, idx: i32) {
    ci(b, idx);
}

fn i32(b: &mut Vec<u8>, v: i32) {
    b.extend_from_slice(&v.to_le_bytes());
}

fn u32(b: &mut Vec<u8>, v: u32) {
    b.extend_from_slice(&v.to_le_bytes());
}

fn u16(b: &mut Vec<u8>, v: u16) {
    b.extend_from_slice(&v.to_le_bytes());
}

fn u8(b: &mut Vec<u8>, v: u8) {
    b.push(v);
}

/// UTexture export: `Format` = P8, `Palette` = object ref to export 1, then
/// one 2x2 mip whose indices sample palette entries 0-3.
fn texture_data() -> Vec<u8> {
    let mut b = Vec::new();
    // Script property list.
    fname(&mut b, 7); // "Format"
    u8(&mut b, 0x01); // Byte, DataSize 1
    u8(&mut b, 0); // TEXF_P8
    fname(&mut b, 8); // "Palette"
    u8(&mut b, 0x05); // Object, DataSize 1
    ci(&mut b, 2); // object ref -> export 1 (raw index 2)
    fname(&mut b, 0); // "None" terminator

    // Native TArray<FMipmap>: 1 mip.
    ci(&mut b, 1);
    // FMipmap: TLazyArray<byte> data, then dims and log2 sizes.
    i32(&mut b, 0); // skip position (version 68 > 61)
    ci(&mut b, 4); // data length
    b.extend_from_slice(&[0, 1, 2, 3]);
    i32(&mut b, 2); // USize
    i32(&mut b, 2); // VSize
    u8(&mut b, 1); // UBits
    u8(&mut b, 1); // VBits
    b
}

/// UPalette export: empty property list + 256 RGBA colors.
fn palette_data() -> Vec<u8> {
    let mut b = Vec::new();
    fname(&mut b, 0); // empty property list
    ci(&mut b, 256);
    for i in 0..256 {
        let (r, g, bl, a) = match i {
            0 => (255, 0, 0, 255),
            1 => (0, 255, 0, 255),
            2 => (0, 0, 255, 255),
            3 => (255, 255, 255, 255),
            _ => (0, 0, 0, 255),
        };
        u8(&mut b, r);
        u8(&mut b, g);
        u8(&mut b, bl);
        u8(&mut b, a);
    }
    b
}

fn build_package() -> Vec<u8> {
    let names = [
        "None",
        "Engine",
        "Class",
        "Texture",
        "Palette",
        "MyTex",
        "MyPal",
        "Format",
        "Palette",
    ];
    let tex = texture_data();
    let pal = palette_data();

    let mut h = Vec::new();
    u32(&mut h, PACKAGE_FILE_TAG);
    u16(&mut h, 68); // version -> UE1
    u16(&mut h, 0); // licensee
    u32(&mut h, 0); // package flags (UE1/UE2 have no folder-name field)
    i32(&mut h, names.len() as i32); // name count
    let name_offset_pos = h.len();
    u32(&mut h, 0); // name offset (patched)
    i32(&mut h, 2); // export count
    let export_offset_pos = h.len();
    u32(&mut h, 0); // export offset (patched)
    i32(&mut h, 2); // import count
    let import_offset_pos = h.len();
    u32(&mut h, 0); // import offset (patched)
    u32(&mut h, 0); // guid
    u32(&mut h, 0);
    u32(&mut h, 0);
    u32(&mut h, 0);
    i32(&mut h, 0); // generation count

    let mut imports = Vec::new();
    for object_name in [3i32, 4i32] {
        ci(&mut imports, 1); // class_package -> "Engine"
        ci(&mut imports, 2); // class_name -> "Class"
        i32(&mut imports, 0); // outer (plain int32 PackageIndex)
        ci(&mut imports, object_name); // "Texture" / "Palette"
    }

    let mut name_table = Vec::new();
    for name in names {
        fstring(&mut name_table, name);
        u32(&mut name_table, 0);
    }

    let import_offset = h.len() as u32;
    let name_offset = (import_offset as usize + imports.len()) as u32;
    let tex_offset = (name_offset as usize + name_table.len()) as i32;
    let pal_offset = tex_offset + tex.len() as i32;
    let export_offset = (pal_offset as usize + pal.len()) as u32;

    let mut exports = Vec::new();
    ci(&mut exports, -1); // class -> import 0 ("Texture")
    ci(&mut exports, 0); // super
    i32(&mut exports, 0); // outer (plain int32 PackageIndex)
    ci(&mut exports, 5); // object_name -> "MyTex"
    u32(&mut exports, 0); // flags
    ci(&mut exports, tex.len() as i32);
    ci(&mut exports, tex_offset);
    ci(&mut exports, -2); // class -> import 1 ("Palette")
    ci(&mut exports, 0);
    i32(&mut exports, 0); // outer (plain int32 PackageIndex)
    ci(&mut exports, 6); // object_name -> "MyPal"
    u32(&mut exports, 0);
    ci(&mut exports, pal.len() as i32);
    ci(&mut exports, pal_offset);

    let mut out = h;
    out[name_offset_pos..name_offset_pos + 4].copy_from_slice(&name_offset.to_le_bytes());
    out[export_offset_pos..export_offset_pos + 4].copy_from_slice(&export_offset.to_le_bytes());
    out[import_offset_pos..import_offset_pos + 4].copy_from_slice(&import_offset.to_le_bytes());
    out.extend_from_slice(&imports);
    out.extend_from_slice(&name_table);
    out.extend_from_slice(&tex);
    out.extend_from_slice(&pal);
    out.extend_from_slice(&exports);
    out
}

#[test]
fn reads_ue1_p8_texture_into_ir() {
    let data = build_package();
    let pkg = Package::parse(&data).expect("parse package");
    let texture = ue1::read_texture(&pkg, &data).expect("read texture");

    assert_eq!(texture.name, "MyTex");
    assert_eq!(texture.width, 2);
    assert_eq!(texture.height, 2);
    assert_eq!(texture.mips.len(), 1);

    let mip = texture.base().unwrap();
    assert_eq!(mip.width, 2);
    assert_eq!(mip.height, 2);
    // Indices [0,1,2,3] -> red, green, blue, white.
    assert_eq!(
        mip.pixels,
        vec![
            255, 0, 0, 255, // top-left
            0, 255, 0, 255, // top-right
            0, 0, 255, 255, // bottom-left
            255, 255, 255, 255, // bottom-right
        ]
    );
}

#[test]
fn exports_ue1_p8_texture_to_png() {
    let data = build_package();
    let pkg = Package::parse(&data).expect("parse package");
    let texture = ue1::read_texture(&pkg, &data).expect("read texture");

    let bytes = png::encode_texture_png(&texture).expect("encode PNG");
    assert_eq!(&bytes[..8], &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);

    let (width, height, pixels) = png::decode_png_rgba(&bytes).expect("decode PNG");
    assert_eq!((width, height), (2, 2));
    assert_eq!(pixels, texture.base().unwrap().pixels);
}
