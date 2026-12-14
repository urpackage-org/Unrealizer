// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors

use std::io::{Cursor, Write};

use unrealizer_core::assets::ue45::texture::read_texture;
use unrealizer_core::binary::BinaryWriter;
use unrealizer_core::error::ParseError;
use unrealizer_core::ir::TextureKind;
use unrealizer_core::package::primitives::{write_fstring_fixed, FGuid};
use unrealizer_core::package::{
    CustomVersion, EngineGeneration, ExportEntry, ImportEntry, NameTableEntry, ObjectRef, Package,
    PackageHeader, PACKAGE_FILE_TAG,
};

const FUE5_MAIN_STREAM_GUID: (u32, u32, u32, u32) =
    (0x697D_D581, 0xE64F_41AB, 0xAA4A_51EC, 0xBEB7_B628);

fn write_fname(w: &mut BinaryWriter, idx: i32) {
    w.write_i32(idx);
    w.write_i32(0);
}

#[allow(clippy::too_many_arguments)]
fn make_pkg(
    names: &[&str],
    class_name: &str,
    obj_name: &str,
    data: Vec<u8>,
    ue4: i32,
    ue5: i32,
    package_flags: u32,
    custom_versions: Vec<CustomVersion>,
) -> (Package, ExportEntry, Vec<u8>) {
    let mut name_list: Vec<String> = names.iter().map(|s| (*s).to_string()).collect();
    let class_idx = if let Some(pos) = name_list.iter().position(|n| n == class_name) {
        pos
    } else {
        name_list.push(class_name.to_string());
        name_list.len() - 1
    };
    let pkg_name_idx = if let Some(pos) = name_list.iter().position(|n| n == "/Script/Engine") {
        pos
    } else {
        name_list.push("/Script/Engine".to_string());
        name_list.len() - 1
    };

    let export = ExportEntry {
        class: ObjectRef::Import(0),
        super_field: ObjectRef::Null,
        archetype: ObjectRef::Null,
        outer: ObjectRef::Null,
        object_name: obj_name.to_string(),
        flags: 0,
        serial_size: data.len() as i64,
        serial_offset: 0,
    };
    let import = ImportEntry {
        class_package: "/Script/CoreUObject".to_string(),
        class_name: "Class".to_string(),
        outer: ObjectRef::Null,
        object_name: name_list[class_idx].clone(),
    };
    let _ = pkg_name_idx;

    let pkg = Package {
        header: PackageHeader {
            tag: PACKAGE_FILE_TAG,
            generation: if ue5 > 0 {
                EngineGeneration::Ue5
            } else {
                EngineGeneration::Ue4
            },
            version: if ue5 > 0 { ue5 } else { ue4 },
            licensee_version: 0,
            legacy_file_version: if ue5 > 0 { -8 } else { -7 },
            file_version_ue4: ue4,
            file_version_ue5: ue5,
            total_header_size: 0,
            custom_versions,
            folder_name: String::new(),
            package_flags,
            name_count: name_list.len() as i32,
            name_offset: 0,
            export_count: 1,
            export_offset: 0,
            import_count: 1,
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
        names: name_list
            .into_iter()
            .map(|n| NameTableEntry {
                name: n,
                flags: 0,
                non_case_preserving_hash: 0,
                case_preserving_hash: 0,
            })
            .collect(),
        imports: vec![import],
        exports: vec![export.clone()],
        reverse_bytes: false,
        source_dir: None,
    };
    (pkg, export, data)
}

struct SourceTagHelper<'a> {
    names: Vec<&'a str>,
}

