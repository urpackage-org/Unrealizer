// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors

use std::process::Command;

use unrealizer_core::assets::sound::read_sound_export;
use unrealizer_core::assets::ue45::sound::read_sound_wave;
use unrealizer_core::binary::BinaryWriter;
use unrealizer_core::codecs::audio::{
    decode_raw_ue_adpcm, parse_wav, to_wav, ue_opus_to_ogg_opus, write_pcm_wav,
};
use unrealizer_core::error::ParseError;
use unrealizer_core::ir::sound::{AudioFormat, IrSound};
use unrealizer_core::package::primitives::write_fstring_fixed;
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
fn make_sound_pkg(
    names: &[&str],
    obj_name: &str,
    data_len: usize,
    ue4: i32,
    ue5: i32,
    package_flags: u32,
    custom_versions: Vec<CustomVersion>,
) -> (Package, ExportEntry) {
    let mut name_list: Vec<String> = names.iter().map(|s| (*s).to_string()).collect();
    for required in ["/Script/Engine", "SoundWave"] {
        if !name_list.iter().any(|n| n == required) {
            name_list.push(required.to_string());
        }
    }
    let name_entries = name_list
        .iter()
        .map(|n| NameTableEntry {
            name: n.clone(),
            ..Default::default()
        })
        .collect();
    let pkg = Package {
        header: PackageHeader {
            tag: PACKAGE_FILE_TAG,
            generation: if ue5 >= 1000 {
                EngineGeneration::Ue5
            } else {
                EngineGeneration::Ue4
            },
            version: if ue5 != 0 { ue5 } else { ue4 },
            licensee_version: 0,
            legacy_file_version: if ue5 != 0 { -8 } else { -7 },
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
            import_count: 2,
            import_offset: 0,
            depends_offset: None,
            guid: None,
            generations: Vec::new(),
            engine_version: None,
            cooker_version: None,
            compression_flags: None,
            compressed_chunks: Vec::new(),
            bulk_data_start_offset: 0,
            unversioned: false,
            soft_object_path_count: 0,
        },
        names: name_entries,
        imports: vec![
            ImportEntry {
                class_package: "CoreUObject".into(),
                class_name: "Package".into(),
                outer: ObjectRef::Null,
                object_name: "/Script/Engine".into(),
            },
            ImportEntry {
                class_package: "CoreUObject".into(),
                class_name: "Class".into(),
                outer: ObjectRef::Import(0),
                object_name: "SoundWave".into(),
            },
        ],
        exports: vec![ExportEntry {
            class: ObjectRef::Import(1),
            super_field: ObjectRef::Null,
            archetype: ObjectRef::Null,
            outer: ObjectRef::Null,
            object_name: obj_name.into(),
            flags: 0,
            serial_size: data_len as i64,
            serial_offset: 0,
        }],
        reverse_bytes: false,
        source_dir: None,
    };
    let exp = pkg.exports[0].clone();
    (pkg, exp)
}

fn write_inline_bulk(w: &mut BinaryWriter, payload: &[u8]) {
    w.write_u32(0); // inline
    w.write_i32(payload.len() as i32);
    w.write_i32(payload.len() as i32);
    w.write_i64(0);
    w.write_bytes(payload);
}

fn write_ubulk_ref(w: &mut BinaryWriter, offset: i64, size: i32) {
    w.write_u32(0x0100); // BULKDATA_PayloadInSeperateFile
    w.write_i32(size);
    w.write_i32(size);
    w.write_i64(offset);
}

/// Write a UE 5.4+ (`ue5 >= 1012`) tagged property with `CompleteTypeName`.
fn write_ue54_prop(
    w: &mut BinaryWriter,
    name_idx: i32,
    type_idx: i32,
    inner_type_indices: &[i32],
    value: &[u8],
    bool_flag: bool,
) {
    write_fname(w, name_idx);
    // FPropertyTypeName node
    write_fname(w, type_idx);
    w.write_i32(inner_type_indices.len() as i32);
    for &inner in inner_type_indices {
        write_fname(w, inner);
        w.write_i32(0);
    }
    w.write_i32(value.len() as i32);
    let flags = if bool_flag { 0x10u8 } else { 0x00u8 };
    w.write_u8(flags);
    w.write_bytes(value);
}

fn ogg_page_crc32(page: &[u8]) -> u32 {
    let mut crc = 0u32;
    for (i, &b) in page.iter().enumerate() {
        let byte = if (22..26).contains(&i) { 0 } else { b };
        crc ^= (byte as u32) << 24;
        for _ in 0..8 {
            if crc & 0x8000_0000 != 0 {
                crc = (crc << 1) ^ 0x04C1_1DB7;
            } else {
                crc <<= 1;
            }
        }
    }
    crc
}

fn verify_ogg_opus_pages(ogg: &[u8]) -> Vec<(u8, u64, Vec<u8>)> {
    let mut pos = 0usize;
    let mut pages = Vec::new();
    while pos < ogg.len() {
        assert_eq!(&ogg[pos..pos + 4], b"OggS", "missing OggS at {pos}");
        assert_eq!(ogg[pos + 4], 0);
        let htype = ogg[pos + 5];
        let granule = u64::from_le_bytes(ogg[pos + 6..pos + 14].try_into().unwrap());
        let stored_crc = u32::from_le_bytes(ogg[pos + 22..pos + 26].try_into().unwrap());
        let seg_count = ogg[pos + 26] as usize;
        let table = &ogg[pos + 27..pos + 27 + seg_count];
        let body_len: usize = table.iter().map(|&b| b as usize).sum();
        let body_start = pos + 27 + seg_count;
        let page_end = body_start + body_len;
        let computed_crc = ogg_page_crc32(&ogg[pos..page_end]);
        assert_eq!(stored_crc, computed_crc, "Ogg CRC mismatch at {pos}");
        pages.push((htype, granule, ogg[body_start..page_end].to_vec()));
        pos = page_end;
    }
    pages
}

fn make_binka_header(channels: u8, rate: u32, sample_count: u32) -> Vec<u8> {
    let mut h = Vec::with_capacity(28);
    h.extend_from_slice(b"ABEU");
    h.push(1); // version
    h.push(channels);
    h.extend_from_slice(&0u16.to_le_bytes()); // pad
    h.extend_from_slice(&rate.to_le_bytes());
    h.extend_from_slice(&sample_count.to_le_bytes());
    h.extend_from_slice(&716u16.to_le_bytes());
    h.extend_from_slice(&1u16.to_le_bytes());
    h.extend_from_slice(&2048u32.to_le_bytes());
    h.extend_from_slice(&0u16.to_le_bytes()); // seek_table_entry_count
    h.extend_from_slice(&1u16.to_le_bytes());
    h
}

fn make_rada_header(channels: u8, rate_idx: u8) -> Vec<u8> {
    let mut h = vec![0u8; 40];
    h[0..4].copy_from_slice(b"ADAR");
    h[4..8].copy_from_slice(&512u32.to_le_bytes());
    h[8] = 1; // version
    h[9] = channels;
    h[10..12].copy_from_slice(&16u16.to_le_bytes());
    h[15] = rate_idx; // 3 = 48000
    h[16..24].copy_from_slice(&48000u64.to_le_bytes());
    h[24..32].copy_from_slice(&1024u64.to_le_bytes());
    h
}

/// Pure-Rust UE MS-ADPCM encoder matching `AudioFormatADPCM.cpp:241-339`
/// for deterministic testing of planar, block-interleaved, and headerless decoding.
fn encode_ue_ms_adpcm_mono_block(samples: &[i16], block_size: usize) -> Vec<u8> {
    const ADAPT_TABLE: [i32; 16] = [
        230, 230, 230, 230, 307, 409, 512, 614, 768, 614, 512, 409, 307, 230, 230, 230,
    ];
    let mut block = Vec::with_capacity(block_size);
    let mut s2 = *samples.first().unwrap_or(&0) as i32;
    let mut s1 = *samples.get(1).unwrap_or(&0) as i32;
    let mut delta = 230i32;
    let coef1 = 256i32; // predictor 0 -> (256, 0)
    let coef2 = 0i32;

    block.push(0u8); // CoefficientIndex = 0
    block.extend_from_slice(&(delta as i16).to_le_bytes());
    block.extend_from_slice(&(s1 as i16).to_le_bytes());
    block.extend_from_slice(&(s2 as i16).to_le_bytes());

    let mut enc_nibble = |target: i32| -> u8 {
        let pred = (s1 * coef1 + s2 * coef2) / 256;
        let err = target - pred;
        let mut nib = if err >= 0 {
            (err + delta / 2) / delta
        } else {
            (err - delta / 2) / delta
        };
        nib = nib.clamp(-8, 7);
        let u_nib = (nib & 0x0F) as u8;
        let recon = (pred + nib * delta).clamp(-32768, 32767);
        s2 = s1;
        s1 = recon;
        delta = ((delta * ADAPT_TABLE[u_nib as usize]) / 256).max(16);
        u_nib
    };

    let mut idx = 2usize;
    while block.len() < block_size {
        let hi = enc_nibble(*samples.get(idx).unwrap_or(&0) as i32);
        let lo = enc_nibble(*samples.get(idx + 1).unwrap_or(&0) as i32);
        idx += 2;
        block.push((hi << 4) | lo);
    }
    block
}

fn build_ue_ms_adpcm_riff(ch0: &[i16], ch1: &[i16], sample_rate: u32, planar: bool) -> Vec<u8> {
    let block_size = 512usize;
    let samples_per_block = (block_size - 7) * 2 + 2; // 1012
    let channels = 2u16;
    let blocks_per_ch = ch0.len().max(ch1.len()).div_ceil(samples_per_block);
    let mut ch0_blocks = Vec::new();
    let mut ch1_blocks = Vec::new();
    for b in 0..blocks_per_ch {
        let start = b * samples_per_block;
        let end = (start + samples_per_block).min(ch0.len());
        ch0_blocks.push(encode_ue_ms_adpcm_mono_block(&ch0[start..end], block_size));
        let end1 = (start + samples_per_block).min(ch1.len());
        ch1_blocks.push(encode_ue_ms_adpcm_mono_block(&ch1[start..end1], block_size));
    }

    let mut data_chunk = Vec::with_capacity(blocks_per_ch * block_size * 2);
    if planar {
        for b in &ch0_blocks {
            data_chunk.extend_from_slice(b);
        }
        for b in &ch1_blocks {
            data_chunk.extend_from_slice(b);
        }
    } else {
        for (b0, b1) in ch0_blocks.iter().zip(&ch1_blocks) {
            data_chunk.extend_from_slice(b0);
            data_chunk.extend_from_slice(b1);
        }
    }

    const COEFFS: [i16; 14] = [
        256, 0, 512, -256, 0, 0, 192, 64, 240, 0, 460, -208, 392, -232,
    ];
    let mut fmt = Vec::with_capacity(54);
    fmt.extend_from_slice(&0x0002u16.to_le_bytes());
    fmt.extend_from_slice(&channels.to_le_bytes());
    fmt.extend_from_slice(&sample_rate.to_le_bytes());
    fmt.extend_from_slice(
        &((sample_rate / samples_per_block as u32) * block_size as u32).to_le_bytes(),
    );
    fmt.extend_from_slice(&(block_size as u16).to_le_bytes());
    fmt.extend_from_slice(&4u16.to_le_bytes());
    fmt.extend_from_slice(&36u16.to_le_bytes()); // cbSize
    fmt.extend_from_slice(&(samples_per_block as u16).to_le_bytes());
    fmt.extend_from_slice(&7u16.to_le_bytes());
    for c in COEFFS {
        fmt.extend_from_slice(&c.to_le_bytes());
    }
    fmt.extend_from_slice(&(ch0.len() as u32).to_le_bytes()); // SamplesPerChannel

    let riff_len = 4 + 8 + fmt.len() + 8 + data_chunk.len();
    let mut out = Vec::with_capacity(8 + riff_len);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(riff_len as u32).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&(fmt.len() as u32).to_le_bytes());
    out.extend_from_slice(&fmt);
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(data_chunk.len() as u32).to_le_bytes());
    out.extend_from_slice(&data_chunk);
    out
}

#[test]
fn audio_format_detect_and_extensions() {
    assert_eq!(AudioFormat::detect(b"ABEU\x01\x02"), AudioFormat::Binka);
    assert_eq!(AudioFormat::Binka.extension(), "binka");

    assert_eq!(AudioFormat::detect(b"ADAR\x00\x02"), AudioFormat::Rada);
    assert_eq!(AudioFormat::Rada.extension(), "rada");

    assert_eq!(AudioFormat::detect(b"UEOPUS\0\0rest"), AudioFormat::Opus);
    assert_eq!(AudioFormat::detect(b"UE4OPUS\0rest"), AudioFormat::Opus);
    assert_eq!(AudioFormat::Opus.extension(), "opus");

    let mut ogg_opus = vec![0u8; 28 + 8];
    ogg_opus[0..4].copy_from_slice(b"OggS");
    ogg_opus[26] = 1;
    ogg_opus[27] = 8;
    ogg_opus[28..36].copy_from_slice(b"OpusHead");
    assert_eq!(AudioFormat::detect(&ogg_opus), AudioFormat::Opus);

    let mut ogg_vorbis = vec![0u8; 28 + 7];
    ogg_vorbis[0..4].copy_from_slice(b"OggS");
    ogg_vorbis[26] = 1;
    ogg_vorbis[27] = 7;
    ogg_vorbis[28..35].copy_from_slice(b"\x01vorbis");
    assert_eq!(AudioFormat::detect(&ogg_vorbis), AudioFormat::Ogg);
    assert_eq!(AudioFormat::Ogg.extension(), "ogg");

    assert_eq!(AudioFormat::Adpcm.extension(), "adpcm");
    assert_eq!(AudioFormat::Wav.extension(), "wav");
    assert_eq!(AudioFormat::Unknown.extension(), "bin");
}

#[test]
fn ue5_class_serialization_control_extension_and_cue_points() {
    // UE5.4+ (ue5 = 1012), ext = 0x02 + op = 0x01, LoadingBehavior = ForceInline,
    // cooked with 1 FSoundWaveCuePoint tagged struct!
    let names = [
        "None",
        "LoadingBehavior",
        "EnumProperty",
        "ESoundWaveLoadingBehavior",
        "ByteProperty",
        "ESoundWaveLoadingBehavior::ForceInline",
        "BINKA_SCVER_5028_TEST",
        "CuePointID",
        "IntProperty",
        "Label",
        "StrProperty",
    ];
    let mut w = BinaryWriter::new();
    w.write_u8(0x02); // EClassSerializationControlExtension::OverridableSerializationInformation
    w.write_u8(0x01); // EOverriddenPropertyOperation
                      // Tagged LoadingBehavior = ForceInline
    let mut enum_val = BinaryWriter::new();
    write_fname(&mut enum_val, 5);
    write_ue54_prop(&mut w, 1, 2, &[3, 4], &enum_val.into_bytes(), false);
    write_fname(&mut w, 0); // None
    w.write_i32(0); // ObjectGuid absent
    w.write_u32(1); // ESoundWaveFlag: CookedFlag
                    // PlatformCuePoints.Num() = 1
    w.write_i32(1);
    write_ue54_prop(&mut w, 7, 8, &[], &42i32.to_le_bytes(), false);
    let mut label_val = BinaryWriter::new();
    write_fstring_fixed(&mut label_val, "IntroMarker");
    write_ue54_prop(&mut w, 9, 10, &[], &label_val.into_bytes(), false);
    write_fname(&mut w, 0); // end of FSoundWaveCuePoint
                            // FFormatContainer (non-streaming because ForceInline)
    w.write_i32(1);
    write_fname(&mut w, 6); // BINKA_SCVER_5028_TEST -> stripped to BINKA
    let mut binka = make_binka_header(2, 48_000, 48_000);
    binka.extend_from_slice(&[0x99, 0x99, 0x10, 0x00]);
    write_inline_bulk(&mut w, &binka);
    w.write_bytes(&[0u8; 16]); // CompressedDataGuid

    let data = w.into_bytes();
    let (pkg, exp) = make_sound_pkg(&names, "UE54CueSound", data.len(), 522, 1012, 0, Vec::new());
    let sound = read_sound_wave(&pkg, &exp, &data, None).unwrap();
    assert_eq!(sound.format, AudioFormat::Binka);
    assert_eq!(sound.data, binka);

    // Negative cue point count must be rejected cleanly.
    let mut bad = BinaryWriter::new();
    bad.write_u8(0x00); // EClassSerializationControlExtension::NoExtension
    write_fname(&mut bad, 0);
    bad.write_i32(0);
    bad.write_u32(1);
    bad.write_i32(-5); // invalid cue_count
    let bad_bytes = bad.into_bytes();
    let (bad_pkg, bad_exp) =
        make_sound_pkg(&names, "BadCue", bad_bytes.len(), 522, 1012, 0, Vec::new());
    assert!(read_sound_wave(&bad_pkg, &bad_exp, &bad_bytes, None).is_err());
}

#[test]
fn ue5_sound_wave_flags_streaming_retry_and_preference() {
    // 1. Streaming inferred from ESoundWaveFlag OwnerLoadingBehavior = PrimeOnLoad (2),
    // with no bStreaming property!
    let names = ["None", "BINKA", "RADA", "OGG"];
    let mut w = BinaryWriter::new();
    w.write_u8(0x00);
    write_fname(&mut w, 0); // None
    w.write_i32(0); // ObjectGuid absent
    w.write_u32(1 | 2 | (2 << 2)); // CookedFlag | HasOwnerLB | PrimeOnLoad(2)
    w.write_i32(0); // PlatformCuePoints = 0
    w.write_bytes(&[0u8; 16]); // CompressedDataGuid
    w.write_i32(1); // NumChunks = 1
    write_fname(&mut w, 1); // BINKA
    let binka = make_binka_header(1, 48_000, 1024);
    w.write_u32(1 | 4); // IsCooked | IsInlined
    write_inline_bulk(&mut w, &binka);
    w.write_i32(binka.len() as i32);
    w.write_i32(binka.len() as i32);

    let data = w.into_bytes();
    let (pkg, exp) = make_sound_pkg(&names, "OwnerLB", data.len(), 522, 1018, 0, Vec::new());
    let sound = read_sound_wave(&pkg, &exp, &data, None).unwrap();
    assert_eq!(sound.format, AudioFormat::Binka);
    assert_eq!(sound.data, binka);

    // 2. Retry fallback: UE5 cooked sound with no LoadingBehavior (primary guesses streaming = true)
    // whose body is actually non-streaming FFormatContainer with RADA + BINKA -> prefers BINKA!
    let mut w2 = BinaryWriter::new();
    w2.write_u8(0x00);
    write_fname(&mut w2, 0);
    w2.write_i32(0);
    w2.write_u32(1); // CookedFlag only
    w2.write_i32(0); // PlatformCuePoints = 0
    w2.write_i32(2); // FormatCount = 2
    write_fname(&mut w2, 2); // RADA
    let rada = make_rada_header(2, 3);
    write_inline_bulk(&mut w2, &rada);
    write_fname(&mut w2, 1); // BINKA
    write_inline_bulk(&mut w2, &binka);
    w2.write_bytes(&[0u8; 16]); // CompressedDataGuid

    let data2 = w2.into_bytes();
    let (pkg2, exp2) = make_sound_pkg(
        &names,
        "RetryNonStream",
        data2.len(),
        522,
        1018,
        0,
        Vec::new(),
    );
    let sound2 = read_sound_wave(&pkg2, &exp2, &data2, None).unwrap();
    assert_eq!(sound2.format, AudioFormat::Binka);
    assert_eq!(sound2.data, binka);
}