impl<'a> SourceTagHelper<'a> {
    fn new(extra: &[&'a str]) -> Self {
        let mut names = vec![
            "None",
            "Source",
            "TextureSource",
            "StructProperty",
            "IntProperty",
            "ByteProperty",
            "BoolProperty",
            "NameProperty",
            "SizeX",
            "SizeY",
            "NumSlices",
            "NumMips",
            "Format",
            "bPNGCompressed",
            "CompressionFormat",
            "ETextureSourceFormat",
            "ETextureSourceCompressionFormat",
        ];
        for &e in extra {
            if !names.contains(&e) {
                names.push(e);
            }
        }
        Self { names }
    }

    fn idx(&self, s: &str) -> i32 {
        self.names
            .iter()
            .position(|&n| n == s)
            .unwrap_or_else(|| panic!("missing name {s}")) as i32
    }

    fn write_prop_header(
        &self,
        w: &mut BinaryWriter,
        prop_name: &str,
        prop_type: &str,
        size: i32,
        bool_val: bool,
    ) {
        write_fname(w, self.idx(prop_name));
        write_fname(w, self.idx(prop_type));
        w.write_i32(size);
        w.write_i32(0); // array index
        match prop_type {
            "BoolProperty" => w.write_u8(u8::from(bool_val)),
            "StructProperty" => {
                write_fname(w, self.idx("TextureSource"));
                FGuid::default().write(w);
            }
            "ByteProperty" => {
                write_fname(w, self.idx("ETextureSourceFormat"));
            }
            _ => {}
        }
        w.write_u8(0); // HasPropertyGuid = false
    }

    #[allow(clippy::too_many_arguments)]
    fn build_source_props_bytes(
        &self,
        size_x: i32,
        size_y: i32,
        num_slices: i32,
        num_mips: i32,
        format_name: &str,
        png_compressed: bool,
        comp_format: Option<&str>,
    ) -> Vec<u8> {
        let mut inner = BinaryWriter::new();
        for (name, val) in [
            ("SizeX", size_x),
            ("SizeY", size_y),
            ("NumSlices", num_slices),
            ("NumMips", num_mips),
        ] {
            self.write_prop_header(&mut inner, name, "IntProperty", 4, false);
            inner.write_i32(val);
        }
        self.write_prop_header(&mut inner, "Format", "ByteProperty", 8, false);
        write_fname(&mut inner, self.idx(format_name));
        self.write_prop_header(
            &mut inner,
            "bPNGCompressed",
            "BoolProperty",
            0,
            png_compressed,
        );
        if let Some(cf) = comp_format {
            self.write_prop_header(&mut inner, "CompressionFormat", "ByteProperty", 8, false);
            write_fname(&mut inner, self.idx(cf));
        }
        write_fname(&mut inner, self.idx("None"));
        let inner_bytes = inner.into_bytes();

        let mut outer = BinaryWriter::new();
        self.write_prop_header(
            &mut outer,
            "Source",
            "StructProperty",
            inner_bytes.len() as i32,
            false,
        );
        outer.write_bytes(&inner_bytes);
        write_fname(&mut outer, self.idx("None"));
        outer.into_bytes()
    }
}

fn build_compressed_buffer(method: u8, block_size_exp: u8, raw: &[u8]) -> Vec<u8> {
    let block_max = 1usize << block_size_exp;
    let blocks: Vec<&[u8]> = if raw.is_empty() {
        Vec::new()
    } else {
        raw.chunks(block_max).collect()
    };
    let mut body = Vec::new();
    let mut compressed_chunks: Vec<Vec<u8>> = Vec::new();

    match method {
        0 => {
            body.extend_from_slice(raw);
        }
        4 => {
            for &b in &blocks {
                let comp = lz4_flex::block::compress(b);
                // Match UE FBlockEncoder behavior: keep uncompressed if compressed >= raw.
                let chosen = if comp.len() < b.len() {
                    comp
                } else {
                    b.to_vec()
                };
                body.extend_from_slice(&(chosen.len() as u32).to_be_bytes());
                compressed_chunks.push(chosen);
            }
            for c in compressed_chunks {
                body.extend_from_slice(&c);
            }
        }
        other => panic!("unsupported test method {other}"),
    }

    let total_compressed = (64 + body.len()) as u64;
    let mut out = Vec::with_capacity(total_compressed as usize);
    out.extend_from_slice(&0xB775_6362u32.to_be_bytes()); // Magic
    out.extend_from_slice(&0u32.to_be_bytes()); // Crc32
    out.push(method);
    out.push(0); // Compressor
    out.push(0); // CompressionLevel
    out.push(block_size_exp);
    out.extend_from_slice(&(blocks.len() as u32).to_be_bytes());
    out.extend_from_slice(&(raw.len() as u64).to_be_bytes());
    out.extend_from_slice(&total_compressed.to_be_bytes());
    out.extend_from_slice(&[0u8; 32]); // RawHash
    out.extend_from_slice(&body);
    out
}

fn build_package_trailer(version: u32, id: [u8; 20], compressed_buf: &[u8]) -> Vec<u8> {
    let entry_size = match version {
        0 => 44u32,
        1 => 45u32,
        2 => 49u32,
        _ => panic!("bad version"),
    };
    let static_hdr = if version < 1 { 29u32 } else { 28u32 };
    let header_len = static_hdr + entry_size;
    let mut w = BinaryWriter::new();
    w.write_u64(0xD1C4_3B2E_80A5_F697);
    w.write_u32(version);
    w.write_u32(header_len);
    w.write_u64(compressed_buf.len() as u64);
    if version < 1 {
        w.write_u8(0); // LegacyAccessMode = Local
    }
    w.write_i32(1); // NumPayloads
    w.write_bytes(&id);
    w.write_i64(0); // OffsetInFile relative to payloads_base
    w.write_u64(compressed_buf.len() as u64);
    w.write_u64(0); // RawSize (unused by reader)
    if version >= 2 {
        w.write_u16(0); // Flags
        w.write_u16(0); // FilterFlags
    }
    if version >= 1 {
        w.write_u8(0); // AccessMode = Local
    }
    w.write_bytes(compressed_buf);
    let trailer_len = (header_len as u64) + (compressed_buf.len() as u64) + 20;
    w.write_u64(0x29BF_CA04_5138_DE76); // FooterTag
    w.write_u64(trailer_len);
    w.write_u32(PACKAGE_FILE_TAG);
    w.into_bytes()
}

fn forward_ue_delta_slice(raw: &[u8], w: usize, h: usize, bpp: usize, elem_size: usize) -> Vec<u8> {
    let mut out = raw.to_vec();
    let stride = w * bpp;
    let tiles = compute_delta_tiles(w, h, bpp);
    for (sx, sw, sy, ch) in tiles {
        let row_bytes = sw * bpp;
        let x_byte = sx * bpp;
        for y in 1..ch {
            let cur = (sy + y) * stride + x_byte;
            let prev = (sy + y - 1) * stride + x_byte;
            match elem_size {
                1 => {
                    for i in 0..row_bytes {
                        out[cur + i] = raw[cur + i].wrapping_sub(raw[prev + i]);
                    }
                }
                2 => {
                    for i in (0..row_bytes).step_by(2) {
                        let a = u16::from_le_bytes([raw[cur + i], raw[cur + i + 1]]);
                        let b = u16::from_le_bytes([raw[prev + i], raw[prev + i + 1]]);
                        let d = a.wrapping_sub(b).wrapping_add(0x8080);
                        out[cur + i..cur + i + 2].copy_from_slice(&d.to_le_bytes());
                    }
                }
                4 => {
                    for i in (0..row_bytes).step_by(4) {
                        let a = u32::from_le_bytes([
                            raw[cur + i],
                            raw[cur + i + 1],
                            raw[cur + i + 2],
                            raw[cur + i + 3],
                        ]);
                        let b = u32::from_le_bytes([
                            raw[prev + i],
                            raw[prev + i + 1],
                            raw[prev + i + 2],
                            raw[prev + i + 3],
                        ]);
                        let d = a.wrapping_sub(b).wrapping_add(0x8080_8080);
                        out[cur + i..cur + i + 4].copy_from_slice(&d.to_le_bytes());
                    }
                }
                _ => panic!("unsupported elem_size"),
            }
        }
    }
    out
}

fn compute_delta_tiles(w: usize, h: usize, bpp: usize) -> Vec<(usize, usize, usize, usize)> {
    let min_pixels_any_cut = 136 * 136;
    let cut_stride = 4096;
    let num_cuts_fn = |n: usize| -> usize {
        if n <= 32768 {
            return 1;
        }
        let mut c = n / 32768;
        while c > 512 {
            c >>= 1;
        }
        c.max(1)
    };
    let mut tiles = Vec::new();
    let stride = w * bpp;
    if w * h <= min_pixels_any_cut {
        tiles.push((0, w, 0, h));
    } else if stride <= cut_stride {
        let nc1 = num_cuts_fn(w * h);
        let r_per = h.div_ceil(nc1);
        let nc = h.div_ceil(r_per);
        for ci in 0..nc {
            let sy = ci * r_per;
            tiles.push((0, w, sy, r_per.min(h - sy)));
        }
    } else {
        let nh0 = stride.div_ceil(cut_stride);
        let h_bytes = (((stride + (nh0 / 2)) / nh0) + 63) & !63;
        let h_pix = (h_bytes / bpp).max(1);
        let nh = w.div_ceil(h_pix);
        for hi in 0..nh {
            let sx = hi * h_pix;
            let sw = h_pix.min(w - sx);
            let nc1 = num_cuts_fn(sw * h);
            let r_per = h.div_ceil(nc1);
            let nc = h.div_ceil(r_per);
            for ci in 0..nc {
                let sy = ci * r_per;
                tiles.push((sx, sw, sy, r_per.min(h - sy)));
            }
        }
    }
    tiles
}

#[allow(clippy::too_many_arguments)]
fn build_uncooked_ue5_inline_asset(
    class_name: &str,
    size_x: i32,
    size_y: i32,
    num_slices: i32,
    num_mips: i32,
    format_name: &str,
    png_compressed: bool,
    comp_format: Option<&str>,
    raw_payload: &[u8],
    ucb_method: u8,
    block_exp: u8,
) -> (Package, ExportEntry, Vec<u8>) {
    let mut extra = vec![format_name];
    if let Some(cf) = comp_format {
        extra.push(cf);
    }
    let helper = SourceTagHelper::new(&extra);
    let props_bytes = helper.build_source_props_bytes(
        size_x,
        size_y,
        num_slices,
        num_mips,
        format_name,
        png_compressed,
        comp_format,
    );

    let mut w = BinaryWriter::new();
    w.write_bytes(&props_bytes);
    w.write_i32(0); // skip_object_guid = false
    w.write_u16(0); // UTexture FStripDataFlags (not stripped)
                    // FEditorBulkData: Flags = 0x40 (HasRegistered, inline OffsetInFile)
    w.write_u32(0x40);
    FGuid {
        a: 1,
        b: 2,
        c: 3,
        d: 4,
    }
    .write(&mut w);
    w.write_bytes(&[0xAA; 20]); // PayloadContentId
    w.write_i64(raw_payload.len() as i64);
    let mut bytes = w.into_bytes();
    let offset_pos = bytes.len();
    let mut w2 = BinaryWriter::new();
    w2.write_i64(0); // placeholder OffsetInFile
    w2.write_u16(0); // subclass FStripDataFlags
    w2.write_i32(0); // bCooked = false
    bytes.extend_from_slice(&w2.into_bytes());

    let payload_offset = bytes.len() as i64;
    let ucb = build_compressed_buffer(ucb_method, block_exp, raw_payload);
    bytes.extend_from_slice(&ucb);
    bytes[offset_pos..offset_pos + 8].copy_from_slice(&payload_offset.to_le_bytes());

    let cv = vec![CustomVersion {
        key: FGuid {
            a: FUE5_MAIN_STREAM_GUID.0,
            b: FUE5_MAIN_STREAM_GUID.1,
            c: FUE5_MAIN_STREAM_GUID.2,
            d: FUE5_MAIN_STREAM_GUID.3,
        },
        version: 121,
    }];
    make_pkg(
        &helper.names,
        class_name,
        "TestTex",
        bytes,
        522,
        1010,
        0,
        cv,
    )
}

#[test]
fn synthetic_uncooked_all_tsf_formats_decode_cleanly() {
    let cases: &[(&str, Vec<u8>, [u8; 4])] = &[
        ("TSF_G8", vec![128], [128, 128, 128, 255]),
        ("TSF_BGRA8", vec![10, 20, 30, 40], [30, 20, 10, 40]),
        ("TSF_RGBA8", vec![30, 20, 10, 40], [30, 20, 10, 40]),
        (
            "TSF_G16",
            0xABCDu16.to_le_bytes().to_vec(),
            [0xAB, 0xAB, 0xAB, 255],
        ),
        (
            "TSF_RGBA16",
            [0x1234u16, 0x5678, 0x9ABC, 0xDEF0]
                .into_iter()
                .flat_map(u16::to_le_bytes)
                .collect(),
            [0x12, 0x56, 0x9A, 0xDE],
        ),
        (
            "TSF_RGBA16F",
            [0x3C00u16, 0x0000, 0x0000, 0x3C00]
                .into_iter()
                .flat_map(u16::to_le_bytes)
                .collect(),
            [255, 0, 0, 255],
        ),
        (
            "TSF_RGBA32F",
            [0.0f32, 1.0, 0.0, 0.5]
                .into_iter()
                .flat_map(f32::to_le_bytes)
                .collect(),
            [0, 255, 0, 128],
        ),
        (
            "TSF_R16F",
            0x3C00u16.to_le_bytes().to_vec(),
            [255, 255, 255, 255],
        ),
        (
            "TSF_R32F",
            1.0f32.to_le_bytes().to_vec(),
            [255, 255, 255, 255],
        ),
        ("TSF_BGRE8", vec![0, 0, 255, 128], [255, 0, 0, 255]),
        ("TSF_RGBE8", vec![0, 255, 0, 128], [0, 255, 0, 255]),
    ];

    for (fmt, payload, expected) in cases {
        let (pkg, exp, data) = build_uncooked_ue5_inline_asset(
            "Texture2D",
            1,
            1,
            1,
            1,
            fmt,
            false,
            None,
            payload,
            0,
            18,
        );
        let tex = read_texture(&pkg, &exp, &data, None).expect(fmt);
        assert_eq!(tex.kind, TextureKind::Tex2D, "{fmt}");
        assert_eq!(tex.mips[0].pixels, *expected, "{fmt}");
    }
}

#[test]
fn synthetic_uncooked_png_variants_and_multislice_png() {
    // 1. 16-bit grayscale PNG (TSF_G16)
    let mut g16_png = Vec::new();
    let img16 =
        image::ImageBuffer::<image::Luma<u16>, Vec<u16>>::from_raw(2, 1, vec![0x1200, 0xF000])
            .unwrap();
    img16
        .write_to(&mut Cursor::new(&mut g16_png), image::ImageFormat::Png)
        .unwrap();
    let (pkg, exp, data) = build_uncooked_ue5_inline_asset(
        "Texture2D",
        2,
        1,
        1,
        1,
        "TSF_G16",
        true,
        Some("TSCF_PNG"),
        &g16_png,
        0,
        18,
    );
    let tex = read_texture(&pkg, &exp, &data, None).unwrap();
    assert_eq!(
        tex.mips[0].pixels,
        vec![0x12, 0x12, 0x12, 255, 0xF0, 0xF0, 0xF0, 255]
    );

    // 2. 16-bit RGBA PNG (TSF_RGBA16)
    let mut rgba16_png = Vec::new();
    let img_rgba16 = image::ImageBuffer::<image::Rgba<u16>, Vec<u16>>::from_raw(
        1,
        1,
        vec![0x1100, 0x2200, 0x3300, 0x4400],
    )
    .unwrap();
    img_rgba16
        .write_to(&mut Cursor::new(&mut rgba16_png), image::ImageFormat::Png)
        .unwrap();
    let (pkg, exp, data) = build_uncooked_ue5_inline_asset(
        "Texture2D",
        1,
        1,
        1,
        1,
        "TSF_RGBA16",
        true,
        None,
        &rgba16_png,
        0,
        18,
    );
    let tex = read_texture(&pkg, &exp, &data, None).unwrap();
    assert_eq!(tex.mips[0].pixels, vec![0x11, 0x22, 0x33, 0x44]);

    // 3. TSF_G8 PNG & TSF_RGBA8 PNG (no R/B swap!)
    let mut g8_png = Vec::new();
    image::GrayImage::from_raw(1, 1, vec![77])
        .unwrap()
        .write_to(&mut Cursor::new(&mut g8_png), image::ImageFormat::Png)
        .unwrap();
    let (pkg, exp, data) = build_uncooked_ue5_inline_asset(
        "Texture2D",
        1,
        1,
        1,
        1,
        "TSF_G8",
        true,
        None,
        &g8_png,
        0,
        18,
    );
    assert_eq!(
        read_texture(&pkg, &exp, &data, None).unwrap().mips[0].pixels,
        vec![77, 77, 77, 255]
    );

    // 4. Stacked 2-slice PNG (Texture2DArray, TSF_RGBA8)
    let mut arr_png = Vec::new();
    image::RgbaImage::from_raw(1, 2, vec![1, 2, 3, 255, 4, 5, 6, 255])
        .unwrap()
        .write_to(&mut Cursor::new(&mut arr_png), image::ImageFormat::Png)
        .unwrap();
    let (pkg, exp, data) = build_uncooked_ue5_inline_asset(
        "Texture2DArray",
        1,
        1,
        2,
        1,
        "TSF_RGBA8",
        true,
        None,
        &arr_png,
        0,
        18,
    );
    let tex = read_texture(&pkg, &exp, &data, None).unwrap();
    assert_eq!(tex.kind, TextureKind::Array2D);
    assert_eq!(tex.layer_count(), 2);
    assert_eq!(tex.layer_base(0).unwrap().pixels, vec![1, 2, 3, 255]);
    assert_eq!(tex.layer_base(1).unwrap().pixels, vec![4, 5, 6, 255]);
}

#[test]
fn synthetic_tsf_uedelta_u8_u16_multicut_and_uejpeg_rejected() {
    // 1. u8 multi-cut vertical + horizontal (2048x64 BGRA8 -> stride 8192 > 4096)
    let (w, h, bpp) = (2048usize, 64usize, 4usize);
    let mut raw = vec![0u8; w * h * bpp];
    for y in 0..h {
        for x in 0..w {
            let i = (y * w + x) * 4;
            raw[i] = ((x + y) & 0xFF) as u8;
            raw[i + 1] = ((x * 3 + y) & 0xFF) as u8;
            raw[i + 2] = ((y * 5) & 0xFF) as u8;
            raw[i + 3] = 255;
        }
    }
    let delta = forward_ue_delta_slice(&raw, w, h, bpp, 1);
    let (pkg, exp, data) = build_uncooked_ue5_inline_asset(
        "Texture2D",
        w as i32,
        h as i32,
        1,
        1,
        "TSF_BGRA8",
        false,
        Some("TSCF_UEDELTA"),
        &delta,
        4, // LZ4 FCompressedBuffer!
        14,
    );
    let tex = read_texture(&pkg, &exp, &data, None).unwrap();
    assert_eq!(tex.mips[0].pixels[0..4], [raw[2], raw[1], raw[0], raw[3]]);
    let last = (w * h - 1) * 4;
    assert_eq!(
        tex.mips[0].pixels[last..last + 4],
        [raw[last + 2], raw[last + 1], raw[last], raw[last + 3]]
    );

    // 2. u16 (TSF_RGBA16) with 0x8080 bias (4x16)
    let mut raw16 = Vec::new();
    for y in 0..16u16 {
        for x in 0..4u16 {
            for c in 0..4u16 {
                let v = ((y * 17 + x * 5 + c) << 8) | 0x22;
                raw16.extend_from_slice(&v.to_le_bytes());
            }
        }
    }
    let delta16 = forward_ue_delta_slice(&raw16, 4, 16, 8, 2);
    let (pkg16, exp16, data16) = build_uncooked_ue5_inline_asset(
        "Texture2D",
        4,
        16,
        1,
        1,
        "TSF_RGBA16",
        false,
        Some("TSCF_UEDELTA"),
        &delta16,
        0,
        18,
    );
    let tex16 = read_texture(&pkg16, &exp16, &data16, None).unwrap();
    let expected16: Vec<u8> = raw16
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| (u16::from_le_bytes(*c) >> 8) as u8)
        .collect();
    assert_eq!(tex16.mips[0].pixels, expected16);