#[test]
fn ue5_streamed_chunks_strip_seek_tables_mode0_and_mode1() {
    let names = ["None", "BINKA_SCVER_5028"];
    let mut w = BinaryWriter::new();
    w.write_u8(0x00);
    write_fname(&mut w, 0);
    w.write_i32(0);
    w.write_u32(1); // CookedFlag
    w.write_i32(0); // PlatformCuePoints = 0
    w.write_bytes(&[0u8; 16]); // CompressedDataGuid
    w.write_i32(3); // NumChunks = 3
    write_fname(&mut w, 1); // BINKA_SCVER_5028

    let binka_hdr = make_binka_header(1, 48_000, 48_000);
    // Chunk 0: inline header (Flags = 0x05 = IsCooked | IsInlined, no SeekOffset)
    w.write_u32(1 | 4);
    write_inline_bulk(&mut w, &binka_hdr);
    w.write_i32(binka_hdr.len() as i32);
    w.write_i32(binka_hdr.len() as i32);

    // Chunk 1: Mode 0 SEEK table + frame payload in .ubulk (Flags = 0x03 = IsCooked | HasSeekOffset)
    let mut chunk1 = Vec::new();
    chunk1.extend_from_slice(b"SEEK");
    chunk1.push(0); // Mode 0
    chunk1.extend_from_slice(&1920u16.to_le_bytes()); // AudioFramesPerEntry
    chunk1.extend_from_slice(&0u32.to_le_bytes()); // StartTimeOffset
    chunk1.extend_from_slice(&2i32.to_le_bytes()); // Deltas.Num() = 2
    chunk1.extend_from_slice(&100u16.to_le_bytes());
    chunk1.extend_from_slice(&200u16.to_le_bytes());
    let frame1 = [0x99u8, 0x99, 0x04, 0x00, 0xAA, 0xBB, 0xCC, 0xDD];
    chunk1.extend_from_slice(&frame1);

    // Chunk 2: Mode 1 SEEK table + frame payload + 4 padding bytes trimmed by AudioDataSize
    let mut chunk2 = Vec::new();
    chunk2.extend_from_slice(b"SEEK");
    chunk2.push(1); // Mode 1
    chunk2.extend_from_slice(&2i32.to_le_bytes()); // DeltaOffsets.Num() = 2
    chunk2.extend_from_slice(&0u16.to_le_bytes());
    chunk2.extend_from_slice(&64u16.to_le_bytes());
    chunk2.extend_from_slice(&1920u32.to_le_bytes()); // FirstTimeItem
    chunk2.extend_from_slice(&1i32.to_le_bytes()); // DeltaTimes.Num() = 1
    chunk2.extend_from_slice(&960u16.to_le_bytes());
    let frame2 = [0x99u8, 0x99, 0x02, 0x00, 0x11, 0x22];
    chunk2.extend_from_slice(&frame2);
    let chunk2_audio_len = chunk2.len() as i32;
    chunk2.extend_from_slice(&[0xEE, 0xEE, 0xEE, 0xEE]); // padding beyond AudioDataSize

    let mut ubulk = Vec::new();
    let off1 = 0i64;
    ubulk.extend_from_slice(&chunk1);
    let off2 = ubulk.len() as i64;
    ubulk.extend_from_slice(&chunk2);

    // Chunk 1 entry
    w.write_u32(1 | 2); // IsCooked | HasSeekOffset
    write_ubulk_ref(&mut w, off1, chunk1.len() as i32);
    w.write_i32(chunk1.len() as i32);
    w.write_i32(chunk1.len() as i32);
    w.write_u32(0); // SeekOffsetInAudioFrames

    // Chunk 2 entry
    w.write_u32(1 | 2);
    write_ubulk_ref(&mut w, off2, chunk2.len() as i32);
    w.write_i32(chunk2.len() as i32);
    w.write_i32(chunk2_audio_len);
    w.write_u32(1920); // SeekOffsetInAudioFrames

    let data = w.into_bytes();
    let (pkg, exp) = make_sound_pkg(
        &names,
        "StreamedBinka",
        data.len(),
        522,
        1018,
        0,
        Vec::new(),
    );
    let sound = read_sound_wave(&pkg, &exp, &data, Some(&ubulk)).unwrap();
    assert_eq!(sound.format, AudioFormat::Binka);
    let mut expected = binka_hdr;
    expected.extend_from_slice(&frame1);
    expected.extend_from_slice(&frame2);
    assert_eq!(sound.data, expected);

    // Truncated / unknown mode SEEK table fails cleanly without panicking.
    let mut bad_seek = BinaryWriter::new();
    bad_seek.write_u8(0x00);
    write_fname(&mut bad_seek, 0);
    bad_seek.write_i32(0);
    bad_seek.write_u32(1);
    bad_seek.write_i32(0);
    bad_seek.write_bytes(&[0u8; 16]);
    bad_seek.write_i32(1);
    write_fname(&mut bad_seek, 1);
    bad_seek.write_u32(1 | 4);
    let bad_payload = b"SEEK\x63\x00\x00\x00\x00"; // mode 99
    write_inline_bulk(&mut bad_seek, bad_payload);
    bad_seek.write_i32(bad_payload.len() as i32);
    bad_seek.write_i32(bad_payload.len() as i32);
    let bad_bytes = bad_seek.into_bytes();
    let (bpkg, bexp) = make_sound_pkg(&names, "BadSeek", bad_bytes.len(), 522, 1018, 0, Vec::new());
    assert!(matches!(
        read_sound_wave(&bpkg, &bexp, &bad_bytes, None),
        Err(ParseError::InvalidData { .. })
    ));
}

#[test]
fn ue5_rada_streamed_extracts_and_to_wav_returns_unsupported() {
    let names = ["None", "RADA"];
    let mut w = BinaryWriter::new();
    w.write_u8(0x00);
    write_fname(&mut w, 0);
    w.write_i32(0);
    w.write_u32(1); // CookedFlag
    w.write_i32(0); // CuePoints = 0
    w.write_bytes(&[0u8; 16]); // CompressedDataGuid
    w.write_i32(2); // NumChunks = 2
    write_fname(&mut w, 1); // RADA

    let rada_hdr = make_rada_header(2, 3);
    w.write_u32(1 | 4);
    write_inline_bulk(&mut w, &rada_hdr);
    w.write_i32(rada_hdr.len() as i32);
    w.write_i32(rada_hdr.len() as i32);

    let mut chunk1 = Vec::new();
    chunk1.extend_from_slice(b"SEEK\x00");
    chunk1.extend_from_slice(&1024u16.to_le_bytes());
    chunk1.extend_from_slice(&0u32.to_le_bytes());
    chunk1.extend_from_slice(&0i32.to_le_bytes()); // 0 entries
    chunk1.extend_from_slice(&[0x55, 0xAA, 0xBB, 0xCC]);

    w.write_u32(1 | 2);
    write_ubulk_ref(&mut w, 0, chunk1.len() as i32);
    w.write_i32(chunk1.len() as i32);
    w.write_i32(chunk1.len() as i32);
    w.write_u32(0);

    let data = w.into_bytes();
    let (pkg, exp) = make_sound_pkg(&names, "StreamedRada", data.len(), 522, 1018, 0, Vec::new());
    let sound = read_sound_wave(&pkg, &exp, &data, Some(&chunk1)).unwrap();
    assert_eq!(sound.format, AudioFormat::Rada);
    assert_eq!(sound.format.extension(), "rada");
    let mut expected = rada_hdr;
    expected.extend_from_slice(&[0x55, 0xAA, 0xBB, 0xCC]);
    assert_eq!(sound.data, expected);

    let err = to_wav(&sound).unwrap_err();
    assert!(matches!(err, ParseError::Unsupported(_)), "got: {err:?}");
    assert!(err.to_string().contains("RADA"), "got: {err}");
}

#[test]
fn ueopus_and_ue4opus_wrap_to_valid_ogg_opus_with_multichannel_and_crc() {
    // Build a 6-channel (5.1) UEOPUS\0\0 payload inside a UE5 SoundWave
    let mut ueopus = Vec::new();
    ueopus.extend_from_slice(b"UEOPUS\0\0");
    ueopus.push(0); // version
    ueopus.push(6); // 6 channels (5.1)
    ueopus.extend_from_slice(&48_000u32.to_le_bytes()); // SampleRate
    ueopus.extend_from_slice(&48_000u32.to_le_bytes()); // EncodedSampleRate
    ueopus.extend_from_slice(&1440u64.to_le_bytes()); // ActiveSampleCount
    ueopus.extend_from_slice(&2u32.to_le_bytes()); // NumEncodedFrames
    ueopus.extend_from_slice(&312i32.to_le_bytes()); // NumPreSkipSamples
    ueopus.extend_from_slice(&168i32.to_le_bytes()); // NumSilentSamplesAtBeginning
    ueopus.extend_from_slice(&0i32.to_le_bytes()); // NumSilentSamplesAtEnd
                                                   // Dummy 20ms CELT Opus packets (TOC config 31 => 960 samples @ 48kHz)
    let pkt1 = [0xF8u8, 0xFF, 0xFE];
    let pkt2 = [0xF8u8, 0x01, 0x02, 0x03];
    ueopus.extend_from_slice(&(pkt1.len() as u16).to_le_bytes());
    ueopus.extend_from_slice(&pkt1);
    ueopus.extend_from_slice(&(pkt2.len() as u16).to_le_bytes());
    ueopus.extend_from_slice(&pkt2);

    let names = ["None", "OPUS"];
    let mut w = BinaryWriter::new();
    w.write_u8(0x00);
    write_fname(&mut w, 0);
    w.write_i32(0);
    w.write_u32(1); // CookedFlag
    w.write_i32(0);
    w.write_i32(1);
    write_fname(&mut w, 1);
    write_inline_bulk(&mut w, &ueopus);
    w.write_bytes(&[0u8; 16]);
    let data = w.into_bytes();

    let (pkg, exp) = make_sound_pkg(&names, "Opus51", data.len(), 522, 1018, 0, Vec::new());
    let sound = read_sound_wave(&pkg, &exp, &data, None).unwrap();
    assert_eq!(sound.format, AudioFormat::Opus);
    assert_eq!(sound.format.extension(), "opus");

    let pages = verify_ogg_opus_pages(&sound.data);
    assert_eq!(pages.len(), 3);
    // Page 0: BOS OpusHead (mapping_family = 1, 6 ch: streams=4, coupled=2, [0,4,1,2,3,5])
    assert_eq!(pages[0].0, 0x02);
    let head = &pages[0].2;
    assert_eq!(&head[0..8], b"OpusHead");
    assert_eq!(head[8], 1);
    assert_eq!(head[9], 6);
    assert_eq!(u16::from_le_bytes([head[10], head[11]]), 480); // 312 + 168
    assert_eq!(u32::from_le_bytes(head[12..16].try_into().unwrap()), 48_000);
    assert_eq!(head[18], 1); // mapping_family 1
    assert_eq!(&head[19..27], &[4, 2, 0, 4, 1, 2, 3, 5]);
    // Page 1: OpusTags
    assert_eq!(&pages[1].2[0..8], b"OpusTags");
    // Page 2: EOS audio page with clamped granule = pre_skip (480) + active (1440) = 1920
    assert_eq!(pages[2].0, 0x04);
    assert_eq!(pages[2].1, 1920);

    // Also verify UE4OPUS\0 (v1 and v2)
    let mut ue4_v2 = Vec::new();
    ue4_v2.extend_from_slice(b"UE4OPUS\0");
    ue4_v2.extend_from_slice(&48_000u16.to_le_bytes());
    ue4_v2.extend_from_slice(&960u32.to_le_bytes());
    ue4_v2.push(2); // stereo
    ue4_v2.extend_from_slice(&1u16.to_le_bytes()); // 1 frame
    ue4_v2.extend_from_slice(&3u16.to_le_bytes()); // frame size
    ue4_v2.extend_from_slice(&960u16.to_le_bytes()); // v2 frame samples
    ue4_v2.extend_from_slice(&pkt1);

    let ogg4 = ue_opus_to_ogg_opus(&ue4_v2).unwrap();
    let pages4 = verify_ogg_opus_pages(&ogg4);
    assert_eq!(pages4[0].2[9], 2);
    assert_eq!(pages4[0].2[18], 0); // mapping_family 0 for stereo
    assert_eq!(pages4[2].2, pkt1);
}

#[test]
fn pure_rust_ue_ms_adpcm_planar_interleaved_headerless_and_ima() {
    // Generate stereo 22050 Hz sine wave (~0.1s)
    let rate = 22_050u32;
    let total_samples = 2205usize;
    let ch0: Vec<i16> = (0..total_samples)
        .map(|i| {
            ((i as f64 * 440.0 * 2.0 * std::f64::consts::PI / rate as f64).sin() * 14000.0) as i16
        })
        .collect();
    let ch1: Vec<i16> = (0..total_samples)
        .map(|i| {
            ((i as f64 * 660.0 * 2.0 * std::f64::consts::PI / rate as f64).sin() * 12000.0) as i16
        })
        .collect();

    // 1. Non-streaming FFormatContainer "ADPCM" (channel-planar RIFF 0x0002)
    let planar_riff = build_ue_ms_adpcm_riff(&ch0, &ch1, rate, true);
    let names = ["None", "ADPCM", "SampleRate", "IntProperty", "NumChannels"];
    let mut w = BinaryWriter::new();
    w.write_u8(0x00);
    write_fname(&mut w, 0);
    w.write_i32(0);
    w.write_u32(1); // CookedFlag
    w.write_i32(0);
    w.write_i32(1);
    write_fname(&mut w, 1);
    write_inline_bulk(&mut w, &planar_riff);
    w.write_bytes(&[0u8; 16]);
    let data = w.into_bytes();

    let (pkg, exp) = make_sound_pkg(&names, "PlanarAdpcm", data.len(), 522, 1018, 0, Vec::new());
    let sound = read_sound_wave(&pkg, &exp, &data, None).unwrap();
    assert_eq!(sound.format, AudioFormat::Wav);
    assert_eq!(sound.adpcm_planar, Some(true));
    let decoded_wav = to_wav(&sound).unwrap();
    let wav_info = parse_wav(&decoded_wav).unwrap();
    assert_eq!(
        (wav_info.format_tag, wav_info.channels, wav_info.sample_rate),
        (1, 2, rate)
    );
    assert_eq!(wav_info.data.len(), total_samples * 2 * 2);

    // Verify decoded samples preserve channel separation and closely match original sine waves!
    let pcm = &decoded_wav[wav_info.data];
    let mut max_err = 0i32;
    for i in 0..total_samples {
        let d0 = i16::from_le_bytes([pcm[i * 4], pcm[i * 4 + 1]]) as i32;
        let d1 = i16::from_le_bytes([pcm[i * 4 + 2], pcm[i * 4 + 3]]) as i32;
        max_err = max_err
            .max((d0 - ch0[i] as i32).abs())
            .max((d1 - ch1[i] as i32).abs());
    }
    assert!(
        max_err < 1200,
        "UE MS-ADPCM planar error too large: {max_err}"
    );

    // 2. Streaming "ADPCM" (block-interleaved RIFF 0x0002 split across chunk 0 + chunk 1 .ubulk)
    let inter_riff = build_ue_ms_adpcm_riff(&ch0, &ch1, rate, false);
    let split_at = 78 + 1024; // header + 1 stereo block pair
    let (c0, c1) = inter_riff.split_at(split_at);
    let mut w2 = BinaryWriter::new();
    w2.write_u8(0x00);
    write_fname(&mut w2, 0);
    w2.write_i32(0);
    w2.write_u32(1);
    w2.write_i32(0);
    w2.write_bytes(&[0u8; 16]);
    w2.write_i32(2);
    write_fname(&mut w2, 1);
    w2.write_u32(1 | 4);
    write_inline_bulk(&mut w2, c0);
    w2.write_i32(c0.len() as i32);
    w2.write_i32(c0.len() as i32);
    w2.write_u32(1 | 2);
    write_ubulk_ref(&mut w2, 0, c1.len() as i32);
    w2.write_i32(c1.len() as i32);
    w2.write_i32(c1.len() as i32);
    w2.write_u32(0);
    let data2 = w2.into_bytes();

    let (pkg2, exp2) = make_sound_pkg(&names, "StreamAdpcm", data2.len(), 522, 1018, 0, Vec::new());
    let sound2 = read_sound_wave(&pkg2, &exp2, &data2, Some(c1)).unwrap();
    assert_eq!(sound2.adpcm_planar, Some(false));
    let decoded2 = to_wav(&sound2).unwrap();
    assert_eq!(decoded2, decoded_wav);

    // 3. Headerless raw "ADPCM" blocks (no RIFF header, uses SampleRate/NumChannels properties)
    let raw_start = inter_riff.windows(4).position(|w| w == b"data").unwrap() + 8;
    let raw_blocks = &inter_riff[raw_start..];
    let mut w3 = BinaryWriter::new();
    w3.write_u8(0x00);
    write_ue54_prop(&mut w3, 2, 3, &[], &(rate as i32).to_le_bytes(), false);
    write_ue54_prop(&mut w3, 4, 3, &[], &2i32.to_le_bytes(), false);
    write_fname(&mut w3, 0);
    w3.write_i32(0);
    w3.write_u32(1);
    w3.write_i32(0);
    w3.write_bytes(&[0u8; 16]);
    w3.write_i32(1);
    write_fname(&mut w3, 1);
    w3.write_u32(1 | 4);
    write_inline_bulk(&mut w3, raw_blocks);
    w3.write_i32(raw_blocks.len() as i32);
    w3.write_i32(raw_blocks.len() as i32);
    let data3 = w3.into_bytes();

    let (pkg3, exp3) = make_sound_pkg(
        &names,
        "HeaderlessAdpcm",
        data3.len(),
        522,
        1018,
        0,
        Vec::new(),
    );
    let sound3 = read_sound_wave(&pkg3, &exp3, &data3, None).unwrap();
    assert_eq!(sound3.format, AudioFormat::Adpcm);
    assert_eq!(sound3.format.extension(), "adpcm");
    let decoded3 = to_wav(&sound3).unwrap();
    let info3 = parse_wav(&decoded3).unwrap();
    assert_eq!(
        (info3.format_tag, info3.channels, info3.sample_rate),
        (1, 2, rate)
    );
    assert!(info3.data.len() >= total_samples * 4);

    // 4. Standard MS IMA ADPCM (0x0011) RIFF WAV -> 16-bit PCM WAV
    let mut ima = Vec::new();
    let mut fmt_ima = Vec::new();
    fmt_ima.extend_from_slice(&0x0011u16.to_le_bytes());
    fmt_ima.extend_from_slice(&1u16.to_le_bytes());
    fmt_ima.extend_from_slice(&16_000u32.to_le_bytes());
    fmt_ima.extend_from_slice(&8_000u32.to_le_bytes());
    fmt_ima.extend_from_slice(&8u16.to_le_bytes()); // 4B header + 4B (8 samples)
    fmt_ima.extend_from_slice(&4u16.to_le_bytes());
    let blk_ima = [0x00u8, 0x01, 0x10, 0x00, 0x12, 0x34, 0x56, 0x78]; // pred=256, idx=16 + 8 nibbles
    let riff_len = 4 + 8 + fmt_ima.len() + 8 + blk_ima.len();
    ima.extend_from_slice(b"RIFF");
    ima.extend_from_slice(&(riff_len as u32).to_le_bytes());
    ima.extend_from_slice(b"WAVEfmt ");
    ima.extend_from_slice(&(fmt_ima.len() as u32).to_le_bytes());
    ima.extend_from_slice(&fmt_ima);
    ima.extend_from_slice(b"data");
    ima.extend_from_slice(&(blk_ima.len() as u32).to_le_bytes());
    ima.extend_from_slice(&blk_ima);
    let ima_pcm = to_wav(&IrSound::new("ImaTest", "SoundWave", ima)).unwrap();
    let ima_info = parse_wav(&ima_pcm).unwrap();
    assert_eq!(
        (ima_info.format_tag, ima_info.channels, ima_info.sample_rate),
        (1, 1, 16_000)
    );
    assert_eq!(ima_info.data.len(), 9 * 2); // 1 header sample + 8 nibble samples

    // 5. Standard Windows 2-ch interleaved MS-ADPCM (cbSize = 32, nBlockAlign = 18, wSamplesPerBlock = 6)
    let mut std_ms = Vec::new();
    let mut fmt_ms = Vec::new();
    fmt_ms.extend_from_slice(&0x0002u16.to_le_bytes());
    fmt_ms.extend_from_slice(&2u16.to_le_bytes());
    fmt_ms.extend_from_slice(&22_050u32.to_le_bytes());
    fmt_ms.extend_from_slice(&22_050u32.to_le_bytes());
    fmt_ms.extend_from_slice(&18u16.to_le_bytes()); // 7*2 + 4 bytes nibbles = 6 frames
    fmt_ms.extend_from_slice(&4u16.to_le_bytes());
    fmt_ms.extend_from_slice(&32u16.to_le_bytes());
    fmt_ms.extend_from_slice(&6u16.to_le_bytes()); // wSamplesPerBlock
    fmt_ms.extend_from_slice(&7u16.to_le_bytes());
    for c in [
        256i16, 0, 512, -256, 0, 0, 192, 64, 240, 0, 460, -208, 392, -232,
    ] {
        fmt_ms.extend_from_slice(&c.to_le_bytes());
    }
    let mut blk_ms = Vec::new();
    blk_ms.extend_from_slice(&[0u8, 0]); // pred ch0, ch1
    blk_ms.extend_from_slice(&230i16.to_le_bytes()); // delta ch0
    blk_ms.extend_from_slice(&230i16.to_le_bytes()); // delta ch1
    blk_ms.extend_from_slice(&200i16.to_le_bytes()); // s1 ch0
    blk_ms.extend_from_slice(&(-200i16).to_le_bytes()); // s1 ch1
    blk_ms.extend_from_slice(&100i16.to_le_bytes()); // s2 ch0
    blk_ms.extend_from_slice(&(-100i16).to_le_bytes()); // s2 ch1
    blk_ms.extend_from_slice(&[0x1F, 0x2E, 0x00, 0x00]); // 4 frame pairs = 8 nibbles = 4 samples/ch
    let std_riff_len = 4 + 8 + fmt_ms.len() + 8 + blk_ms.len();
    std_ms.extend_from_slice(b"RIFF");
    std_ms.extend_from_slice(&(std_riff_len as u32).to_le_bytes());
    std_ms.extend_from_slice(b"WAVEfmt ");
    std_ms.extend_from_slice(&(fmt_ms.len() as u32).to_le_bytes());
    std_ms.extend_from_slice(&fmt_ms);
    std_ms.extend_from_slice(b"data");
    std_ms.extend_from_slice(&(blk_ms.len() as u32).to_le_bytes());
    std_ms.extend_from_slice(&blk_ms);
    let std_pcm = to_wav(&IrSound::new("StdMsAdpcm", "SoundWave", std_ms)).unwrap();
    let std_info = parse_wav(&std_pcm).unwrap();
    assert_eq!(
        (std_info.format_tag, std_info.channels, std_info.sample_rate),
        (1, 2, 22_050)
    );
    assert_eq!(std_info.data.len(), 6 * 2 * 2);
}