    // 3. u32 (TSF_RGBA32F) with 0x8080_8080 bias (4x16)
    let mut raw32 = Vec::new();
    for y in 0..16u32 {
        for x in 0..4u32 {
            let r = (x as f32) / 3.0;
            let g = (y as f32) / 15.0;
            let b = 0.25f32;
            let a = 1.0f32;
            for f in [r, g, b, a] {
                raw32.extend_from_slice(&f.to_le_bytes());
            }
        }
    }
    let delta32 = forward_ue_delta_slice(&raw32, 4, 16, 16, 4);
    let (pkg32, exp32, data32) = build_uncooked_ue5_inline_asset(
        "Texture2D",
        4,
        16,
        1,
        1,
        "TSF_RGBA32F",
        false,
        Some("TSCF_UEDELTA"),
        &delta32,
        0,
        18,
    );
    let tex32 = read_texture(&pkg32, &exp32, &data32, None).unwrap();
    assert_eq!((tex32.width, tex32.height), (4, 16));
    let expected32 = unrealizer_core::codecs::texture::decode_float32_rgba(&raw32, 4, 16).unwrap();
    assert_eq!(tex32.mips[0].pixels, expected32);

    // 4. TSCF_UEJPEG and TSCF_JPEG return explicit Unsupported
    for comp_name in ["TSCF_UEJPEG", "TSCF_JPEG"] {
        let (pkg_jpg, exp_jpg, data_jpg) = build_uncooked_ue5_inline_asset(
            "Texture2D",
            1,
            1,
            1,
            1,
            "TSF_BGRA8",
            false,
            Some(comp_name),
            &[0xFF, 0xD8, 0xFF, 0xE0],
            0,
            18,
        );
        assert!(
            matches!(
                read_texture(&pkg_jpg, &exp_jpg, &data_jpg, None),
                Err(ParseError::Unsupported(_))
            ),
            "{comp_name} should return Unsupported"
        );
    }
}