#[test]
fn uncooked_ue5_editor_bulk_data_package_trailer_and_oodle_rejection() {
    let build_uncooked_with_trailer = |wav_bytes: &[u8]| -> (Package, ExportEntry, Vec<u8>) {
        let names = ["None"];
        let payload_id = [0x42u8; 20];
        let mut w = BinaryWriter::new();
        w.write_u8(0x00); // EClassSerializationControlExtension
        write_fname(&mut w, 0); // None
        w.write_i32(0); // ObjectGuid absent
        w.write_u32(0); // !bCooked
                        // FEditorBulkData stored in FPackageTrailer (flag 1 << 9)
        w.write_u32(1 << 9);
        w.write_bytes(&[0x11u8; 16]); // BulkDataId
        w.write_bytes(&payload_id);
        w.write_i64(wav_bytes.len() as i64);
        w.write_bytes(&[0u8; 16]); // CompressedDataGuid
        let export_len = w.position() as usize;

        // FCompressedBuffer (method 0 = uncompressed)
        let mut cb = vec![0u8; 64];
        cb[0..4].copy_from_slice(&0xB775_6362u32.to_be_bytes());
        cb[8] = 0; // method = None
        cb[16..24].copy_from_slice(&(wav_bytes.len() as u64).to_be_bytes());
        cb[24..32].copy_from_slice(&((64 + wav_bytes.len()) as u64).to_be_bytes());
        cb.extend_from_slice(wav_bytes);

        // Append FPackageTrailer (version 2)
        let trailer_pos = w.position() as usize;
        let entry_len = 20 + 8 + 8 + 8 + 2 + 2 + 1;
        let header_len = 8 + 4 + 4 + 8 + 4 + entry_len;
        w.write_u64(0xD1C4_3B2E_80A5_F697); // TRAILER_HEADER_TAG
        w.write_u32(2); // version
        w.write_u32(header_len as u32);
        w.write_u64(cb.len() as u64);
        w.write_i32(1); // NumPayloads = 1
        w.write_bytes(&payload_id);
        w.write_i64(0); // offset inside payloads region
        w.write_u64(cb.len() as u64);
        w.write_u64(wav_bytes.len() as u64);
        w.write_u16(0); // flags
        w.write_u16(0); // filter_flags
        w.write_u8(0); // access_mode = local
        w.write_bytes(&cb);
        let trailer_len = ((w.position() as usize) - trailer_pos + 20) as u64;
        w.write_u64(0x29BF_CA04_5138_DE76); // TRAILER_FOOTER_TAG
        w.write_u64(trailer_len);
        w.write_u32(PACKAGE_FILE_TAG);

        let full_data = w.into_bytes();
        let (pkg, mut exp) = make_sound_pkg(
            &names,
            "UncookedTrailer",
            export_len,
            522,
            1018,
            0,
            vec![CustomVersion {
                key: unrealizer_core::package::primitives::FGuid {
                    a: FUE5_MAIN_STREAM_GUID.0,
                    b: FUE5_MAIN_STREAM_GUID.1,
                    c: FUE5_MAIN_STREAM_GUID.2,
                    d: FUE5_MAIN_STREAM_GUID.3,
                },
                version: 121,
            }],
        );
        exp.serial_size = export_len as i64;
        (pkg, exp, full_data)
    };

    let wav = write_pcm_wav(1, 44_100, 16, &[1, 0, 2, 0, 3, 0, 4, 0]);
    let (pkg, exp, data) = build_uncooked_with_trailer(&wav);
    let sound = read_sound_wave(&pkg, &exp, &data, None).unwrap();
    assert_eq!(sound.format, AudioFormat::Wav);
    assert_eq!(sound.data, wav);

    // wFormatTag == 0xFFFF (Oodle Wave) must be rejected cleanly with ParseError::Unsupported
    // both via read_sound_wave and via read_sound_export (must NOT fall back to find_payload).
    let mut oodle_wav = wav.clone();
    oodle_wav[20..22].copy_from_slice(&0xFFFFu16.to_le_bytes());
    let (opkg, oexp, odata) = build_uncooked_with_trailer(&oodle_wav);
    let err = read_sound_wave(&opkg, &oexp, &odata, None).unwrap_err();
    assert!(matches!(err, ParseError::Unsupported(_)), "got: {err:?}");
    assert!(err.to_string().contains("0xFFFF"), "got: {err}");
    let exp_err = read_sound_export(&opkg, 0, &odata, None).unwrap_err();
    assert!(
        matches!(exp_err, ParseError::Unsupported(_)),
        "read_sound_export must preserve ParseError::Unsupported, got: {exp_err:?}"
    );
}