#[test]
fn synthetic_ue5_byte_bulk_trailer_versions_and_edge_cases() {
    // 1. UE5 with FUE5MainStreamObjectVersion = 41 (< 42) uses FByteBulkData
    let helper = SourceTagHelper::new(&["TSF_RGBA8"]);
    let props = helper.build_source_props_bytes(2, 1, 1, 1, "TSF_RGBA8", false, None);
    let pixels = vec![10, 20, 30, 255, 40, 50, 60, 255];
    let mut w = BinaryWriter::new();
    w.write_bytes(&props);
    w.write_i32(0); // guid = false
    w.write_u16(0); // UTexture strip flags
                    // FByteBulkData inline (UE5 size64=false)
    w.write_u32(0); // flags = inline
    w.write_i32(pixels.len() as i32);
    w.write_i32(pixels.len() as i32);
    w.write_i64(0);
    w.write_bytes(&pixels);
    w.write_u16(0);
    w.write_i32(0); // bCooked = false
    let (pkg, exp, data) = make_pkg(
        &helper.names,
        "Texture2D",
        "LegacyUe5",
        w.into_bytes(),
        522,
        1002,
        0,
        vec![CustomVersion {
            key: FGuid {
                a: FUE5_MAIN_STREAM_GUID.0,
                b: FUE5_MAIN_STREAM_GUID.1,
                c: FUE5_MAIN_STREAM_GUID.2,
                d: FUE5_MAIN_STREAM_GUID.3,
            },
            version: 41,
        }],
    );
    assert_eq!(
        read_texture(&pkg, &exp, &data, None).unwrap().mips[0].pixels,
        pixels
    );

    // 2. FPackageTrailer versions 0, 1, 2 with LZ4 FCompressedBuffer (multi-block)
    for ver in [0u32, 1, 2] {
        let raw_big: Vec<u8> = (0..128 * 128 * 4).map(|i| ((i / 4) & 0xFF) as u8).collect();
        let ucb = build_compressed_buffer(4, 15, &raw_big); // 32 KiB blocks -> 2 blocks
        let id = [0x42u8; 20];
        let trailer = build_package_trailer(ver, id, &ucb);

        let helper = SourceTagHelper::new(&["TSF_RGBA8"]);
        let props = helper.build_source_props_bytes(128, 128, 1, 1, "TSF_RGBA8", false, None);
        let mut w = BinaryWriter::new();
        w.write_bytes(&props);
        w.write_i32(0);
        w.write_u16(0);
        w.write_u32(0x200); // StoredInPackageTrailer
        FGuid {
            a: 1,
            b: 2,
            c: 3,
            d: 4,
        }
        .write(&mut w);
        w.write_bytes(&id);
        w.write_i64(raw_big.len() as i64);
        w.write_u16(0);
        w.write_i32(0); // bCooked = false
        w.write_bytes(&trailer);

        let (pkg, exp, data) = make_pkg(
            &helper.names,
            "Texture2D",
            "TrailerTex",
            w.into_bytes(),
            522,
            1010,
            0,
            vec![CustomVersion {
                key: FGuid {
                    a: FUE5_MAIN_STREAM_GUID.0,
                    b: FUE5_MAIN_STREAM_GUID.1,
                    c: FUE5_MAIN_STREAM_GUID.2,
                    d: FUE5_MAIN_STREAM_GUID.3,
                },
                version: 121,
            }],
        );
        let tex = read_texture(&pkg, &exp, &data, None).unwrap();
        assert_eq!(tex.mips[0].pixels, raw_big, "trailer v{ver}");
    }

    // 3. FEditorBulkData edge cases: OffsetInFile == -1, WasDetached, HasPayloadSidecarFile
    for (flags, off, expect_unsupported_sidecar) in [
        (0x40u32, -1i64, false),
        (0x800u32, 0i64, false), // WasDetached -> None -> Unsupported("no source bulk data")
        (0x02u32, 0i64, true),   // HasPayloadSidecarFile -> Unsupported(".upayload")
    ] {
        let helper = SourceTagHelper::new(&["TSF_RGBA8"]);
        let props = helper.build_source_props_bytes(1, 1, 1, 1, "TSF_RGBA8", false, None);
        let mut w = BinaryWriter::new();
        w.write_bytes(&props);
        w.write_i32(0);
        w.write_u16(0);
        w.write_u32(flags);
        FGuid::default().write(&mut w);
        w.write_bytes(&[1u8; 20]);
        w.write_i64(4);
        if (flags & 0x200) == 0 && (flags & 0x1) == 0 && (flags & 0x400) == 0 {
            w.write_i64(off);
        }
        w.write_u16(0);
        w.write_i32(0);
        let (pkg, exp, data) = make_pkg(
            &helper.names,
            "Texture2D",
            "EdgeTex",
            w.into_bytes(),
            522,
            1010,
            0,
            vec![CustomVersion {
                key: FGuid {
                    a: FUE5_MAIN_STREAM_GUID.0,
                    b: FUE5_MAIN_STREAM_GUID.1,
                    c: FUE5_MAIN_STREAM_GUID.2,
                    d: FUE5_MAIN_STREAM_GUID.3,
                },
                version: 121,
            }],
        );
        let err = read_texture(&pkg, &exp, &data, None).unwrap_err();
        if expect_unsupported_sidecar {
            assert!(matches!(err, ParseError::Unsupported(ref m) if m.contains(".upayload")));
        } else {
            assert!(matches!(err, ParseError::Unsupported(_)));
        }
    }
}

#[test]
fn synthetic_uncooked_cube_and_array2d_with_mips() {
    // Uncooked TextureCube: 6 faces, 2 mips (2x2 + 1x1)
    let mut cube_raw = Vec::new();
    for face in 0..6u8 {
        for _ in 0..4 {
            cube_raw.extend_from_slice(&[face * 40, 10, 20, 255]);
        }
    }
    for face in 0..6u8 {
        cube_raw.extend_from_slice(&[face * 40 + 5, 20, 30, 255]);
    }
    let (pkg, exp, data) = build_uncooked_ue5_inline_asset(
        "TextureCube",
        2,
        2,
        6,
        2,
        "TSF_RGBA8",
        false,
        None,
        &cube_raw,
        0,
        18,
    );
    let cube = read_texture(&pkg, &exp, &data, None).unwrap();
    assert_eq!(cube.kind, TextureKind::Cube);
    assert_eq!(cube.layer_count(), 6);
    assert_eq!(cube.layer_mips(0).unwrap().len(), 2);
    assert_eq!(cube.layer_base(3).unwrap().pixels[0], 120);
    assert_eq!(cube.layer_mips(3).unwrap()[1].pixels[0], 125);

    // Uncooked Texture2DArray: 3 slices, 2 mips
    let mut arr_raw = Vec::new();
    for s in 0..3u8 {
        for _ in 0..4 {
            arr_raw.extend_from_slice(&[s * 50, 0, 0, 255]);
        }
    }
    for s in 0..3u8 {
        arr_raw.extend_from_slice(&[s * 50 + 1, 0, 0, 255]);
    }
    let (pkg, exp, data) = build_uncooked_ue5_inline_asset(
        "Texture2DArray",
        2,
        2,
        3,
        2,
        "TSF_RGBA8",
        false,
        None,
        &arr_raw,
        0,
        18,
    );
    let arr = read_texture(&pkg, &exp, &data, None).unwrap();
    assert_eq!(arr.kind, TextureKind::Array2D);
    assert_eq!(arr.layer_count(), 3);
    assert_eq!(arr.layer_base(2).unwrap().pixels[0], 100);
    assert_eq!(arr.layer_mips(2).unwrap()[1].pixels[0], 101);
}