#[test]
fn guarded_ffmpeg_round_trip_for_ueopus_to_wav() {
    let has_ffmpeg_opus = Command::new("ffmpeg")
        .arg("-version")
        .output()
        .is_ok_and(|o| o.status.success());
    if !has_ffmpeg_opus {
        return;
    }

    // Build a minimal valid Opus stream with ffmpeg (if libopus is available) -> wrap into UEOPUS\0\0 -> decode back via to_wav!
    let tmp = std::env::temp_dir().join(format!("unrealizer-opus-test-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&tmp);
    let in_wav = tmp.join("in.wav");
    let out_opus = tmp.join("in.opus");
    let pcm_samples: Vec<u8> = (0..4800)
        .flat_map(|i| {
            let s =
                ((i as f64 * 440.0 * 2.0 * std::f64::consts::PI / 48000.0).sin() * 16000.0) as i16;
            s.to_le_bytes()
        })
        .collect();
    std::fs::write(&in_wav, write_pcm_wav(1, 48_000, 16, &pcm_samples)).unwrap();
    let enc = Command::new("ffmpeg")
        .args(["-nostdin", "-loglevel", "error", "-y", "-i"])
        .arg(&in_wav)
        .args(["-c:a", "libopus", "-b:a", "64k"])
        .arg(&out_opus)
        .output();
    let Ok(enc_out) = enc else {
        let _ = std::fs::remove_dir_all(&tmp);
        return;
    };
    if !enc_out.status.success() {
        let _ = std::fs::remove_dir_all(&tmp);
        return;
    }
    let ogg = std::fs::read(&out_opus).unwrap();
    let _ = std::fs::remove_dir_all(&tmp);

    // Extract raw Opus packets from Ogg pages 2..N into UEOPUS\0\0
    let pages = verify_ogg_opus_pages(&ogg);
    let mut packets: Vec<Vec<u8>> = Vec::new();
    let mut pos = 0usize;
    let mut page_idx = 0usize;
    while pos < ogg.len() {
        let segs = ogg[pos + 26] as usize;
        let table = &ogg[pos + 27..pos + 27 + segs];
        let body_start = pos + 27 + segs;
        let body_len: usize = table.iter().map(|&b| b as usize).sum();
        if page_idx >= 2 {
            let mut off = body_start;
            let mut cur = Vec::new();
            for &lace in table {
                cur.extend_from_slice(&ogg[off..off + lace as usize]);
                off += lace as usize;
                if lace < 255 {
                    packets.push(std::mem::take(&mut cur));
                }
            }
        }
        pos = body_start + body_len;
        page_idx += 1;
    }
    assert!(!packets.is_empty());
    let pre_skip = u16::from_le_bytes([pages[0].2[10], pages[0].2[11]]) as i32;

    let mut ueopus = Vec::new();
    ueopus.extend_from_slice(b"UEOPUS\0\0");
    ueopus.push(0);
    ueopus.push(1);
    ueopus.extend_from_slice(&48_000u32.to_le_bytes());
    ueopus.extend_from_slice(&48_000u32.to_le_bytes());
    ueopus.extend_from_slice(&4800u64.to_le_bytes());
    ueopus.extend_from_slice(&(packets.len() as u32).to_le_bytes());
    ueopus.extend_from_slice(&pre_skip.to_le_bytes());
    ueopus.extend_from_slice(&0i32.to_le_bytes());
    ueopus.extend_from_slice(&0i32.to_le_bytes());
    for p in &packets {
        ueopus.extend_from_slice(&(p.len() as u16).to_le_bytes());
        ueopus.extend_from_slice(p);
    }

    let wrapped = ue_opus_to_ogg_opus(&ueopus).unwrap();
    let sound = IrSound::new("FfmpegOpusTest", "SoundWave", wrapped);
    assert_eq!(sound.format, AudioFormat::Opus);
    let wav = to_wav(&sound).unwrap();
    let info = parse_wav(&wav).unwrap();
    assert_eq!(
        (info.format_tag, info.channels, info.sample_rate),
        (1, 1, 48_000)
    );
    assert!(!info.data.is_empty());
}

#[test]
fn corrupt_binka_payload_returns_unsupported_cleanly() {
    // Corrupt Binka payload returns ParseError::Unsupported cleanly from to_wav.
    let bad_binka = IrSound::with_format(
        "BadBinka",
        "SoundWave",
        AudioFormat::Binka,
        b"ABEU_corrupt".to_vec(),
    );
    assert!(matches!(
        to_wav(&bad_binka),
        Err(ParseError::Unsupported(_))
    ));
}

fn extract_ogg_packets(ogg: &[u8]) -> Vec<Vec<u8>> {
    let mut packets = Vec::new();
    let mut pos = 0usize;
    let mut page_idx = 0usize;
    let mut cur = Vec::new();
    while pos < ogg.len() {
        let segs = ogg[pos + 26] as usize;
        let table = &ogg[pos + 27..pos + 27 + segs];
        let body_start = pos + 27 + segs;
        let body_len: usize = table.iter().map(|&b| b as usize).sum();
        if page_idx >= 2 {
            let mut off = body_start;
            for &lace in table {
                cur.extend_from_slice(&ogg[off..off + lace as usize]);
                off += lace as usize;
                if lace < 255 {
                    packets.push(std::mem::take(&mut cur));
                }
            }
        }
        pos = body_start + body_len;
        page_idx += 1;
    }
    packets
}

#[test]
fn ueopus_multipage_long_packet_lacing_and_ue4opus_padding() {
    // 20 packets of 600B (>= 255B Ogg lacing [255, 255, 90]) split across multiple audio pages.
    let mut ueopus = Vec::new();
    ueopus.extend_from_slice(b"UEOPUS\0\0");
    ueopus.push(0); // version
    ueopus.push(2); // stereo
    ueopus.extend_from_slice(&48_000u32.to_le_bytes());
    ueopus.extend_from_slice(&48_000u32.to_le_bytes());
    ueopus.extend_from_slice(&(20u64 * 960).to_le_bytes());
    ueopus.extend_from_slice(&20u32.to_le_bytes());
    ueopus.extend_from_slice(&0i32.to_le_bytes());
    ueopus.extend_from_slice(&0i32.to_le_bytes());
    ueopus.extend_from_slice(&0i32.to_le_bytes());

    let mut expected_pkts = Vec::new();
    for idx in 0..20u8 {
        let mut pkt = vec![0xFCu8; 600]; // TOC config 31, stereo => 960 samples @ 48 kHz
        pkt[1] = idx;
        pkt[599] = idx ^ 0x5A;
        ueopus.extend_from_slice(&(pkt.len() as u16).to_le_bytes());
        ueopus.extend_from_slice(&pkt);
        expected_pkts.push(pkt);
    }

    let ogg = ue_opus_to_ogg_opus(&ueopus).unwrap();
    let pages = verify_ogg_opus_pages(&ogg);
    // BOS + Tags + at least 2 audio pages (20 * 3 = 60 segments > 16 segment threshold).
    assert!(
        pages.len() >= 5,
        "expected >= 5 Ogg pages, got {}",
        pages.len()
    );
    assert_eq!(pages[0].0, 0x02);
    assert_eq!(pages.last().unwrap().0, 0x04);
    assert_eq!(pages.last().unwrap().1, 20 * 960);
    assert_eq!(extract_ogg_packets(&ogg), expected_pkts);

    // UE4OPUS\0 v1 with 2 trailing zero padding bytes must NOT fall back to v2 and strip 2 packet bytes.
    let pkt_v1 = [0xF8u8, 0xFF, 0xFE, 0x12, 0x34];
    let mut ue4_padded = Vec::new();
    ue4_padded.extend_from_slice(b"UE4OPUS\0");
    ue4_padded.extend_from_slice(&48_000u16.to_le_bytes());
    ue4_padded.extend_from_slice(&960u32.to_le_bytes());
    ue4_padded.push(2);
    ue4_padded.extend_from_slice(&1u16.to_le_bytes());
    ue4_padded.extend_from_slice(&(pkt_v1.len() as u16).to_le_bytes());
    ue4_padded.extend_from_slice(&pkt_v1);
    ue4_padded.extend_from_slice(&[0x00, 0x00]); // trailing zero padding
    let ogg_v1 = ue_opus_to_ogg_opus(&ue4_padded).unwrap();
    let pages_v1 = verify_ogg_opus_pages(&ogg_v1);
    assert_eq!(pages_v1[2].2, pkt_v1);

    // Non-zero trailing garbage must return Err rather than misinterpreting pkt[0..2] as v2 frame_samples.
    let mut ue4_bad_pad = ue4_padded.clone();
    let n = ue4_bad_pad.len();
    ue4_bad_pad[n - 2] = 0xAA;
    ue4_bad_pad[n - 1] = 0xBB;
    assert!(ue_opus_to_ogg_opus(&ue4_bad_pad).is_err());
}

#[test]
fn guarded_ffmpeg_ueopus_6ch_surround_channel_integrity() {
    let has_ffmpeg = Command::new("ffmpeg")
        .arg("-version")
        .output()
        .is_ok_and(|o| o.status.success());
    if !has_ffmpeg {
        return;
    }

    let tmp = std::env::temp_dir().join(format!("unrealizer-opus6ch-test-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&tmp);
    let in_wav = tmp.join("in6.wav");
    let out_opus = tmp.join("in6.opus");
    let oracle_wav = tmp.join("oracle6.wav");

    // 6 distinct frequencies across channels 0..6 (5.1) so any channel swap fails exact comparison.
    let freqs = [220.0_f64, 330.0, 440.0, 550.0, 660.0, 880.0];
    let frames = 9600usize; // 0.2s @ 48 kHz
    let mut pcm = Vec::with_capacity(frames * 6 * 2);
    for i in 0..frames {
        let t = i as f64 / 48_000.0;
        for &f in &freqs {
            let s = ((t * f * 2.0 * std::f64::consts::PI).sin() * 12_000.0) as i16;
            pcm.extend_from_slice(&s.to_le_bytes());
        }
    }
    std::fs::write(&in_wav, write_pcm_wav(6, 48_000, 16, &pcm)).unwrap();

    let enc = Command::new("ffmpeg")
        .args(["-nostdin", "-loglevel", "error", "-y", "-i"])
        .arg(&in_wav)
        .args(["-c:a", "libopus", "-mapping_family", "1", "-b:a", "192k"])
        .arg(&out_opus)
        .output();
    let Ok(enc_out) = enc else {
        let _ = std::fs::remove_dir_all(&tmp);
        return;
    };
    if !enc_out.status.success() {
        let _ = std::fs::remove_dir_all(&tmp);
        return;
    }
    let dec = Command::new("ffmpeg")
        .args(["-nostdin", "-loglevel", "error", "-y", "-i"])
        .arg(&out_opus)
        .args(["-acodec", "pcm_s16le"])
        .arg(&oracle_wav)
        .output();
    let Ok(dec_out) = dec else {
        let _ = std::fs::remove_dir_all(&tmp);
        return;
    };
    if !dec_out.status.success() {
        let _ = std::fs::remove_dir_all(&tmp);
        return;
    }

    let ogg = std::fs::read(&out_opus).unwrap();
    let oracle_bytes = std::fs::read(&oracle_wav).unwrap();
    let _ = std::fs::remove_dir_all(&tmp);

    let pages = verify_ogg_opus_pages(&ogg);
    let packets = extract_ogg_packets(&ogg);
    assert!(!packets.is_empty());
    let pre_skip = u16::from_le_bytes([pages[0].2[10], pages[0].2[11]]) as i32;

    let mut ueopus = Vec::new();
    ueopus.extend_from_slice(b"UEOPUS\0\0");
    ueopus.push(0);
    ueopus.push(6);
    ueopus.extend_from_slice(&48_000u32.to_le_bytes());
    ueopus.extend_from_slice(&48_000u32.to_le_bytes());
    ueopus.extend_from_slice(&(frames as u64).to_le_bytes());
    ueopus.extend_from_slice(&(packets.len() as u32).to_le_bytes());
    ueopus.extend_from_slice(&pre_skip.to_le_bytes());
    ueopus.extend_from_slice(&0i32.to_le_bytes());
    ueopus.extend_from_slice(&0i32.to_le_bytes());
    for p in &packets {
        ueopus.extend_from_slice(&(p.len() as u16).to_le_bytes());
        ueopus.extend_from_slice(p);
    }

    let wrapped = ue_opus_to_ogg_opus(&ueopus).unwrap();
    let _ = verify_ogg_opus_pages(&wrapped);
    let sound = IrSound::new("Opus51RoundTrip", "SoundWave", wrapped);
    let decoded = to_wav(&sound).unwrap();

    let dec_info = parse_wav(&decoded).unwrap();
    let ora_info = parse_wav(&oracle_bytes).unwrap();
    assert_eq!((dec_info.channels, dec_info.sample_rate), (6, 48_000));
    let dec_pcm = &decoded[dec_info.data];
    let ora_pcm = &oracle_bytes[ora_info.data];
    assert_eq!(dec_pcm.len(), ora_pcm.len());
    let max_diff = dec_pcm
        .as_chunks::<2>()
        .0
        .iter()
        .zip(ora_pcm.as_chunks::<2>().0.iter())
        .map(|(a, b)| (i16::from_le_bytes(*a) as i32 - i16::from_le_bytes(*b) as i32).abs())
        .max()
        .unwrap_or(0);
    assert_eq!(
        max_diff, 0,
        "6ch UEOPUS channel mapping mismatch vs ffmpeg oracle"
    );
}

#[test]
fn streamed_soundwave_missing_ubulk_returns_error() {
    let names = ["None", "BINKA"];
    let mut w = BinaryWriter::new();
    w.write_u8(0x00);
    write_fname(&mut w, 0);
    w.write_i32(0); // ObjectGuid absent
    w.write_u32(1); // CookedFlag
    w.write_i32(0); // CuePoints = 0
    w.write_bytes(&[0u8; 16]); // CompressedDataGuid
    w.write_i32(2); // NumChunks = 2
    write_fname(&mut w, 1); // BINKA

    // Chunk 0 inline (0x05): 28B ABEU header only
    let binka_hdr = make_binka_header(1, 48_000, 48_000);
    w.write_u32(1 | 4);
    write_inline_bulk(&mut w, &binka_hdr);
    w.write_i32(binka_hdr.len() as i32);
    w.write_i32(binka_hdr.len() as i32);

    // Chunk 1 in missing .ubulk (0x03)
    w.write_u32(1 | 2);
    write_ubulk_ref(&mut w, 0, 1024);
    w.write_i32(1024);
    w.write_i32(1024);
    w.write_u32(0);

    let data = w.into_bytes();
    let (pkg, exp) = make_sound_pkg(
        &names,
        "MissingUbulkStream",
        data.len(),
        522,
        1018,
        0,
        Vec::new(),
    );

    let err = read_sound_wave(&pkg, &exp, &data, None).unwrap_err();
    assert!(
        matches!(err, ParseError::InvalidData { ref message, .. } if message.contains(".ubulk")),
        "expected missing .ubulk InvalidData error, got: {err:?}"
    );
    let exp_err = read_sound_export(&pkg, 0, &data, None).unwrap_err();
    assert!(
        matches!(exp_err, ParseError::InvalidData { ref message, .. } if message.contains(".ubulk")),
        "read_sound_export expected missing .ubulk error, got: {exp_err:?}"
    );
}

#[test]
fn ms_adpcm_hostile_nibbles_do_not_overflow_delta() {
    // Hostile all-0x77 / all-0x88 nibbles multiply delta by (614/256)^n / 3^n; must clamp cleanly without panic.
    for nibble_byte in [0x77u8, 0x88u8] {
        let mut blk = vec![nibble_byte; 512];
        blk[0] = 0; // coef index 0
        blk[1..3].copy_from_slice(&1000i16.to_le_bytes()); // initial delta
        blk[3..5].copy_from_slice(&100i16.to_le_bytes());
        blk[5..7].copy_from_slice(&(-100i16).to_le_bytes());

        let wav = decode_raw_ue_adpcm(&blk, 1, 22_050, 512, false).unwrap();
        let info = parse_wav(&wav).unwrap();
        assert_eq!(
            (info.format_tag, info.channels, info.sample_rate),
            (1, 1, 22_050)
        );
        assert!(!info.data.is_empty());

        // Also exercise standard interleaved 2-ch MS-ADPCM decoder path.
        let mut std_ms = Vec::new();
        let mut fmt_ms = Vec::new();
        fmt_ms.extend_from_slice(&0x0002u16.to_le_bytes());
        fmt_ms.extend_from_slice(&2u16.to_le_bytes());
        fmt_ms.extend_from_slice(&22_050u32.to_le_bytes());
        fmt_ms.extend_from_slice(&22_050u32.to_le_bytes());
        fmt_ms.extend_from_slice(&128u16.to_le_bytes());
        fmt_ms.extend_from_slice(&4u16.to_le_bytes());
        let mut std_blk = vec![nibble_byte; 128];
        std_blk[0] = 0;
        std_blk[1] = 0;
        std_blk[2..4].copy_from_slice(&2000i16.to_le_bytes());
        std_blk[4..6].copy_from_slice(&2000i16.to_le_bytes());
        std_blk[6..14].fill(0);
        let riff_len = 4 + 8 + fmt_ms.len() + 8 + std_blk.len();
        std_ms.extend_from_slice(b"RIFF");
        std_ms.extend_from_slice(&(riff_len as u32).to_le_bytes());
        std_ms.extend_from_slice(b"WAVEfmt ");
        std_ms.extend_from_slice(&(fmt_ms.len() as u32).to_le_bytes());
        std_ms.extend_from_slice(&fmt_ms);
        std_ms.extend_from_slice(b"data");
        std_ms.extend_from_slice(&(std_blk.len() as u32).to_le_bytes());
        std_ms.extend_from_slice(&std_blk);
        let std_wav = to_wav(&IrSound::new("HostileStdMs", "SoundWave", std_ms)).unwrap();
        assert_eq!(parse_wav(&std_wav).unwrap().format_tag, 1);
    }
}

#[test]
fn editor_bulk_data_offset_i64_max_returns_invalid_data_without_panic() {
    for bad_offset in [i64::MAX, i64::MAX - 10] {
        let names = ["None"];
        let mut w = BinaryWriter::new();
        w.write_u8(0x00); // EClassSerializationControlExtension
        write_fname(&mut w, 0); // None
        w.write_i32(0); // ObjectGuid absent
        w.write_u32(0); // !bCooked
                        // FEditorBulkData inline (flags = 0 -> reads OffsetInFile)
        w.write_u32(0);
        w.write_bytes(&[0x11u8; 16]); // BulkDataId
        w.write_bytes(&[0x22u8; 20]); // PayloadContentId
        w.write_i64(64); // PayloadSize
        w.write_i64(bad_offset); // Adversarial OffsetInFile
        w.write_bytes(&[0u8; 16]); // CompressedDataGuid
        let data = w.into_bytes();

        let (pkg, exp) = make_sound_pkg(
            &names,
            "AdversarialOffset",
            data.len(),
            522,
            1018,
            0,
            vec![CustomVersion {
                key: unrealizer_core::package::primitives::FGuid {
                    a: FUE5_MAIN_STREAM_GUID.0,
                    b: FUE5_MAIN_STREAM_GUID.1,
                    c: FUE5_MAIN_STREAM_GUID.2,
                    d: FUE5_MAIN_STREAM_GUID.3,
                },
                version: 121,
            }],
        );
        let err = read_sound_wave(&pkg, &exp, &data, None).unwrap_err();
        assert!(
            matches!(err, ParseError::InvalidData { .. }),
            "expected InvalidData on OffsetInFile={bad_offset}, got: {err:?}"
        );
    }
}

#[test]
fn streamed_ogg_missing_ubulk_returns_error_without_find_payload_fallback() {
    let names = ["None", "OGG"];
    let mut w = BinaryWriter::new();
    w.write_u8(0x00); // EClassSerializationControlExtension::NoExtension
    write_fname(&mut w, 0); // None
    w.write_i32(0); // ObjectGuid absent
    w.write_u32(1); // CookedFlag
    w.write_i32(0); // PlatformCuePoints = 0
    w.write_bytes(&[0u8; 16]); // CompressedDataGuid
    w.write_i32(2); // NumChunks = 2
    write_fname(&mut w, 1); // StreamedFormat = "OGG"

    // Chunk 0 inline (Flags = 0x05 = IsCooked | IsInlined): complete OggS BOS page (no EOS 0x04)
    let mut ogg_bos = Vec::new();
    ogg_bos.extend_from_slice(b"OggS");
    ogg_bos.push(0); // version
    ogg_bos.push(0x02); // BOS only (no EOS 0x04)
    ogg_bos.extend_from_slice(&0u64.to_le_bytes()); // granule
    ogg_bos.extend_from_slice(&1u32.to_le_bytes()); // serial
    ogg_bos.extend_from_slice(&0u32.to_le_bytes()); // sequence
    ogg_bos.extend_from_slice(&0u32.to_le_bytes()); // crc placeholder
    ogg_bos.push(1); // 1 segment
    ogg_bos.push(8); // body len = 8
    ogg_bos.extend_from_slice(b"\x01vorbis\x00");
    let crc = ogg_page_crc32(&ogg_bos);
    ogg_bos[22..26].copy_from_slice(&crc.to_le_bytes());

    w.write_u32(0x05);
    write_inline_bulk(&mut w, &ogg_bos);
    w.write_i32(ogg_bos.len() as i32);
    w.write_i32(ogg_bos.len() as i32);

    // Chunk 1 in missing .ubulk (Flags = 0x03 = IsCooked | HasSeekOffset, BULKDATA_PayloadInSeperateFile)
    w.write_u32(0x03);
    write_ubulk_ref(&mut w, 0, 1024);
    w.write_i32(1024);
    w.write_i32(1024);
    w.write_u32(0); // SeekOffsetInAudioFrames

    let data = w.into_bytes();
    let (pkg, exp) = make_sound_pkg(
        &names,
        "MissingUbulkOgg",
        data.len(),
        522,
        1018,
        0,
        Vec::new(),
    );

    let err = read_sound_wave(&pkg, &exp, &data, None).unwrap_err();
    assert!(
        matches!(err, ParseError::InvalidData { ref message, .. } if message.contains(".ubulk")),
        "read_sound_wave expected missing .ubulk InvalidData error, got: {err:?}"
    );
    let exp_err = read_sound_export(&pkg, 0, &data, None).unwrap_err();
    assert!(
        matches!(exp_err, ParseError::InvalidData { ref message, .. } if message.contains(".ubulk")),
        "read_sound_export must propagate missing .ubulk without find_payload fallback, got: {exp_err:?}"
    );
}

#[test]
fn non_streamed_missing_ubulk_with_trailing_bytes_returns_ubulk_error() {
    let names = [
        "None",
        "LoadingBehavior",
        "EnumProperty",
        "ESoundWaveLoadingBehavior",
        "ByteProperty",
        "ESoundWaveLoadingBehavior::ForceInline",
        "OGG",
    ];
    let mut w = BinaryWriter::new();
    w.write_u8(0x00); // EClassSerializationControlExtension::NoExtension
    let mut enum_val = BinaryWriter::new();
    write_fname(&mut enum_val, 5); // ESoundWaveLoadingBehavior::ForceInline
    write_ue54_prop(&mut w, 1, 2, &[3, 4], &enum_val.into_bytes(), false);
    write_fname(&mut w, 0); // None
    w.write_i32(0); // ObjectGuid absent
    w.write_u32(1); // CookedFlag
    w.write_i32(0); // PlatformCuePoints = 0
    w.write_i32(1); // FormatCount = 1
    write_fname(&mut w, 6); // OGG
    write_ubulk_ref(&mut w, 0, 2048);
    w.write_bytes(&[0u8; 16]); // CompressedDataGuid
    w.write_bytes(&[0xFFu8; 20]); // >= 16 trailing bytes after CompressedDataGuid

    let data = w.into_bytes();
    let (pkg, exp) = make_sound_pkg(
        &names,
        "NonStreamMissingUbulkTrailing",
        data.len(),
        522,
        1018,
        0,
        Vec::new(),
    );

    let err = read_sound_wave(&pkg, &exp, &data, None).unwrap_err();
    assert!(
        matches!(err, ParseError::InvalidData { ref message, .. } if message.contains(".ubulk")),
        "read_sound_wave expected missing .ubulk InvalidData error, got: {err:?}"
    );
    let exp_err = read_sound_export(&pkg, 0, &data, None).unwrap_err();
    assert!(
        matches!(exp_err, ParseError::InvalidData { ref message, .. } if message.contains(".ubulk")),
        "read_sound_export expected missing .ubulk InvalidData error, got: {exp_err:?}"
    );
}

#[test]
fn generic_unsupported_falls_back_in_read_sound_export_and_retries_layouts_in_read_sound_wave() {
    // 1. In read_sound_wave, a non-Oodle ParseError::Unsupported on the first layout guess
    //    must NOT abort remaining (has_dummy, streaming) layout attempts.
    let wav_payload = write_pcm_wav(1, 22_050, 16, &[1, 0, 2, 0, 3, 0, 4, 0]);
    let mut bulk_id = [0u8; 16];
    bulk_id[4..8].copy_from_slice(&0x02u32.to_le_bytes()); // EBD_HAS_PAYLOAD_SIDECAR_FILE if misaligned by 8B
    let mut w = BinaryWriter::new();
    w.write_u8(0x00); // EClassSerializationControlExtension::NoExtension
    write_fname(&mut w, 0); // None (root props)
    w.write_i32(0); // ObjectGuid absent
    w.write_u32(0); // !bCooked
                    // Real FEditorBulkData (has_dummy = false), while FFrameworkObjectVersion=11 guesses default_dummy = true:
    w.write_u32(0); // flags = 0 (inline OffsetInFile)
    w.write_bytes(&bulk_id); // BulkDataId (bytes 4..8 = 0x02 triggers Unsupported on wrong has_dummy=true guess)
    w.write_bytes(&[0x33u8; 20]); // PayloadContentId
    w.write_i64(wav_payload.len() as i64); // PayloadSize
    let offset_pos = w.position() as usize;
    w.write_i64(0); // placeholder OffsetInFile
    w.write_bytes(&[0u8; 16]); // CompressedDataGuid
    let payload_off = w.position() as i64;
    // Uncompressed FCompressedBuffer (method 0)
    let mut cb = vec![0u8; 64];
    cb[0..4].copy_from_slice(&0xB775_6362u32.to_be_bytes());
    cb[8] = 0; // method = None
    cb[16..24].copy_from_slice(&(wav_payload.len() as u64).to_be_bytes());
    cb[24..32].copy_from_slice(&((64 + wav_payload.len()) as u64).to_be_bytes());
    cb.extend_from_slice(&wav_payload);
    w.write_bytes(&cb);
    let mut data_retry = w.into_bytes();
    data_retry[offset_pos..offset_pos + 8].copy_from_slice(&payload_off.to_le_bytes());

    let cvs = vec![
        CustomVersion {
            key: unrealizer_core::package::primitives::FGuid {
                a: 0xCFFC_743F,
                b: 0x43B0_4480,
                c: 0x9391_14DF,
                d: 0x171D_2073,
            },
            version: 11, // < REMOVE_COMPRESSION_NAME (12) -> default_dummy = true
        },
        CustomVersion {
            key: unrealizer_core::package::primitives::FGuid {
                a: FUE5_MAIN_STREAM_GUID.0,
                b: FUE5_MAIN_STREAM_GUID.1,
                c: FUE5_MAIN_STREAM_GUID.2,
                d: FUE5_MAIN_STREAM_GUID.3,
            },
            version: 121, // use_editor_bulk = true
        },
    ];
    let (pkg_retry, exp_retry) = make_sound_pkg(
        &["None"],
        "RetryUnsupported",
        data_retry.len(),
        522,
        1012,
        0,
        cvs,
    );
    let recovered_retry = read_sound_wave(&pkg_retry, &exp_retry, &data_retry, None).unwrap();
    assert_eq!(recovered_retry.format, AudioFormat::Wav);
    assert_eq!(recovered_retry.data, wav_payload);

    // 2. In read_sound_export, when read_sound_wave genuinely fails with a non-Oodle
    //    ParseError::Unsupported (e.g. unversioned properties without --usmap),
    //    signature scanning (find_payload) still recovers an embedded RIFF/OggS payload.
    let mut data_fb = vec![0u8; 16];
    data_fb.extend_from_slice(&wav_payload);
    let (pkg_fb, exp_fb) = make_sound_pkg(
        &["None"],
        "PropsFallbackWav",
        data_fb.len(),
        522,
        1012,
        0x2000, // PKG_UNVERSIONED_PROPERTIES -> ParseError::Unsupported("--usmap")
        Vec::new(),
    );
    let wave_err = read_sound_wave(&pkg_fb, &exp_fb, &data_fb, None).unwrap_err();
    assert!(
        matches!(wave_err, ParseError::Unsupported(ref m) if m.contains("--usmap")),
        "expected Unsupported(--usmap), got: {wave_err:?}"
    );
    let sound_fb = read_sound_export(&pkg_fb, 0, &data_fb, None).unwrap();
    assert_eq!(sound_fb.format, AudioFormat::Wav);
    assert_eq!(sound_fb.data, wav_payload);
}