#[test]
fn synthetic_cooked_ue54_cube_sub4x4_bc1_and_array2d() {
    // 1. Cooked UE5.4 TextureCube (no bSerializeMipData!) with 4x4 + 2x2 PF_DXT1 mips
    let mut w = BinaryWriter::new();
    w.write_u8(0); // EClassSerializationControlExtension::NoExtension
    write_fname(&mut w, 0); // None (props end)
    w.write_i32(0); // skip_object_guid
    w.write_u16(1); // UTexture FStripDataFlags (EditorDataStripped)
    w.write_u16(0); // UTextureCube FStripDataFlags
    w.write_i32(1); // bCooked = true (NO bSerializeMipData!)
    write_fname(&mut w, 1); // PF_DXT1
    w.write_u64(0); // SkipOffset
    w.write_u8(0); // not derived data
    w.write_bytes(&[0u8; 15]);
    w.write_i32(4); // SizeX
    w.write_i32(4); // SizeY
    w.write_u32((1 << 31) | 6); // IsCubemap | 6 slices
    write_fstring_fixed(&mut w, "PF_DXT1");
    w.write_i32(0); // FirstMipToSerialize
    w.write_i32(2); // 2 mips: 4x4 (6*8=48B) and 2x2 (6*8=48B)

    // Mip 0: 4x4 DXT1 (8 bytes per face -> 48 bytes)
    let mut mip0 = Vec::new();
    for face in 0..6u8 {
        // Color0 = face-dependent RGB565, Color1 = 0, indices = 0 (all Color0)
        let c0 = ((face as u16 + 1) * 4) << 11;
        mip0.extend_from_slice(&c0.to_le_bytes());
        mip0.extend_from_slice(&0u16.to_le_bytes());
        mip0.extend_from_slice(&0u32.to_le_bytes());
    }
    w.write_u32(0); // inline bulk
    w.write_i32(mip0.len() as i32);
    w.write_i32(mip0.len() as i32);
    w.write_i64(0);
    w.write_bytes(&mip0);
    w.write_i32(4);
    w.write_i32(4);
    w.write_i32(6);

    // Mip 1: 2x2 DXT1 (still 1 BC1 block = 8 bytes per face -> 48 bytes!)
    w.write_u32(0);
    w.write_i32(mip0.len() as i32);
    w.write_i32(mip0.len() as i32);
    w.write_i64(0);
    w.write_bytes(&mip0);
    w.write_i32(2);
    w.write_i32(2);
    w.write_i32(6);

    let (pkg, exp, data) = make_pkg(
        &["None", "PF_DXT1"],
        "TextureCube",
        "CookedCube",
        w.into_bytes(),
        522,
        1012,
        0x8000_0000,
        Vec::new(),
    );
    let cube = read_texture(&pkg, &exp, &data, None).unwrap();
    assert_eq!(cube.kind, TextureKind::Cube);
    assert_eq!(cube.layer_count(), 6);
    assert_eq!(cube.layer_mips(0).unwrap().len(), 2);
    assert_eq!(cube.layer_mips(5).unwrap()[1].width, 2);
    assert!(cube.layer_base(5).unwrap().pixels[0] > cube.layer_base(0).unwrap().pixels[0]);

    // 2. Cooked UE5.4 Texture2DArray with CPUCopy fallback (3 slices, no GPU mips)
    let mut w = BinaryWriter::new();
    w.write_u8(0); // EClassSerializationControlExtension::NoExtension
    write_fname(&mut w, 0);
    w.write_i32(0);
    w.write_u16(1);
    w.write_u16(0);
    w.write_i32(1); // bCooked = true (NO bSerializeMipData!)
    write_fname(&mut w, 1); // PF_R8G8B8A8
    w.write_u64(0);
    w.write_u8(0);
    w.write_bytes(&[0u8; 15]);
    w.write_i32(1);
    w.write_i32(1);
    w.write_u32((1 << 29) | 3); // CPUCopy | 3 slices
    write_fstring_fixed(&mut w, "PF_R8G8B8A8");
    // CPUCopy FSharedImage: 1x1x3, PF_R8G8B8A8 (37)
    w.write_i32(1);
    w.write_i32(1);
    w.write_i32(3);
    w.write_u8(37); // PF_R8G8B8A8
    w.write_u8(1);
    let cpu_px = vec![10, 20, 30, 255, 40, 50, 60, 255, 70, 80, 90, 255];
    w.write_i64(cpu_px.len() as i64);
    w.write_bytes(&cpu_px);
    w.write_i32(0); // FirstMipToSerialize
    w.write_i32(0); // 0 GPU mips

    let (pkg, exp, data) = make_pkg(
        &["None", "PF_R8G8B8A8"],
        "Texture2DArray",
        "CookedArray",
        w.into_bytes(),
        522,
        1012,
        0x8000_0000,
        Vec::new(),
    );
    let arr = read_texture(&pkg, &exp, &data, None).unwrap();
    assert_eq!(arr.kind, TextureKind::Array2D);
    assert_eq!(arr.layer_count(), 3);
    assert_eq!(arr.layer_base(0).unwrap().pixels, vec![10, 20, 30, 255]);
    assert_eq!(arr.layer_base(2).unwrap().pixels, vec![70, 80, 90, 255]);
}

#[test]
fn synthetic_ebd_legacy_compressed_chunks_decode() {
    let payload: Vec<u8> = (0..300u32).map(|i| ((i * 11 + 3) & 0xFF) as u8).collect(); // 15x5 RGBA8 = 300 bytes
    let blocks: Vec<&[u8]> = payload.chunks(128).collect();
    let packed: Vec<Vec<u8>> = blocks
        .iter()
        .map(|b| {
            let mut enc =
                flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
            enc.write_all(b).unwrap();
            enc.finish().unwrap()
        })
        .collect();

    let mut chunk_stream = BinaryWriter::new();
    chunk_stream.write_i64(PACKAGE_FILE_TAG as i64);
    chunk_stream.write_i64(128);
    chunk_stream.write_i64(packed.iter().map(Vec::len).sum::<usize>() as i64);
    chunk_stream.write_i64(payload.len() as i64);
    for (c, u) in packed.iter().zip(&blocks) {
        chunk_stream.write_i64(c.len() as i64);
        chunk_stream.write_i64(u.len() as i64);
    }
    for c in &packed {
        chunk_stream.write_bytes(c);
    }
    let chunk_bytes = chunk_stream.into_bytes();

    let helper = SourceTagHelper::new(&["TSF_RGBA8"]);
    let props = helper.build_source_props_bytes(15, 5, 1, 1, "TSF_RGBA8", false, None);
    let mut w = BinaryWriter::new();
    w.write_bytes(&props);
    w.write_i32(0); // skip_object_guid
    w.write_u16(0); // UTexture FStripDataFlags
    w.write_u32(0x4 | 0x8); // EBD_REFERENCES_LEGACY_FILE | EBD_LEGACY_FILE_IS_COMPRESSED
    FGuid {
        a: 1,
        b: 2,
        c: 3,
        d: 4,
    }
    .write(&mut w);
    w.write_bytes(&[0x55; 20]); // PayloadContentId
    w.write_i64(payload.len() as i64);
    let mut bytes = w.into_bytes();
    let offset_pos = bytes.len();
    let mut tail = BinaryWriter::new();
    tail.write_i64(0); // placeholder OffsetInFile
    tail.write_u16(0); // subclass FStripDataFlags
    tail.write_i32(0); // bCooked = false
    bytes.extend_from_slice(&tail.into_bytes());
    let payload_offset = bytes.len() as i64;
    bytes.extend_from_slice(&chunk_bytes);
    bytes[offset_pos..offset_pos + 8].copy_from_slice(&payload_offset.to_le_bytes());

    let cv = vec![CustomVersion {
        key: FGuid {
            a: FUE5_MAIN_STREAM_GUID.0,
            b: FUE5_MAIN_STREAM_GUID.1,
            c: FUE5_MAIN_STREAM_GUID.2,
            d: FUE5_MAIN_STREAM_GUID.3,
        },
        version: 121,
    }];
    let (pkg, exp, data) = make_pkg(
        &helper.names,
        "Texture2D",
        "LegacyCompressedEbd",
        bytes,
        522,
        1010,
        0,
        cv,
    );
    let tex = read_texture(&pkg, &exp, &data, None).unwrap();
    assert_eq!((tex.width, tex.height), (15, 5));
    assert_eq!(tex.mips[0].pixels, payload);
}

#[test]
fn synthetic_ue54_layer_format_without_format_recovers_fname() {
    fn write_type_node(w: &mut BinaryWriter, idx: i32, inner: &[(&[i32], &[i32])]) {
        write_fname(w, idx);
        w.write_i32(inner.len() as i32);
        for &(child_idx, grand) in inner {
            write_fname(w, child_idx[0]);
            w.write_i32(grand.len() as i32);
            for &g in grand {
                write_fname(w, g);
                w.write_i32(0);
            }
        }
    }

    // Build UE5 ue5=1012 package with Format absent and LayerFormat=[FName] at exact index 11 or 2.
    let run_case = |target_idx: usize, fname: &str, raw_payload: &[u8], expected: [u8; 4]| {
        let mut names = vec![
            "None",                 // 0
            "Source",               // 1
            "Placeholder2",         // 2
            "TextureSource",        // 3
            "StructProperty",       // 4
            "IntProperty",          // 5
            "ArrayProperty",        // 6
            "ByteProperty",         // 7
            "ETextureSourceFormat", // 8
            "SizeX",                // 9
            "SizeY",                // 10
            "Placeholder11",        // 11
            "LayerFormat",          // 12
        ];
        names[target_idx] = fname;
        let idx = |s: &str| names.iter().position(|&n| n == s).unwrap() as i32;

        let mut inner = BinaryWriter::new();
        for (prop_name, val) in [("SizeX", 1i32), ("SizeY", 1i32)] {
            write_fname(&mut inner, idx(prop_name));
            write_type_node(&mut inner, idx("IntProperty"), &[]);
            inner.write_i32(4);
            inner.write_u8(0);
            inner.write_i32(val);
        }
        // LayerFormat: ArrayProperty(ByteProperty(ETextureSourceFormat))
        write_fname(&mut inner, idx("LayerFormat"));
        write_type_node(
            &mut inner,
            idx("ArrayProperty"),
            &[(&[idx("ByteProperty")], &[idx("ETextureSourceFormat")])],
        );
        inner.write_i32(4 + 8); // count (4B) + 1 FName (8B)
        inner.write_u8(0);
        inner.write_i32(1); // count = 1
        write_fname(&mut inner, target_idx as i32);
        write_fname(&mut inner, idx("None"));
        let inner_bytes = inner.into_bytes();

        let mut w = BinaryWriter::new();
        w.write_u8(0); // EClassSerializationControlExtension::NoExtension (ue5 >= 1011)
        write_fname(&mut w, idx("Source"));
        write_type_node(
            &mut w,
            idx("StructProperty"),
            &[(&[idx("TextureSource")], &[])],
        );
        w.write_i32(inner_bytes.len() as i32);
        w.write_u8(0);
        w.write_bytes(&inner_bytes);
        write_fname(&mut w, idx("None")); // root props end
        w.write_i32(0); // skip_object_guid
        w.write_u16(0); // UTexture FStripDataFlags
        w.write_u32(0x40); // FEditorBulkData inline
        FGuid::default().write(&mut w);
        w.write_bytes(&[0x11; 20]);
        w.write_i64(raw_payload.len() as i64);
        let mut bytes = w.into_bytes();
        let offset_pos = bytes.len();
        let mut tail = BinaryWriter::new();
        tail.write_i64(0);
        tail.write_u16(0);
        tail.write_i32(0); // bCooked = false
        bytes.extend_from_slice(&tail.into_bytes());
        let payload_offset = bytes.len() as i64;
        let ucb = build_compressed_buffer(0, 18, raw_payload);
        bytes.extend_from_slice(&ucb);
        bytes[offset_pos..offset_pos + 8].copy_from_slice(&payload_offset.to_le_bytes());

        let cv = vec![CustomVersion {
            key: FGuid {
                a: FUE5_MAIN_STREAM_GUID.0,
                b: FUE5_MAIN_STREAM_GUID.1,
                c: FUE5_MAIN_STREAM_GUID.2,
                d: FUE5_MAIN_STREAM_GUID.3,
            },
            version: 121,
        }];
        let (pkg, exp, data) =
            make_pkg(&names, "Texture2D", "LayerFmtTex", bytes, 522, 1012, 0, cv);
        let tex = read_texture(&pkg, &exp, &data, None).unwrap();
        assert_eq!(tex.mips[0].pixels, expected, "{fname} @ idx {target_idx}");
    };

    run_case(
        11,
        "ETextureSourceFormat::TSF_BGRA8",
        &[10, 20, 30, 255],
        [30, 20, 10, 255],
    );
    run_case(
        2,
        "ETextureSourceFormat::TSF_G8",
        &[128],
        [128, 128, 128, 255],
    );
}

#[test]
fn synthetic_cooked_num_slices_oom_cap_rejected() {
    let build_cooked_etc2 = |packed_slices: u32, size_z: i32| {
        let mut w = BinaryWriter::new();
        w.write_u8(0); // EClassSerializationControlExtension::NoExtension
        write_fname(&mut w, 0); // None
        w.write_i32(0); // skip_object_guid
        w.write_u16(1); // UTexture FStripDataFlags
        w.write_u16(0); // UTexture2DArray FStripDataFlags
        w.write_i32(1); // bCooked = true (NO bSerializeMipData for Texture2DArray)
        write_fname(&mut w, 1); // PF_ETC2_RGBA
        w.write_u64(0); // SkipOffset
        w.write_u8(0);
        w.write_bytes(&[0u8; 15]);
        w.write_i32(4); // SizeX
        w.write_i32(4); // SizeY
        w.write_u32(packed_slices);
        write_fstring_fixed(&mut w, "PF_ETC2_RGBA");
        w.write_i32(0); // FirstMipToSerialize
        w.write_i32(1); // 1 mip
        w.write_u32(0); // inline bulk
        w.write_i32(4);
        w.write_i32(4);
        w.write_i64(0);
        w.write_bytes(&[0u8; 4]);
        w.write_i32(4);
        w.write_i32(4);
        w.write_i32(size_z);
        make_pkg(
            &["None", "PF_ETC2_RGBA"],
            "Texture2DArray",
            "BadCookedSlices",
            w.into_bytes(),
            522,
            1012,
            0x8000_0000,
            Vec::new(),
        )
    };

    // Exceeds MAX_COOKED_SLICES (2048) -> InvalidData without allocating gigabytes
    let (pkg, exp, data) = build_cooked_etc2(4096, 4096);
    assert!(matches!(
        read_texture(&pkg, &exp, &data, None),
        Err(ParseError::InvalidData { .. })
    ));

    // Under MAX_COOKED_SLICES but exceeds available mip bytes when slice_want == 0
    let (pkg2, exp2, data2) = build_cooked_etc2(10, 10);
    assert!(matches!(
        read_texture(&pkg2, &exp2, &data2, None),
        Err(ParseError::InvalidData { .. })
    ));
}

#[test]
fn synthetic_uncooked_rejects_multilayer_and_udim_blocks() {
    let helper = SourceTagHelper::new(&[
        "TSF_RGBA8",
        "NumLayers",
        "Blocks",
        "TextureSourceBlock",
        "ArrayProperty",
    ]);
    let idx = |s: &str| helper.idx(s);

    let wrap_source_asset = |inner_bytes: Vec<u8>, raw_payload: &[u8]| {
        let mut outer = BinaryWriter::new();
        helper.write_prop_header(
            &mut outer,
            "Source",
            "StructProperty",
            inner_bytes.len() as i32,
            false,
        );
        outer.write_bytes(&inner_bytes);
        write_fname(&mut outer, idx("None"));
        outer.write_i32(0); // skip_object_guid
        outer.write_u16(0); // UTexture FStripDataFlags
        outer.write_u32(0x40); // inline FEditorBulkData
        FGuid::default().write(&mut outer);
        outer.write_bytes(&[0x22; 20]);
        outer.write_i64(raw_payload.len() as i64);
        let mut bytes = outer.into_bytes();
        let off_pos = bytes.len();
        let mut tail = BinaryWriter::new();
        tail.write_i64(0);
        tail.write_u16(0);
        tail.write_i32(0);
        bytes.extend_from_slice(&tail.into_bytes());
        let payload_off = bytes.len() as i64;
        bytes.extend_from_slice(&build_compressed_buffer(0, 18, raw_payload));
        bytes[off_pos..off_pos + 8].copy_from_slice(&payload_off.to_le_bytes());

        let cv = vec![CustomVersion {
            key: FGuid {
                a: FUE5_MAIN_STREAM_GUID.0,
                b: FUE5_MAIN_STREAM_GUID.1,
                c: FUE5_MAIN_STREAM_GUID.2,
                d: FUE5_MAIN_STREAM_GUID.3,
            },
            version: 121,
        }];
        make_pkg(
            &helper.names,
            "Texture2D",
            "UnsupportedMulti",
            bytes,
            522,
            1010,
            0,
            cv,
        )
    };

    // 1. NumLayers = 2 -> Unsupported
    let mut inner_layers = BinaryWriter::new();
    for (name, val) in [
        ("SizeX", 1),
        ("SizeY", 1),
        ("NumSlices", 1),
        ("NumMips", 1),
        ("NumLayers", 2),
    ] {
        helper.write_prop_header(&mut inner_layers, name, "IntProperty", 4, false);
        inner_layers.write_i32(val);
    }
    helper.write_prop_header(&mut inner_layers, "Format", "ByteProperty", 8, false);
    write_fname(&mut inner_layers, idx("TSF_RGBA8"));
    write_fname(&mut inner_layers, idx("None"));
    let (pkg_l, exp_l, data_l) =
        wrap_source_asset(inner_layers.into_bytes(), &[1, 2, 3, 4, 5, 6, 7, 8]);
    assert!(matches!(
        read_texture(&pkg_l, &exp_l, &data_l, None),
        Err(ParseError::Unsupported(_))
    ));

    // 2. Non-empty Blocks (UDIM) -> Unsupported
    let mut inner_blocks = BinaryWriter::new();
    for (name, val) in [("SizeX", 1), ("SizeY", 1), ("NumSlices", 1), ("NumMips", 1)] {
        helper.write_prop_header(&mut inner_blocks, name, "IntProperty", 4, false);
        inner_blocks.write_i32(val);
    }
    helper.write_prop_header(&mut inner_blocks, "Format", "ByteProperty", 8, false);
    write_fname(&mut inner_blocks, idx("TSF_RGBA8"));
    // Blocks: ArrayProperty(IntProperty) with 2 entries so props.rs parses Prop::Array([Int, Int])
    write_fname(&mut inner_blocks, idx("Blocks"));
    write_fname(&mut inner_blocks, idx("ArrayProperty"));
    inner_blocks.write_i32(4 + 8);
    inner_blocks.write_i32(0);
    write_fname(&mut inner_blocks, idx("IntProperty"));
    inner_blocks.write_u8(0);
    inner_blocks.write_i32(2);
    inner_blocks.write_i32(0);
    inner_blocks.write_i32(1);
    write_fname(&mut inner_blocks, idx("None"));
    let (pkg_b, exp_b, data_b) = wrap_source_asset(inner_blocks.into_bytes(), &[1, 2, 3, 4]);
    assert!(matches!(
        read_texture(&pkg_b, &exp_b, &data_b, None),
        Err(ParseError::Unsupported(_))
    ));
}
