// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
#![allow(clippy::excessive_precision)]

type GoldenFrame = (usize, &'static [[f32; 3]], &'static [[f32; 4]]);

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use unrealizer_core::archive::LoadedPackage;
use unrealizer_core::assets::ue45::acl::{
    decode_acl_tracks, decode_acl_tracks_with_db, parse_acl_database, parse_acl_database_with_bulk,
    read_acl_database_export, AclDatabase,
};
use unrealizer_core::assets::ue45::anim::{
    read_anim_sequence, read_anim_sequence_with_db, read_anim_sequence_with_db_cache,
};
use unrealizer_core::binary::BinaryWriter;
use unrealizer_core::convert::character::{
    load_ue45_content_animations, open_relative_content_package, UE45_AUTO_ANIMATIONS,
};
use unrealizer_core::error::ParseError;
use unrealizer_core::export::gltf;
use unrealizer_core::ir::closure::{CharacterClosure, CharacterSource};
use unrealizer_core::ir::{IrBone, IrCharacter, IrInfluence, IrSkeletalMesh, IrSkeleton, IrVertex};
use unrealizer_core::package::fixtures::{write_ue4_5_summary, Ue45Summary};
use unrealizer_core::package::primitives::write_fstring_fixed;

const ACL_TAG: u32 = 0xAC11_AC11;
const ACL_DB_TAG: u32 = 0xAC11_DB01;
const PKG_FILTER_EDITOR_ONLY: u32 = 0x8000_0000;

struct TempDirGuard(PathBuf);
impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn fnv1a_32(bytes: &[u8]) -> u32 {
    let mut hash = 2166136261u32;
    for &b in bytes {
        hash ^= b as u32;
        hash = hash.wrapping_mul(16777619);
    }
    hash
}

struct BitWriterBe {
    bytes: Vec<u8>,
    bit_pos: usize,
}

impl BitWriterBe {
    fn new() -> Self {
        Self {
            bytes: Vec::new(),
            bit_pos: 0,
        }
    }

    fn push_bits(&mut self, val: u64, num_bits: usize) {
        for k in (0..num_bits).rev() {
            let b = ((val >> k) & 1) as u8;
            let byte_idx = self.bit_pos >> 3;
            if byte_idx >= self.bytes.len() {
                self.bytes.push(0);
            }
            let bit_in_byte = 7 - (self.bit_pos & 7);
            self.bytes[byte_idx] |= b << bit_in_byte;
            self.bit_pos += 1;
        }
    }

    fn push_f32(&mut self, v: f32) {
        self.push_bits(v.to_bits() as u64, 32);
    }

    fn finish(self) -> Vec<u8> {
        self.bytes
    }
}

fn encode_subtrack_words(types: &[u8]) -> Vec<u32> {
    let words = types.len().div_ceil(16);
    let mut out = vec![0u32; words];
    for (i, &ty) in types.iter().enumerate() {
        let shift = (15 - (i % 16)) * 2;
        out[i / 16] |= ((ty as u32) & 0x3) << shift;
    }
    out
}

struct SynthSeg {
    pose_bits: u32,
    sample_indices: u32,
    fmts: Vec<u8>,
    ranges: Vec<u8>,
    anim: Vec<u8>,
}

#[allow(clippy::too_many_arguments)]
fn build_acl_clip(
    version: u16,
    rot_fmt: u8,
    trans_fmt: u8,
    num_tracks: u32,
    num_samples: u32,
    sample_rate: f32,
    has_database: bool,
    has_stripped: bool,
    pad_rot_fmts: bool,
    db_clip_header_offset: u32,
    rot_types: &[u8],
    trans_types: &[u8],
    clip_ranges: &[u8],
    seg_starts: &[u32],
    segments: &[SynthSeg],
) -> Vec<u8> {
    let misc = ((trans_fmt as u32 & 1) << 3)
        | ((rot_fmt as u32 & 0xF) << 4)
        | ((has_database as u32) << 8)
        | ((has_stripped as u32) << 10);
    let is_stripped = has_database || has_stripped;
    let num_anim_rot = rot_types.iter().filter(|&&t| t == 2).count() as u32;
    let num_anim_trans = trans_types.iter().filter(|&&t| t == 2).count() as u32;
    let var_rot = if rot_fmt == 3 { num_anim_rot } else { 0 };
    let var_trans = if trans_fmt == 1 { num_anim_trans } else { 0 };
    let rot_slots = if pad_rot_fmts {
        (var_rot as usize + 3) & !3
    } else {
        var_rot as usize
    };
    let num_var = rot_slots as u32 + var_trans;
    let num_segments = segments.len() as u32;
    let hdr_stride = if is_stripped { 20 } else { 16 };

    let mut body = Vec::new();
    if num_segments > 1 {
        for &s in seg_starts {
            body.extend_from_slice(&s.to_le_bytes());
        }
    }
    let db_hdr_rel = if has_database {
        let rel = 52 + body.len();
        body.extend_from_slice(&db_clip_header_offset.to_le_bytes());
        rel as u32
    } else {
        0
    };
    let seg_hdrs_rel = 52 + body.len();
    let seg_hdrs_pos = body.len();
    body.resize(seg_hdrs_pos + (num_segments as usize) * hdr_stride, 0);

    let sub_types_rel = 52 + body.len();
    for w in encode_subtrack_words(rot_types) {
        body.extend_from_slice(&w.to_le_bytes());
    }
    for w in encode_subtrack_words(trans_types) {
        body.extend_from_slice(&w.to_le_bytes());
    }
    let const_rel = 52 + body.len();
    let clip_rel = 52 + body.len();
    body.extend_from_slice(clip_ranges);
    while body.len() % 4 != 0 {
        body.push(0);
    }

    for (i, seg) in segments.iter().enumerate() {
        let seg_data_rel = (52 + body.len()) as u32;
        let hdr_off = seg_hdrs_pos + i * hdr_stride;
        body[hdr_off..hdr_off + 4].copy_from_slice(&seg.pose_bits.to_le_bytes());
        body[hdr_off + 12..hdr_off + 16].copy_from_slice(&seg_data_rel.to_le_bytes());
        if is_stripped {
            body[hdr_off + 16..hdr_off + 20].copy_from_slice(&seg.sample_indices.to_le_bytes());
        }

        body.extend_from_slice(&seg.fmts);
        while (52 + body.len()) % 2 != 0 {
            body.push(0);
        }
        body.extend_from_slice(&seg.ranges);
        while (52 + body.len()) % 4 != 0 {
            body.push(0);
        }
        body.extend_from_slice(&seg.anim);
    }

    let mut payload = Vec::new();
    payload.extend_from_slice(&ACL_TAG.to_le_bytes());
    payload.extend_from_slice(&version.to_le_bytes());
    payload.push(0);
    payload.push(12); // qvvf
    payload.extend_from_slice(&num_tracks.to_le_bytes());
    payload.extend_from_slice(&num_samples.to_le_bytes());
    payload.extend_from_slice(&sample_rate.to_le_bytes());
    payload.extend_from_slice(&misc.to_le_bytes());
    for v in [
        num_segments,
        num_var,
        num_anim_rot,
        num_anim_trans,
        0u32,
        0u32,
        0u32,
        0u32,
        db_hdr_rel,
        seg_hdrs_rel as u32,
        sub_types_rel as u32,
        const_rel as u32,
        clip_rel as u32,
    ] {
        payload.extend_from_slice(&v.to_le_bytes());
    }
    payload.extend_from_slice(&body);

    let total_size = (8 + payload.len()) as u32;
    let hash = fnv1a_32(&payload);
    let mut out = Vec::with_capacity(8 + payload.len());
    out.extend_from_slice(&total_size.to_le_bytes());
    out.extend_from_slice(&hash.to_le_bytes());
    out.extend_from_slice(&payload);
    out
}

struct ChunkSeg {
    clip_hash: u32,
    sample_indices: u32,
    clip_header_offset: u32,
    segment_header_offset: u32,
    sample_bytes: Vec<u8>,
}

fn build_tier_bulk(chunks: &[Vec<ChunkSeg>]) -> (Vec<(u32, u32)>, Vec<u8>) {
    let mut descs = Vec::with_capacity(chunks.len());
    let mut bulk = Vec::new();
    for (chunk_idx, segs) in chunks.iter().enumerate() {
        let chunk_off = bulk.len() as u32;
        let hdr_pos = bulk.len();
        bulk.extend_from_slice(&(chunk_idx as u32).to_le_bytes());
        bulk.extend_from_slice(&0u32.to_le_bytes());
        bulk.extend_from_slice(&(segs.len() as u32).to_le_bytes());
        let seg_hdrs_pos = bulk.len();
        bulk.resize(seg_hdrs_pos + segs.len() * 20, 0);
        for (s_i, seg) in segs.iter().enumerate() {
            let samples_off = bulk.len() as u32;
            bulk.extend_from_slice(&seg.sample_bytes);
            let sh = seg_hdrs_pos + s_i * 20;
            bulk[sh..sh + 4].copy_from_slice(&seg.clip_hash.to_le_bytes());
            bulk[sh + 4..sh + 8].copy_from_slice(&seg.sample_indices.to_le_bytes());
            bulk[sh + 8..sh + 12].copy_from_slice(&samples_off.to_le_bytes());
            bulk[sh + 12..sh + 16].copy_from_slice(&seg.clip_header_offset.to_le_bytes());
            bulk[sh + 16..sh + 20].copy_from_slice(&seg.segment_header_offset.to_le_bytes());
        }
        bulk.extend_from_slice(&[0u8; 15]);
        let chunk_size = (bulk.len() - hdr_pos) as u32;
        bulk[hdr_pos + 4..hdr_pos + 8].copy_from_slice(&chunk_size.to_le_bytes());
        descs.push((chunk_size, chunk_off));
    }
    (descs, bulk)
}

fn build_acl_db_buf(
    inline: bool,
    clips: &[(u32, u32)],
    medium_chunks: &[Vec<ChunkSeg>],
    low_chunks: &[Vec<ChunkSeg>],
) -> (Vec<u8>, Vec<u8>) {
    let (m_descs, m_bulk) = build_tier_bulk(medium_chunks);
    let (l_descs, l_bulk) = build_tier_bulk(low_chunks);

    let mut db_body = vec![0u8; 56];
    for &(sz, off) in &m_descs {
        db_body.extend_from_slice(&sz.to_le_bytes());
        db_body.extend_from_slice(&off.to_le_bytes());
    }
    for &(sz, off) in &l_descs {
        db_body.extend_from_slice(&sz.to_le_bytes());
        db_body.extend_from_slice(&off.to_le_bytes());
    }
    let clip_meta_off = db_body.len() as u32;
    for &(h, cho) in clips {
        db_body.extend_from_slice(&h.to_le_bytes());
        db_body.extend_from_slice(&cho.to_le_bytes());
    }
    let mut bulk_off = [u32::MAX, u32::MAX];
    let mut ext_bulk = Vec::new();
    if inline {
        if !m_bulk.is_empty() {
            bulk_off[0] = db_body.len() as u32;
            db_body.extend_from_slice(&m_bulk);
        }
        if !l_bulk.is_empty() {
            bulk_off[1] = db_body.len() as u32;
            db_body.extend_from_slice(&l_bulk);
        }
    } else {
        ext_bulk.extend_from_slice(&m_bulk);
        ext_bulk.extend_from_slice(&l_bulk);
    }

    let num_segs = medium_chunks
        .iter()
        .chain(low_chunks.iter())
        .map(Vec::len)
        .sum::<usize>() as u32;
    db_body[0..4].copy_from_slice(&ACL_DB_TAG.to_le_bytes());
    db_body[4..6].copy_from_slice(&10u16.to_le_bytes());
    db_body[6..8].copy_from_slice(&(inline as u16).to_le_bytes());
    db_body[8..12].copy_from_slice(&(m_descs.len() as u32).to_le_bytes());
    db_body[12..16].copy_from_slice(&(l_descs.len() as u32).to_le_bytes());
    db_body[16..20].copy_from_slice(&4096u32.to_le_bytes());
    db_body[20..24].copy_from_slice(&(clips.len() as u32).to_le_bytes());
    db_body[24..28].copy_from_slice(&num_segs.to_le_bytes());
    db_body[28..32].copy_from_slice(&clip_meta_off.to_le_bytes());
    db_body[32..36].copy_from_slice(&(m_bulk.len() as u32).to_le_bytes());
    db_body[36..40].copy_from_slice(&(l_bulk.len() as u32).to_le_bytes());
    db_body[40..44].copy_from_slice(&bulk_off[0].to_le_bytes());
    db_body[44..48].copy_from_slice(&bulk_off[1].to_le_bytes());
    db_body[48..52].copy_from_slice(&fnv1a_32(&m_bulk).to_le_bytes());
    db_body[52..56].copy_from_slice(&fnv1a_32(&l_bulk).to_le_bytes());

    let total_size = (8 + db_body.len()) as u32;
    let db_hash = fnv1a_32(&db_body);
    let mut out = Vec::with_capacity(8 + db_body.len());
    out.extend_from_slice(&total_size.to_le_bytes());
    out.extend_from_slice(&db_hash.to_le_bytes());
    out.extend_from_slice(&db_body);
    (out, ext_bulk)
}

#[derive(Clone)]
struct PkgImport {
    class_package: usize,
    class_name: usize,
    outer: i32,
    object_name: usize,
}

#[derive(Clone)]
struct PkgExport {
    class_index: i32,
    outer: i32,
    object_name: usize,
    payload: Vec<u8>,
}

/// Builds a complete UE5 `.uasset` binary (readable via `Package::parse` / `LoadedPackage::open`).
fn build_ue5_uasset(
    ue5: i32,
    package_flags: u32,
    names: &[&str],
    imports: &[PkgImport],
    exports: &[PkgExport],
) -> Vec<u8> {
    let ue4 = 522;
    let editor = package_flags & PKG_FILTER_EDITOR_ONLY == 0;
    let mut s = Ue45Summary {
        legacy_file_version: -8,
        file_version_ue4: ue4,
        file_version_ue5: ue5,
        package_flags,
        name_count: names.len() as i32,
        export_count: exports.len() as i32,
        import_count: imports.len() as i32,
        ..Default::default()
    };

    let mut w = BinaryWriter::new();
    write_ue4_5_summary(&mut w, &s);

    s.name_offset = w.position() as i32;
    for &name in names {
        write_fstring_fixed(&mut w, name);
        w.write_u16(0);
        w.write_u16(0);
    }

    s.import_offset = w.position() as i32;
    for imp in imports {
        w.write_i32(imp.class_package as i32);
        w.write_i32(0);
        w.write_i32(imp.class_name as i32);
        w.write_i32(0);
        w.write_i32(imp.outer);
        w.write_i32(imp.object_name as i32);
        w.write_i32(0);
        if editor {
            w.write_i32(0); // PackageName
            w.write_i32(0);
        }
        w.write_i32(0); // bImportOptional
    }

    s.export_offset = w.position() as i32;
    let export_table_pos = w.position();
    // Placeholder export table (measure size with dummy entries first)
    let mut serial_offset_fields = Vec::with_capacity(exports.len());
    for exp in exports {
        w.write_i32(exp.class_index);
        w.write_i32(0); // super
        w.write_i32(0); // template
        w.write_i32(exp.outer);
        w.write_i32(exp.object_name as i32);
        w.write_i32(0);
        w.write_u32(0); // object flags
        w.write_i64(exp.payload.len() as i64);
        serial_offset_fields.push(w.position());
        w.write_i64(0); // serial_offset placeholder
        w.write_bytes(&[0; 12]); // bForcedExport, bNotForClient, bNotForServer
        w.write_i32(0); // bIsInheritedInstance
        w.write_u32(0); // PackageFlags
        w.write_i32(0); // bNotAlwaysLoadedForEditorGame
        w.write_i32(1); // bIsAsset
        w.write_i32(0); // bGeneratePublicHash
        w.write_bytes(&[0; 20]); // FirstExportDependency + 4 counts
        w.write_i64(0); // ScriptSerializationStartOffset
        w.write_i64(0); // ScriptSerializationEndOffset
    }
    let _ = export_table_pos;
    s.depends_offset = w.position() as i32;
    s.total_header_size = s.depends_offset;

    for (i, exp) in exports.iter().enumerate() {
        let off = w.position() as i64;
        w.patch_bytes(serial_offset_fields[i], &off.to_le_bytes());
        w.write_bytes(&exp.payload);
    }

    let mut summary = BinaryWriter::new();
    write_ue4_5_summary(&mut summary, &s);
    w.patch_bytes(0, &summary.into_bytes());
    w.into_bytes()
}

fn write_fname(w: &mut BinaryWriter, idx: usize) {
    w.write_i32(idx as i32);
    w.write_i32(0);
}

fn write_ue54_scalar(w: &mut BinaryWriter, name_idx: usize, type_idx: usize, payload: &[u8]) {
    write_fname(w, name_idx);
    write_fname(w, type_idx);
    w.write_i32(0);
    w.write_i32(payload.len() as i32);
    w.write_u8(0);
    w.write_bytes(payload);
}

fn write_ue54_array(
    w: &mut BinaryWriter,
    name_idx: usize,
    arr_idx: usize,
    elem_idx: usize,
    payload: &[u8],
) {
    write_fname(w, name_idx);
    write_fname(w, arr_idx);
    w.write_i32(1);
    write_fname(w, elem_idx);
    w.write_i32(0);
    w.write_i32(payload.len() as i32);
    w.write_u8(0);
    w.write_bytes(payload);
}

fn write_fstring(w: &mut BinaryWriter, s: &str) {
    write_fstring_fixed(w, s);
}

fn name_idx(names: &[&str], target: &str) -> usize {
    names.iter().position(|&n| n == target).unwrap()
}

#[test]
fn acl_stripped_keyframes_single_and_multi_segment_with_nlerp_and_sentinel() {
    // 2 segments: [0..4) and [4..7), seg_starts = [0, 4, 0xFFFF_FFFF].
    // Segment 0: frames 0 & 3 stored (0x9000_0000); frames 1 & 2 stripped.
    //   Frame 0: rot = (0,0,0,1), trans = [0, 0, 0]
    //   Frame 3: rot = (0,0,-sin(45),-cos(45)) (flipped hemisphere!), trans = [30, 60, 90]
    // Segment 1: frames 0 & 2 stored (0xA000_0000); frame 1 stripped.
    //   Frame 4 (local 0): rot = (0,0,0,1), trans = [30, 60, 90]
    //   Frame 6 (local 2): rot = (0,0,0,1), trans = [50, 80, 110]
    let mut bw0 = BitWriterBe::new();
    for f in [0.0f32, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0] {
        bw0.push_f32(f);
    }
    let s45 = std::f32::consts::FRAC_1_SQRT_2;
    for f in [0.0f32, 0.0, -s45, -s45, 30.0, 60.0, 90.0] {
        bw0.push_f32(f);
    }

    let mut bw1 = BitWriterBe::new();
    for f in [0.0f32, 0.0, 0.0, 1.0, 30.0, 60.0, 90.0] {
        bw1.push_f32(f);
    }
    for f in [0.0f32, 0.0, 0.0, 1.0, 50.0, 80.0, 110.0] {
        bw1.push_f32(f);
    }

    let clip = build_acl_clip(
        10,
        0,
        0,
        1,
        7,
        30.0,
        false,
        true,
        false,
        0,
        &[2],
        &[2],
        &[],
        &[0, 4, u32::MAX],
        &[
            SynthSeg {
                pose_bits: 7 * 32,
                sample_indices: 0x9000_0000,
                fmts: vec![],
                ranges: vec![],
                anim: bw0.finish(),
            },
            SynthSeg {
                pose_bits: 7 * 32,
                sample_indices: 0xA000_0000,
                fmts: vec![],
                ranges: vec![],
                anim: bw1.finish(),
            },
        ],
    );

    let decoded = decode_acl_tracks(&clip, &[0], 1).unwrap();
    assert_eq!(decoded.num_frames, 7);
    let tr = &decoded.tracks[0];
    assert!((tr.translations[1][0] - 10.0).abs() < 1e-4);
    assert!((tr.translations[2][0] - 20.0).abs() < 1e-4);
    assert!((tr.translations[5][0] - 40.0).abs() < 1e-4);

    // Check hemisphere-corrected NLERP at frame 1 (alpha = 1/3) and frame 2 (alpha = 2/3)
    let expect_q1 = {
        let a = 1.0f32 / 3.0;
        let z = a * s45;
        let w = (1.0 - a) * 1.0 + a * s45;
        let n = (z * z + w * w).sqrt();
        [0.0, 0.0, z / n, w / n]
    };
    assert!((tr.rotations[1][2] - expect_q1[2]).abs() < 1e-4);
    assert!((tr.rotations[1][3] - expect_q1[3]).abs() < 1e-4);
}

#[test]
fn acl_database_split_medium_only_low_only_and_tier_merge() {
    // 5 frames: tier 0 stores frames 0 & 4 ([0,0,0] and [40,0,0])
    //   medium stores frame 2 ([200,0,0])
    //   low stores frame 1 ([100,0,0])
    let mut bw0 = BitWriterBe::new();
    for f in [0.0f32, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0] {
        bw0.push_f32(f);
    }
    for f in [0.0f32, 0.0, 0.0, 1.0, 40.0, 0.0, 0.0] {
        bw0.push_f32(f);
    }

    let clip = build_acl_clip(
        10,
        0,
        0,
        1,
        5,
        30.0,
        true,
        false,
        false,
        0,
        &[2],
        &[2],
        &[],
        &[0, 5],
        &[SynthSeg {
            pose_bits: 7 * 32,
            sample_indices: 0x8800_0000,
            fmts: vec![],
            ranges: vec![],
            anim: bw0.finish(),
        }],
    );
    let clip_hash = u32::from_le_bytes(clip[4..8].try_into().unwrap());

    let make_sample = |x: f32| {
        let mut b = BitWriterBe::new();
        for f in [0.0f32, 0.0, 0.0, 1.0, x, 0.0, 0.0] {
            b.push_f32(f);
        }
        b.finish()
    };

    // Case 1: Low-only (UE default MediumImportanceProportion = 0.0 => bulk_data_size[0] == 0!)
    let low_only_seg = ChunkSeg {
        clip_hash,
        sample_indices: 0x4000_0000, // frame 1
        clip_header_offset: 0,
        segment_header_offset: 8,
        sample_bytes: make_sample(100.0),
    };
    let (db_low_only_hdr, db_low_only_bulk) =
        build_acl_db_buf(false, &[(clip_hash, 0)], &[], &[vec![low_only_seg]]);
    let db_low_only =
        parse_acl_database_with_bulk(&db_low_only_hdr, Some(&db_low_only_bulk)).unwrap();
    assert!(!db_low_only.has_medium_bulk());
    assert!(db_low_only.has_low_bulk());
    let dec_low = decode_acl_tracks_with_db(&clip, &[0], 1, Some(&db_low_only)).unwrap();
    let tx_low: Vec<f32> = dec_low.tracks[0]
        .translations
        .iter()
        .map(|v| v[0])
        .collect();
    // Frames 0, 1 stored ([0, 100]), frame 4 stored ([40]); frames 2,3 interpolated between 100 and 40 -> 80, 60
    assert_eq!(tx_low, vec![0.0, 100.0, 80.0, 60.0, 40.0]);

    // Case 2: Medium + Low disjoint merge (inline DB)
    let med_seg = ChunkSeg {
        clip_hash,
        sample_indices: 0x2000_0000, // frame 2
        clip_header_offset: 0,
        segment_header_offset: 8,
        sample_bytes: make_sample(200.0),
    };
    let low_seg = ChunkSeg {
        clip_hash,
        sample_indices: 0x4000_0000, // frame 1
        clip_header_offset: 0,
        segment_header_offset: 8,
        sample_bytes: make_sample(100.0),
    };
    let (db_both_bytes, _) =
        build_acl_db_buf(true, &[(clip_hash, 0)], &[vec![med_seg]], &[vec![low_seg]]);
    let db_both = parse_acl_database(&db_both_bytes).unwrap();
    let dec_both = decode_acl_tracks_with_db(&clip, &[0], 1, Some(&db_both)).unwrap();
    let tx_both: Vec<f32> = dec_both.tracks[0]
        .translations
        .iter()
        .map(|v| v[0])
        .collect();
    assert_eq!(tx_both, vec![0.0, 100.0, 200.0, 120.0, 40.0]);

    // Case 3: Missing DB must error with Unsupported mentioning AnimationDatabase
    let err = decode_acl_tracks(&clip, &[0], 1).unwrap_err();
    assert!(
        matches!(err, ParseError::Unsupported(ref m) if m.contains("AnimationDatabase")),
        "unexpected error: {err:?}"
    );
}

#[test]
fn acl_database_and_stripped_rejects_corrupt_and_oom() {
    // Bad database tag
    assert!(parse_acl_database(&[0u8; 72]).is_err());

    // Unsupported database version 99
    let (mut bad_ver, _) = build_acl_db_buf(true, &[], &[], &[]);
    bad_ver[8 + 4..8 + 6].copy_from_slice(&99u16.to_le_bytes());
    assert!(matches!(
        parse_acl_database(&bad_ver),
        Err(ParseError::Unsupported(_))
    ));

    // Huge bulk_data_size -> InvalidData without OOM
    let (mut bad_bulk, _) = build_acl_db_buf(false, &[], &[], &[]);
    bad_bulk[8 + 32..8 + 36].copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(matches!(
        parse_acl_database(&bad_bulk),
        Err(ParseError::InvalidData { .. })
    ));

    // Stripped clip missing endpoint bit -> InvalidData
    let bad_stripped = build_acl_clip(
        10,
        0,
        0,
        1,
        4,
        30.0,
        false,
        true,
        false,
        0,
        &[2],
        &[2],
        &[],
        &[0, 4],
        &[SynthSeg {
            pose_bits: 7 * 32,
            sample_indices: 0x8000_0000, // only frame 0, missing frame 3!
            fmts: vec![],
            ranges: vec![],
            anim: vec![0u8; 28],
        }],
    );
    assert!(matches!(
        decode_acl_tracks(&bad_stripped, &[0], 1),
        Err(ParseError::InvalidData { .. })
    ));
}

#[test]
fn ue5_uasset_ubulk_acl_database_cooked_0byte_and_content_animations_to_gltf() {
    let dir = std::env::temp_dir().join(format!(
        "unrealizer-acl-r12-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let anims_dir = dir.join("Content/Anims");
    std::fs::create_dir_all(&anims_dir).unwrap();
    let _guard = TempDirGuard(dir.clone());

    // Build a 3-frame ACL database clip:
    //   tier 0 stores frames 0 ([0,0,0]) and 2 ([20,0,0])
    //   tier 1 medium (.ubulk) stores frame 1 ([55,0,0])
    let mut bw0 = BitWriterBe::new();
    for f in [0.0f32, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0] {
        bw0.push_f32(f);
    }
    for f in [0.0f32, 0.0, 0.0, 1.0, 20.0, 0.0, 0.0] {
        bw0.push_f32(f);
    }
    let clip = build_acl_clip(
        10,
        0,
        0,
        1,
        3,
        30.0,
        true,
        false,
        false,
        0,
        &[2],
        &[2],
        &[],
        &[0, 3],
        &[SynthSeg {
            pose_bits: 7 * 32,
            sample_indices: 0xA000_0000,
            fmts: vec![],
            ranges: vec![],
            anim: bw0.finish(),
        }],
    );
    let clip_hash = u32::from_le_bytes(clip[4..8].try_into().unwrap());
    let seq_name_hash = 0xCAFE_BABEu32;

    let mut t1_bw = BitWriterBe::new();
    for f in [0.0f32, 0.0, 0.0, 1.0, 55.0, 0.0, 0.0] {
        t1_bw.push_f32(f);
    }
    let med_seg = ChunkSeg {
        clip_hash,
        sample_indices: 0x4000_0000,
        clip_header_offset: 0,
        segment_header_offset: 8,
        sample_bytes: t1_bw.finish(),
    };
    let (split_db, ubulk_bytes) = build_acl_db_buf(false, &[(clip_hash, 0)], &[vec![med_seg]], &[]);

    let mut cooked_bytes = split_db;
    while cooked_bytes.len() % 16 != 0 {
        cooked_bytes.push(0);
    }
    let clip_off = cooked_bytes.len() as u64;
    cooked_bytes.extend_from_slice(&clip);
    let mapping = ((seq_name_hash as u64) << 32) | clip_off;

    // 1. Write HeroAclDb.uasset + HeroAclDb.ubulk (UE5.5 cooked)
    let db_names = [
        "None",
        "CoreUObject",
        "Package",
        "Class",
        "/Script/ACLPlugin",
        "AnimationCompressionLibraryDatabase",
        "HeroAclDb",
        "CookedCompressedBytes",
        "ArrayProperty",
        "ByteProperty",
        "CookedAnimSequenceMappings",
        "UInt64Property",
    ];
    let mut db_payload = BinaryWriter::new();
    db_payload.write_u8(0x00); // EClassSerializationControlExtension
    let mut ccb_arr = BinaryWriter::new();
    ccb_arr.write_i32(cooked_bytes.len() as i32);
    ccb_arr.write_bytes(&cooked_bytes);
    write_ue54_array(
        &mut db_payload,
        name_idx(&db_names, "CookedCompressedBytes"),
        name_idx(&db_names, "ArrayProperty"),
        name_idx(&db_names, "ByteProperty"),
        &ccb_arr.into_bytes(),
    );
    let mut map_arr = BinaryWriter::new();
    map_arr.write_i32(1);
    map_arr.write_u64(mapping);
    write_ue54_array(
        &mut db_payload,
        name_idx(&db_names, "CookedAnimSequenceMappings"),
        name_idx(&db_names, "ArrayProperty"),
        name_idx(&db_names, "UInt64Property"),
        &map_arr.into_bytes(),
    );
    write_fname(&mut db_payload, name_idx(&db_names, "None"));
    db_payload.write_i32(0); // ObjectGuid
    db_payload.write_i32(1); // bCooked = true
    db_payload.write_u32(1 << 8); // IN_SEPARATE_FILE (.ubulk)
    db_payload.write_i32(ubulk_bytes.len() as i32);
    db_payload.write_u32(ubulk_bytes.len() as u32);
    db_payload.write_i64(0);
    let db_uasset = build_ue5_uasset(
        1013,
        PKG_FILTER_EDITOR_ONLY,
        &db_names,
        &[
            PkgImport {
                class_package: 1,
                class_name: 2,
                outer: 0,
                object_name: 4,
            },
            PkgImport {
                class_package: 1,
                class_name: 3,
                outer: -1,
                object_name: 5,
            },
        ],
        &[PkgExport {
            class_index: -2,
            outer: 0,
            object_name: 6,
            payload: db_payload.into_bytes(),
        }],
    );
    std::fs::write(anims_dir.join("HeroAclDb.uasset"), &db_uasset).unwrap();
    std::fs::write(anims_dir.join("HeroAclDb.ubulk"), &ubulk_bytes).unwrap();

    // Verify read_acl_database_export directly via LoadedPackage::open
    let loaded_db = LoadedPackage::open(&anims_dir.join("HeroAclDb.uasset")).unwrap();
    let parsed_db = read_acl_database_export(
        &loaded_db.package,
        &loaded_db.package.exports[0],
        &loaded_db.data,
        loaded_db.bulk.as_deref(),
    )
    .unwrap();
    assert!(parsed_db.clip_for_sequence_hash(seq_name_hash).is_some());

    // 2. Write HeroBoneSettings.uasset (contains BoneCompressionSettings + Codec subobject -> /Game/Anims/HeroAclDb)
    let set_names = [
        "None",
        "CoreUObject",
        "Package",
        "Class",
        "/Script/Engine",
        "AnimBoneCompressionSettings",
        "/Script/ACLPlugin",
        "AnimBoneCompressionCodec_ACLDatabase",
        "/Game/Anims/HeroAclDb",
        "AnimationCompressionLibraryDatabase",
        "HeroBoneSettings",
        "ACLDbCodec",
        "Codecs",
        "ArrayProperty",
        "ObjectProperty",
        "DatabaseAsset",
        "HeroAclDb",
    ];
    let mut settings_payload = BinaryWriter::new();
    settings_payload.write_u8(0x00);
    let mut codecs_arr = BinaryWriter::new();
    codecs_arr.write_i32(1);
    codecs_arr.write_i32(2); // Export(1) -> 1-based = 2
    write_ue54_array(
        &mut settings_payload,
        name_idx(&set_names, "Codecs"),
        name_idx(&set_names, "ArrayProperty"),
        name_idx(&set_names, "ObjectProperty"),
        &codecs_arr.into_bytes(),
    );
    write_fname(&mut settings_payload, name_idx(&set_names, "None"));

    let mut codec_payload = BinaryWriter::new();
    codec_payload.write_u8(0x00);
    write_ue54_scalar(
        &mut codec_payload,
        name_idx(&set_names, "DatabaseAsset"),
        name_idx(&set_names, "ObjectProperty"),
        &(-4i32).to_le_bytes(), // Import(3) -> -4
    );
    write_fname(&mut codec_payload, name_idx(&set_names, "None"));

    let set_uasset = build_ue5_uasset(
        1013,
        PKG_FILTER_EDITOR_ONLY,
        &set_names,
        &[
            PkgImport {
                class_package: 1,
                class_name: 2,
                outer: 0,
                object_name: 4,
            },
            PkgImport {
                class_package: 1,
                class_name: 3,
                outer: -1,
                object_name: 5,
            },
            PkgImport {
                class_package: 1,
                class_name: 2,
                outer: 0,
                object_name: 6,
            },
            PkgImport {
                class_package: 1,
                class_name: 3,
                outer: -3,
                object_name: 7,
            },
            PkgImport {
                class_package: 1,
                class_name: 2,
                outer: 0,
                object_name: 8,
            },
            PkgImport {
                class_package: 6,
                class_name: 9,
                outer: -5,
                object_name: 16,
            }, // HeroAclDb
        ],
        &[
            PkgExport {
                class_index: -2,
                outer: 0,
                object_name: name_idx(&set_names, "HeroBoneSettings"),
                payload: settings_payload.into_bytes(),
            },
            PkgExport {
                class_index: -4,
                outer: 1,
                object_name: name_idx(&set_names, "ACLDbCodec"),
                payload: codec_payload.into_bytes(),
            },
        ],
    );
    // Note: Import(3) in codec_payload pointed to -4? Wait: imports above are 0..6:
    // -1: /Script/Engine, -2: AnimBoneCompressionSettings, -3: /Script/ACLPlugin, -4: AnimBoneCompressionCodec_ACLDatabase, -5: /Game/Anims/HeroAclDb, -6: HeroAclDb!
    // Let's patch DatabaseAsset object ref to -6!
    let _ = set_uasset;
    let mut codec_payload2 = BinaryWriter::new();
    codec_payload2.write_u8(0x00);
    write_ue54_scalar(
        &mut codec_payload2,
        name_idx(&set_names, "DatabaseAsset"),
        name_idx(&set_names, "ObjectProperty"),
        &(-6i32).to_le_bytes(),
    );
    write_fname(&mut codec_payload2, name_idx(&set_names, "None"));
    let mut settings_payload2 = BinaryWriter::new();
    settings_payload2.write_u8(0x00);
    let mut codecs_arr2 = BinaryWriter::new();
    codecs_arr2.write_i32(1);
    codecs_arr2.write_i32(2);
    write_ue54_array(
        &mut settings_payload2,
        name_idx(&set_names, "Codecs"),
        name_idx(&set_names, "ArrayProperty"),
        name_idx(&set_names, "ObjectProperty"),
        &codecs_arr2.into_bytes(),
    );
    write_fname(&mut settings_payload2, name_idx(&set_names, "None"));
    let set_uasset = build_ue5_uasset(
        1013,
        PKG_FILTER_EDITOR_ONLY,
        &set_names,
        &[
            PkgImport {
                class_package: 1,
                class_name: 2,
                outer: 0,
                object_name: 4,
            },
            PkgImport {
                class_package: 1,
                class_name: 3,
                outer: -1,
                object_name: 5,
            },
            PkgImport {
                class_package: 1,
                class_name: 2,
                outer: 0,
                object_name: 6,
            },
            PkgImport {
                class_package: 1,
                class_name: 3,
                outer: -3,
                object_name: 7,
            },
            PkgImport {
                class_package: 1,
                class_name: 2,
                outer: 0,
                object_name: 8,
            },
            PkgImport {
                class_package: 6,
                class_name: 9,
                outer: -5,
                object_name: 16,
            }, // HeroAclDb
        ],
        &[
            PkgExport {
                class_index: -2,
                outer: 0,
                object_name: name_idx(&set_names, "HeroBoneSettings"),
                payload: settings_payload2.into_bytes(),
            },
            PkgExport {
                class_index: -4,
                outer: 1,
                object_name: name_idx(&set_names, "ACLDbCodec"),
                payload: codec_payload2.into_bytes(),
            },
        ],
    );
    std::fs::write(anims_dir.join("HeroBoneSettings.uasset"), &set_uasset).unwrap();

    // 3. Write HeroWalk_ACL.uasset (UE5.5 cooked AnimSequence with 0-byte serializedByteStream)
    let anim_names = [
        "None",
        "CoreUObject",
        "Package",
        "Class",
        "/Script/Engine",
        "AnimSequence",
        "Skeleton",
        "/Game/Anims/HeroSkeleton",
        "AnimBoneCompressionSettings",
        "/Game/Anims/HeroBoneSettings",
        "HeroWalk_ACL",
        "SequenceLength",
        "FloatProperty",
        "NumFrames",
        "IntProperty",
        "ObjectProperty",
        "BoneCompressionSettings",
        "HeroBoneSettings",
    ];
    let mut anim_payload = BinaryWriter::new();
    anim_payload.write_u8(0x00);
    write_ue54_scalar(
        &mut anim_payload,
        name_idx(&anim_names, "SequenceLength"),
        name_idx(&anim_names, "FloatProperty"),
        &1.0f32.to_le_bytes(),
    );
    write_ue54_scalar(
        &mut anim_payload,
        name_idx(&anim_names, "NumFrames"),
        name_idx(&anim_names, "IntProperty"),
        &3i32.to_le_bytes(),
    );
    write_ue54_scalar(
        &mut anim_payload,
        name_idx(&anim_names, "Skeleton"),
        name_idx(&anim_names, "ObjectProperty"),
        &(-4i32).to_le_bytes(), // Import(3) -> HeroSkeleton
    );
    write_ue54_scalar(
        &mut anim_payload,
        name_idx(&anim_names, "BoneCompressionSettings"),
        name_idx(&anim_names, "ObjectProperty"),
        &(-6i32).to_le_bytes(), // Import(5) -> HeroBoneSettings
    );
    write_fname(&mut anim_payload, name_idx(&anim_names, "None"));
    anim_payload.write_i32(0); // ObjectGuid
    anim_payload.write_bytes(&[0u8; 16]); // SkeletonGuid
    anim_payload.write_bytes(&[1u8, 0u8]); // FStripDataFlags
    anim_payload.write_i32(1); // bSerializeCompressedData
    anim_payload.write_i32(32); // CompressedRawDataSize
    anim_payload.write_i32(1); // TrackToSkeletonMap count
    anim_payload.write_i32(0); // bone 0
    anim_payload.write_i32(0); // CurveNames count
    anim_payload.write_i32(0); // serializedByteStream len = 0 (cooked DB!)
    anim_payload.write_i32(0); // bUseBulkDataForLoad = false
    write_fstring(&mut anim_payload, "AnimBoneCompressionCodec_ACLDatabase");
    write_fstring(&mut anim_payload, "");
    anim_payload.write_i32(0); // curve bytes
    anim_payload.write_i32(3); // CompressedNumberOfFrames
    anim_payload.write_i32(0); // UE5.5 bCompressionFailed
    anim_payload.write_u32(seq_name_hash);
    anim_payload.write_i32(0); // bUseRawDataOnly

    let anim_uasset = build_ue5_uasset(
        1013,
        PKG_FILTER_EDITOR_ONLY,
        &anim_names,
        &[
            PkgImport {
                class_package: 1,
                class_name: 2,
                outer: 0,
                object_name: 4,
            },
            PkgImport {
                class_package: 1,
                class_name: 3,
                outer: -1,
                object_name: 5,
            },
            PkgImport {
                class_package: 1,
                class_name: 2,
                outer: 0,
                object_name: 7,
            },
            PkgImport {
                class_package: 4,
                class_name: 6,
                outer: -3,
                object_name: 7,
            },
            PkgImport {
                class_package: 1,
                class_name: 2,
                outer: 0,
                object_name: 9,
            },
            PkgImport {
                class_package: 4,
                class_name: 8,
                outer: -5,
                object_name: 17,
            }, // HeroBoneSettings
        ],
        &[PkgExport {
            class_index: -2,
            outer: 0,
            object_name: name_idx(&anim_names, "HeroWalk_ACL"),
            payload: anim_payload.into_bytes(),
        }],
    );
    std::fs::write(anims_dir.join("HeroWalk_ACL.uasset"), &anim_uasset).unwrap();

    // 4. Write minimal HeroMesh.uasset referencing /Game/Anims/HeroSkeleton so load_ue45_content_animations runs!
    let mesh_names = [
        "None",
        "CoreUObject",
        "Package",
        "Class",
        "/Script/Engine",
        "SkeletalMesh",
        "Skeleton",
        "/Game/Anims/HeroSkeleton",
        "HeroMesh",
        "ObjectProperty",
    ];
    let mut mesh_payload = BinaryWriter::new();
    mesh_payload.write_u8(0x00);
    write_ue54_scalar(
        &mut mesh_payload,
        name_idx(&mesh_names, "Skeleton"),
        name_idx(&mesh_names, "ObjectProperty"),
        &(-4i32).to_le_bytes(),
    );
    write_fname(&mut mesh_payload, name_idx(&mesh_names, "None"));
    let mesh_uasset = build_ue5_uasset(
        1013,
        PKG_FILTER_EDITOR_ONLY,
        &mesh_names,
        &[
            PkgImport {
                class_package: 1,
                class_name: 2,
                outer: 0,
                object_name: 4,
            },
            PkgImport {
                class_package: 1,
                class_name: 3,
                outer: -1,
                object_name: 5,
            },
            PkgImport {
                class_package: 1,
                class_name: 2,
                outer: 0,
                object_name: 7,
            },
            PkgImport {
                class_package: 4,
                class_name: 6,
                outer: -3,
                object_name: 7,
            },
        ],
        &[PkgExport {
            class_index: -2,
            outer: 0,
            object_name: name_idx(&mesh_names, "HeroMesh"),
            payload: mesh_payload.into_bytes(),
        }],
    );
    std::fs::write(anims_dir.join("HeroMesh.uasset"), &mesh_uasset).unwrap();

    let mut target_skel = IrSkeleton::new();
    target_skel.add_bone(IrBone::new("Root", -1));

    // Verify direct LoadedPackage + read_anim_sequence_with_db
    let content_root = dir.join("Content");
    let anim_lp = LoadedPackage::open(&anims_dir.join("HeroWalk_ACL.uasset")).unwrap();
    let seq = read_anim_sequence_with_db(
        &anim_lp.package,
        &anim_lp.package.exports[0],
        &anim_lp.data,
        &target_skel,
        None,
        |pkg_path| open_relative_content_package(Some(&content_root), pkg_path),
    )
    .unwrap();
    assert_eq!(seq.tracks.len(), 1);
    assert_eq!(
        seq.tracks[0].translations,
        vec![[0.0, 0.0, 0.0], [55.0, 0.0, 0.0], [20.0, 0.0, 0.0]]
    );

    // Verify load_ue45_content_animations discovers and decodes HeroWalk_ACL.uasset
    let mesh_lp = LoadedPackage::open(&anims_dir.join("HeroMesh.uasset")).unwrap();
    let (loaded_anims, total) = load_ue45_content_animations(
        &mesh_lp,
        Some("HeroMesh"),
        &content_root,
        &target_skel,
        None,
        UE45_AUTO_ANIMATIONS,
    );
    assert_eq!(total, 1);
    assert_eq!(loaded_anims.len(), 1);
    assert_eq!(loaded_anims[0].tracks[0].translations[1], [55.0, 0.0, 0.0]);

    // Verify glTF export produces valid animation samplers/channels
    let mut ir_mesh = IrSkeletalMesh::new("HeroMesh");
    ir_mesh.skeleton = target_skel.clone();
    ir_mesh.vertices = [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]]
        .into_iter()
        .map(|pos| {
            let mut v = IrVertex::new(pos, [0.0, 0.0]);
            v.influences.push(IrInfluence {
                bone: 0,
                weight: 1.0,
            });
            v
        })
        .collect();
    ir_mesh.indices = vec![0, 1, 2];
    let mut character = IrCharacter::new("HeroMesh");
    character.skeleton = target_skel;
    character.mesh = ir_mesh;
    character.animations = loaded_anims;
    let closure = CharacterClosure::new(
        CharacterSource::Ue45Package {
            path: anims_dir.join("HeroMesh.uasset").display().to_string(),
            package_name: "HeroMesh".into(),
            object_name: Some("HeroMesh".into()),
        },
        character,
    );
    let gltf_doc = gltf::export_closure(&closure, "HeroMesh.bin", "textures").unwrap();
    assert!(gltf_doc.json.contains("\"HeroWalk_ACL\""));
    assert!(gltf_doc.json.contains("\"animations\""));
}

#[test]
fn ue5_uasset_stripped_ue54_ext_and_uncooked_embedded_clip() {
    let dir = std::env::temp_dir().join(format!(
        "unrealizer-acl-r12-ue54-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let _guard = TempDirGuard(dir.clone());

    // 1. UE5.4 cooked stripped-keyframe AnimSequence with EClassSerializationControlExtension = 0x02 (+op byte)
    let mut bw = BitWriterBe::new();
    for f in [0.0f32, 0.0, 0.0, 1.0, 2.0, 4.0, 6.0] {
        bw.push_f32(f);
    }
    for f in [0.0f32, 0.0, 0.0, 1.0, 10.0, 20.0, 30.0] {
        bw.push_f32(f);
    }
    let stripped_clip = build_acl_clip(
        10,
        0,
        0,
        1,
        3,
        30.0,
        false,
        true,
        false,
        0,
        &[2],
        &[2],
        &[],
        &[0, 3],
        &[SynthSeg {
            pose_bits: 7 * 32,
            sample_indices: 0xA000_0000,
            fmts: vec![],
            ranges: vec![],
            anim: bw.finish(),
        }],
    );

    let names = [
        "None",
        "CoreUObject",
        "Package",
        "Class",
        "/Script/Engine",
        "AnimSequence",
        "StrippedAnim",
        "SequenceLength",
        "FloatProperty",
        "NumFrames",
        "IntProperty",
    ];
    let mut payload = BinaryWriter::new();
    payload.write_u8(0x02); // EClassSerializationControlExtension::OverridableSerializationInformation
    payload.write_u8(0x01); // EOverriddenPropertyOperation
    write_ue54_scalar(&mut payload, 7, 8, &1.0f32.to_le_bytes());
    write_ue54_scalar(&mut payload, 9, 10, &3i32.to_le_bytes());
    write_fname(&mut payload, 0);
    payload.write_i32(0); // ObjectGuid
    payload.write_bytes(&[0u8; 16]); // SkeletonGuid
    payload.write_bytes(&[1u8, 0u8]); // FStripDataFlags
    payload.write_i32(1); // bSerializeCompressedData
    payload.write_i32(32); // CompressedRawDataSize
    payload.write_i32(1);
    payload.write_i32(0);
    payload.write_i32(0); // CurveNames
    payload.write_i32(stripped_clip.len() as i32);
    payload.write_i32(0);
    payload.write_bytes(&stripped_clip);
    write_fstring(&mut payload, "AnimBoneCompressionCodec_ACL");
    write_fstring(&mut payload, "");
    payload.write_i32(0); // curve bytes
    payload.write_i32(3); // CompressedNumberOfFrames
    payload.write_i32(0); // bUseRawDataOnly

    let uasset = build_ue5_uasset(
        1012,
        PKG_FILTER_EDITOR_ONLY,
        &names,
        &[
            PkgImport {
                class_package: 1,
                class_name: 2,
                outer: 0,
                object_name: 4,
            },
            PkgImport {
                class_package: 1,
                class_name: 3,
                outer: -1,
                object_name: 5,
            },
        ],
        &[PkgExport {
            class_index: -2,
            outer: 0,
            object_name: 6,
            payload: payload.into_bytes(),
        }],
    );
    let path = dir.join("StrippedAnim.uasset");
    std::fs::write(&path, &uasset).unwrap();
    let lp = LoadedPackage::open(&path).unwrap();
    let mut skel = IrSkeleton::new();
    skel.add_bone(IrBone::new("Root", -1));
    let seq =
        read_anim_sequence(&lp.package, &lp.package.exports[0], &lp.data, &skel, None).unwrap();
    assert_eq!(seq.tracks[0].translations[1], [6.0, 12.0, 18.0]);

    // 2. Uncooked UE5.5 AnimSequence with ACLDatabase codec:
    //    serializedByteStream = 0, FAnimationErrorStats (16B) + bCompressionFailed (4B) + SequenceNameHash (4B) + embedded CompressedClip!
    let mut unc_bw = BitWriterBe::new();
    for f in [0.0f32, 0.0, 0.0, 1.0, 7.0, 8.0, 9.0] {
        unc_bw.push_f32(f);
    }
    let full_clip = build_acl_clip(
        10,
        0,
        0,
        1,
        1,
        30.0,
        false,
        false,
        false,
        0,
        &[2],
        &[2],
        &[],
        &[0, 1],
        &[SynthSeg {
            pose_bits: 7 * 32,
            sample_indices: 0,
            fmts: vec![],
            ranges: vec![],
            anim: unc_bw.finish(),
        }],
    );
    let mut unc_payload = BinaryWriter::new();
    unc_payload.write_u8(0x00);
    write_ue54_scalar(&mut unc_payload, 7, 8, &1.0f32.to_le_bytes());
    write_ue54_scalar(&mut unc_payload, 9, 10, &1i32.to_le_bytes());
    write_fname(&mut unc_payload, 0);
    unc_payload.write_i32(0);
    unc_payload.write_bytes(&[0u8; 16]);
    unc_payload.write_bytes(&[1u8, 0u8]);
    unc_payload.write_i32(1);
    unc_payload.write_i32(32);
    unc_payload.write_i32(1);
    unc_payload.write_i32(0);
    unc_payload.write_i32(0); // CurveNames
    unc_payload.write_i32(0); // empty serializedByteStream
    unc_payload.write_i32(0);
    write_fstring(&mut unc_payload, "AnimBoneCompressionCodec_ACLDatabase");
    write_fstring(&mut unc_payload, "");
    unc_payload.write_i32(0); // curve bytes
    unc_payload.write_i32(1); // CompressedNumberOfFrames
    unc_payload.write_bytes(&[0u8; 16]); // FAnimationErrorStats (!FilterEditorOnly)
    unc_payload.write_i32(0); // UE5.5 bCompressionFailed
    unc_payload.write_u32(0x1122_3344); // SequenceNameHash
    unc_payload.write_i32(full_clip.len() as i32);
    unc_payload.write_bytes(&full_clip);
    unc_payload.write_i32(0); // bUseRawDataOnly

    let unc_uasset = build_ue5_uasset(
        1013,
        0, // uncooked (!PKG_FILTER_EDITOR_ONLY)
        &names,
        &[
            PkgImport {
                class_package: 1,
                class_name: 2,
                outer: 0,
                object_name: 4,
            },
            PkgImport {
                class_package: 1,
                class_name: 3,
                outer: -1,
                object_name: 5,
            },
        ],
        &[PkgExport {
            class_index: -2,
            outer: 0,
            object_name: 6,
            payload: unc_payload.into_bytes(),
        }],
    );
    let unc_path = dir.join("UncookedDbAnim.uasset");
    std::fs::write(&unc_path, &unc_uasset).unwrap();
    let unc_lp = LoadedPackage::open(&unc_path).unwrap();
    let unc_seq = read_anim_sequence_with_db(
        &unc_lp.package,
        &unc_lp.package.exports[0],
        &unc_lp.data,
        &skel,
        None,
        |_| -> unrealizer_core::Result<LoadedPackage> {
            unreachable!("uncooked embedded CompressedClip must not query external DB")
        },
    )
    .unwrap();
    assert_eq!(unc_seq.tracks[0].translations, vec![[7.0, 8.0, 9.0]]);
}

#[test]
fn acl_database_multi_segment_sparse_tier_and_safety_guards() {
    // Bug H1 regression: 2-segment DB clip (num_samples=6, seg_starts=[0, 2, 0xFFFF_FFFF])
    // where segment 0 has 0 samples in medium tier (only tier-0 frames 0 & 1 = [0.0, 10.0])
    // and segment 1 has medium-tier frames 1 & 2 ([999.0, 888.0]).
    // Segment 0 MUST keep [0.0, 10.0], NOT read segment 1's [999.0]!
    let make_bw = |samples: &[f32]| -> Vec<u8> {
        let mut bw = BitWriterBe::new();
        for &x in samples {
            for f in [0.0f32, 0.0, 0.0, 1.0, x, 0.0, 0.0] {
                bw.push_f32(f);
            }
        }
        bw.finish()
    };
    let clip = build_acl_clip(
        10,
        0,
        0,
        1,
        6,
        30.0,
        true,
        false,
        false,
        0,
        &[2],
        &[2],
        &[],
        &[0, 2, u32::MAX],
        &[
            SynthSeg {
                pose_bits: 7 * 32,
                sample_indices: 0xC000_0000, // frames 0, 1
                fmts: vec![],
                ranges: vec![],
                anim: make_bw(&[0.0, 10.0]),
            },
            SynthSeg {
                pose_bits: 7 * 32,
                sample_indices: 0x9000_0000, // local frames 0, 3 (global 2, 5)
                fmts: vec![],
                ranges: vec![],
                anim: make_bw(&[20.0, 50.0]),
            },
        ],
    );
    let clip_hash = u32::from_le_bytes(clip[4..8].try_into().unwrap());
    let med_seg1 = ChunkSeg {
        clip_hash,
        sample_indices: 0x6000_0000, // local frames 1, 2 (global 3, 4)
        clip_header_offset: 0,
        segment_header_offset: 24, // 8 + 1 * 16
        sample_bytes: make_bw(&[999.0, 888.0]),
    };
    let (db_hdr, db_bulk) = build_acl_db_buf(false, &[(clip_hash, 0)], &[vec![med_seg1]], &[]);
    let db = parse_acl_database_with_bulk(&db_hdr, Some(&db_bulk)).unwrap();
    let decoded = decode_acl_tracks_with_db(&clip, &[0], 1, Some(&db)).unwrap();
    let tx: Vec<f32> = decoded.tracks[0]
        .translations
        .iter()
        .map(|v| v[0])
        .collect();
    assert_eq!(tx, vec![0.0, 10.0, 20.0, 999.0, 888.0, 50.0]);

    // Missing clip_hash in DB -> Err(ParseError::InvalidData)
    let other_clip = build_acl_clip(
        10,
        0,
        0,
        1,
        2,
        30.0,
        true,
        false,
        false,
        0,
        &[2],
        &[2],
        &[],
        &[0, 2],
        &[SynthSeg {
            pose_bits: 7 * 32,
            sample_indices: 0xC000_0000,
            fmts: vec![],
            ranges: vec![],
            anim: make_bw(&[1.0, 2.0]),
        }],
    );
    assert!(matches!(
        decode_acl_tracks_with_db(&other_clip, &[0], 1, Some(&db)),
        Err(ParseError::InvalidData { .. })
    ));

    // clip_header_offset = 0xFFFF_FFF8 -> Err(ParseError::InvalidData) without u32 overflow panic
    let overflow_clip = build_acl_clip(
        10,
        0,
        0,
        1,
        6,
        30.0,
        true,
        false,
        false,
        0xFFFF_FFF8,
        &[2],
        &[2],
        &[],
        &[0, 2, u32::MAX],
        &[
            SynthSeg {
                pose_bits: 7 * 32,
                sample_indices: 0xC000_0000,
                fmts: vec![],
                ranges: vec![],
                anim: make_bw(&[0.0, 10.0]),
            },
            SynthSeg {
                pose_bits: 7 * 32,
                sample_indices: 0x9000_0000,
                fmts: vec![],
                ranges: vec![],
                anim: make_bw(&[20.0, 50.0]),
            },
        ],
    );
    let overflow_hash = u32::from_le_bytes(overflow_clip[4..8].try_into().unwrap());
    let (ov_db_hdr, ov_db_bulk) =
        build_acl_db_buf(false, &[(overflow_hash, 0xFFFF_FFF8)], &[], &[]);
    let ov_db = parse_acl_database_with_bulk(&ov_db_hdr, Some(&ov_db_bulk)).unwrap();
    assert!(matches!(
        decode_acl_tracks_with_db(&overflow_clip, &[0], 1, Some(&ov_db)),
        Err(ParseError::InvalidData { .. })
    ));
}

#[test]
fn ue5_acl_multi_codec_selection_missing_ubulk_bad_export_and_over_16mib_db() {
    let dir = std::env::temp_dir().join(format!(
        "unrealizer-acl-r12-adv-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let anims_dir = dir.join("Content/Anims");
    std::fs::create_dir_all(&anims_dir).unwrap();
    let _guard = TempDirGuard(dir.clone());

    let make_clip_and_db = |x_mid: f32, seq_hash: u32| {
        let mut bw0 = BitWriterBe::new();
        for f in [0.0f32, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0] {
            bw0.push_f32(f);
        }
        for f in [0.0f32, 0.0, 0.0, 1.0, 20.0, 0.0, 0.0] {
            bw0.push_f32(f);
        }
        let clip = build_acl_clip(
            10,
            0,
            0,
            1,
            3,
            30.0,
            true,
            false,
            false,
            0,
            &[2],
            &[2],
            &[],
            &[0, 3],
            &[SynthSeg {
                pose_bits: 7 * 32,
                sample_indices: 0xA000_0000,
                fmts: vec![],
                ranges: vec![],
                anim: bw0.finish(),
            }],
        );
        let clip_hash = u32::from_le_bytes(clip[4..8].try_into().unwrap());
        let mut t1_bw = BitWriterBe::new();
        for f in [0.0f32, 0.0, 0.0, 1.0, x_mid, 0.0, 0.0] {
            t1_bw.push_f32(f);
        }
        let med_seg = ChunkSeg {
            clip_hash,
            sample_indices: 0x4000_0000,
            clip_header_offset: 0,
            segment_header_offset: 8,
            sample_bytes: t1_bw.finish(),
        };
        let (split_db, ubulk_bytes) =
            build_acl_db_buf(false, &[(clip_hash, 0)], &[vec![med_seg]], &[]);
        let mut cooked_bytes = split_db;
        while cooked_bytes.len() % 16 != 0 {
            cooked_bytes.push(0);
        }
        let clip_off = cooked_bytes.len() as u64;
        cooked_bytes.extend_from_slice(&clip);
        let mapping = ((seq_hash as u64) << 32) | clip_off;
        (cooked_bytes, ubulk_bytes, mapping)
    };

    let build_db_uasset = |db_name: &str, cooked_bytes: &[u8], mapping: u64, ubulk_len: usize| {
        let db_names = [
            "None",
            "CoreUObject",
            "Package",
            "Class",
            "/Script/ACLPlugin",
            "AnimationCompressionLibraryDatabase",
            db_name,
            "CookedCompressedBytes",
            "ArrayProperty",
            "ByteProperty",
            "CookedAnimSequenceMappings",
            "UInt64Property",
        ];
        let mut db_payload = BinaryWriter::new();
        db_payload.write_u8(0x00);
        let mut ccb_arr = BinaryWriter::new();
        ccb_arr.write_i32(cooked_bytes.len() as i32);
        ccb_arr.write_bytes(cooked_bytes);
        write_ue54_array(
            &mut db_payload,
            name_idx(&db_names, "CookedCompressedBytes"),
            name_idx(&db_names, "ArrayProperty"),
            name_idx(&db_names, "ByteProperty"),
            &ccb_arr.into_bytes(),
        );
        let mut map_arr = BinaryWriter::new();
        map_arr.write_i32(1);
        map_arr.write_u64(mapping);
        write_ue54_array(
            &mut db_payload,
            name_idx(&db_names, "CookedAnimSequenceMappings"),
            name_idx(&db_names, "ArrayProperty"),
            name_idx(&db_names, "UInt64Property"),
            &map_arr.into_bytes(),
        );
        write_fname(&mut db_payload, name_idx(&db_names, "None"));
        db_payload.write_i32(0); // ObjectGuid
        db_payload.write_i32(1); // bCooked = true
        db_payload.write_u32(1 << 8); // IN_SEPARATE_FILE
        db_payload.write_i32(ubulk_len as i32);
        db_payload.write_u32(ubulk_len as u32);
        db_payload.write_i64(0);
        build_ue5_uasset(
            1013,
            PKG_FILTER_EDITOR_ONLY,
            &db_names,
            &[
                PkgImport {
                    class_package: 1,
                    class_name: 2,
                    outer: 0,
                    object_name: 4,
                },
                PkgImport {
                    class_package: 1,
                    class_name: 3,
                    outer: -1,
                    object_name: 5,
                },
            ],
            &[PkgExport {
                class_index: -2,
                outer: 0,
                object_name: 6,
                payload: db_payload.into_bytes(),
            }],
        )
    };

    // 1. Write DbPrimary (seq 0x1111_1111, mid x=33) and DbSecondary (seq 0x2222_2222, mid x=77)
    //    AND pad DbSecondary's CookedCompressedBytes past 16 MiB (trailing padding) to verify >16 MiB ByteProperty!
    let (cb1, ub1, map1) = make_clip_and_db(33.0, 0x1111_1111);
    let (mut cb2, ub2, map2) = make_clip_and_db(77.0, 0x2222_2222);
    cb2.resize((16 * 1024 * 1024) + 256, 0);
    std::fs::write(
        anims_dir.join("DbPrimary.uasset"),
        build_db_uasset("DbPrimary", &cb1, map1, ub1.len()),
    )
    .unwrap();
    std::fs::write(anims_dir.join("DbPrimary.ubulk"), &ub1).unwrap();
    std::fs::write(
        anims_dir.join("DbSecondary.uasset"),
        build_db_uasset("DbSecondary", &cb2, map2, ub2.len()),
    )
    .unwrap();
    std::fs::write(anims_dir.join("DbSecondary.ubulk"), &ub2).unwrap();

    // Missing .ubulk when non-inline bulk is expected -> InvalidData
    let loaded_no_ubulk = LoadedPackage::open(&anims_dir.join("DbPrimary.uasset")).unwrap();
    assert!(matches!(
        read_acl_database_export(
            &loaded_no_ubulk.package,
            &loaded_no_ubulk.package.exports[0],
            &loaded_no_ubulk.data,
            None,
        ),
        Err(ParseError::InvalidData { .. })
    ));

    // >16 MiB DB loads cleanly!
    let loaded_big = LoadedPackage::open(&anims_dir.join("DbSecondary.uasset")).unwrap();
    let parsed_big = read_acl_database_export(
        &loaded_big.package,
        &loaded_big.package.exports[0],
        &loaded_big.data,
        loaded_big.bulk.as_deref(),
    )
    .unwrap();
    assert!(parsed_big.clip_for_sequence_hash(0x2222_2222).is_some());

    // 2. Multi-codec BoneCompressionSettings:
    //    Codecs[0] = CodecAcl -> SafetyFallbackCodec -> CodecPrimary (DbPrimary)
    //    Codecs[1] = CodecSecondary (DbSecondary)
    let set_names = [
        "None",
        "CoreUObject",
        "Package",
        "Class",
        "/Script/Engine",
        "AnimBoneCompressionSettings",
        "/Script/ACLPlugin",
        "AnimBoneCompressionCodec_ACL",
        "AnimBoneCompressionCodec_ACLDatabase",
        "/Game/Anims/DbPrimary",
        "/Game/Anims/DbSecondary",
        "AnimationCompressionLibraryDatabase",
        "DbPrimary",
        "DbSecondary",
        "MultiSettings",
        "CodecAcl",
        "CodecPrimary",
        "CodecSecondary",
        "Codecs",
        "ArrayProperty",
        "ObjectProperty",
        "SafetyFallbackCodec",
        "DatabaseAsset",
    ];
    let mut settings_p = BinaryWriter::new();
    settings_p.write_u8(0x00);
    let mut codecs_arr = BinaryWriter::new();
    codecs_arr.write_i32(2);
    codecs_arr.write_i32(2); // Export(1) CodecAcl
    codecs_arr.write_i32(4); // Export(3) CodecSecondary
    write_ue54_array(
        &mut settings_p,
        name_idx(&set_names, "Codecs"),
        name_idx(&set_names, "ArrayProperty"),
        name_idx(&set_names, "ObjectProperty"),
        &codecs_arr.into_bytes(),
    );
    write_fname(&mut settings_p, name_idx(&set_names, "None"));

    let mut codec_acl_p = BinaryWriter::new();
    codec_acl_p.write_u8(0x00);
    write_ue54_scalar(
        &mut codec_acl_p,
        name_idx(&set_names, "SafetyFallbackCodec"),
        name_idx(&set_names, "ObjectProperty"),
        &3i32.to_le_bytes(), // Export(2) CodecPrimary
    );
    write_fname(&mut codec_acl_p, name_idx(&set_names, "None"));

    let mut codec1_p = BinaryWriter::new();
    codec1_p.write_u8(0x00);
    write_ue54_scalar(
        &mut codec1_p,
        name_idx(&set_names, "DatabaseAsset"),
        name_idx(&set_names, "ObjectProperty"),
        &(-8i32).to_le_bytes(), // Import(7) DbPrimary
    );
    write_fname(&mut codec1_p, name_idx(&set_names, "None"));

    let mut codec2_p = BinaryWriter::new();
    codec2_p.write_u8(0x00);
    write_ue54_scalar(
        &mut codec2_p,
        name_idx(&set_names, "DatabaseAsset"),
        name_idx(&set_names, "ObjectProperty"),
        &(-10i32).to_le_bytes(), // Import(9) DbSecondary
    );
    write_fname(&mut codec2_p, name_idx(&set_names, "None"));

    let set_uasset = build_ue5_uasset(
        1013,
        PKG_FILTER_EDITOR_ONLY,
        &set_names,
        &[
            PkgImport {
                class_package: 1,
                class_name: 2,
                outer: 0,
                object_name: 4,
            }, // -1 /Script/Engine
            PkgImport {
                class_package: 1,
                class_name: 3,
                outer: -1,
                object_name: 5,
            }, // -2 AnimBoneCompressionSettings
            PkgImport {
                class_package: 1,
                class_name: 2,
                outer: 0,
                object_name: 6,
            }, // -3 /Script/ACLPlugin
            PkgImport {
                class_package: 1,
                class_name: 3,
                outer: -3,
                object_name: 7,
            }, // -4 AnimBoneCompressionCodec_ACL
            PkgImport {
                class_package: 1,
                class_name: 3,
                outer: -3,
                object_name: 8,
            }, // -5 AnimBoneCompressionCodec_ACLDatabase
            PkgImport {
                class_package: 1,
                class_name: 2,
                outer: 0,
                object_name: 9,
            }, // -6 /Game/Anims/DbPrimary
            PkgImport {
                class_package: 6,
                class_name: 11,
                outer: -6,
                object_name: 12,
            }, // -8 DbPrimary (index 7 -> -8)
            PkgImport {
                class_package: 1,
                class_name: 2,
                outer: 0,
                object_name: 10,
            }, // -9 /Game/Anims/DbSecondary (index 8 -> -9)
            PkgImport {
                class_package: 6,
                class_name: 11,
                outer: -9,
                object_name: 13,
            }, // -10 DbSecondary (index 9? wait: imports len is 9! Let's check indices: 0->-1,1->-2,2->-3,3->-4,4->-5,5->-6,6->-7,7->-8,8->-9!)
        ],
        &[],
    );
    let _ = set_uasset;
    // Build imports with exact 1-based negative indices:
    // -1: /Script/Engine, -2: AnimBoneCompressionSettings, -3: /Script/ACLPlugin,
    // -4: Codec_ACL, -5: Codec_ACLDatabase, -6: /Game/Anims/DbPrimary, -7: DbPrimary,
    // -8: /Game/Anims/DbSecondary, -9: DbSecondary.
    let mut codec1_p2 = BinaryWriter::new();
    codec1_p2.write_u8(0x00);
    write_ue54_scalar(
        &mut codec1_p2,
        name_idx(&set_names, "DatabaseAsset"),
        name_idx(&set_names, "ObjectProperty"),
        &(-7i32).to_le_bytes(),
    );
    write_fname(&mut codec1_p2, name_idx(&set_names, "None"));

    let mut codec2_p2 = BinaryWriter::new();
    codec2_p2.write_u8(0x00);
    write_ue54_scalar(
        &mut codec2_p2,
        name_idx(&set_names, "DatabaseAsset"),
        name_idx(&set_names, "ObjectProperty"),
        &(-9i32).to_le_bytes(),
    );
    write_fname(&mut codec2_p2, name_idx(&set_names, "None"));

    let set_uasset2 = build_ue5_uasset(
        1013,
        PKG_FILTER_EDITOR_ONLY,
        &set_names,
        &[
            PkgImport {
                class_package: 1,
                class_name: 2,
                outer: 0,
                object_name: 4,
            }, // -1
            PkgImport {
                class_package: 1,
                class_name: 3,
                outer: -1,
                object_name: 5,
            }, // -2
            PkgImport {
                class_package: 1,
                class_name: 2,
                outer: 0,
                object_name: 6,
            }, // -3
            PkgImport {
                class_package: 1,
                class_name: 3,
                outer: -3,
                object_name: 7,
            }, // -4
            PkgImport {
                class_package: 1,
                class_name: 3,
                outer: -3,
                object_name: 8,
            }, // -5
            PkgImport {
                class_package: 1,
                class_name: 2,
                outer: 0,
                object_name: 9,
            }, // -6
            PkgImport {
                class_package: 6,
                class_name: 11,
                outer: -6,
                object_name: 12,
            }, // -7
            PkgImport {
                class_package: 1,
                class_name: 2,
                outer: 0,
                object_name: 10,
            }, // -8
            PkgImport {
                class_package: 6,
                class_name: 11,
                outer: -8,
                object_name: 13,
            }, // -9
        ],
        &[
            PkgExport {
                class_index: -2,
                outer: 0,
                object_name: name_idx(&set_names, "MultiSettings"),
                payload: settings_p.into_bytes(),
            },
            PkgExport {
                class_index: -4,
                outer: 1,
                object_name: name_idx(&set_names, "CodecAcl"),
                payload: codec_acl_p.into_bytes(),
            },
            PkgExport {
                class_index: -5,
                outer: 1,
                object_name: name_idx(&set_names, "CodecPrimary"),
                payload: codec1_p2.into_bytes(),
            },
            PkgExport {
                class_index: -5,
                outer: 1,
                object_name: name_idx(&set_names, "CodecSecondary"),
                payload: codec2_p2.into_bytes(),
            },
        ],
    );
    std::fs::write(anims_dir.join("MultiSettings.uasset"), &set_uasset2).unwrap();

    // Build AnimSequence selecting CodecSecondary (>16 MiB DbSecondary, mid x=77.0)
    // AND verify selecting via SafetyFallbackCodec (CodecAcl -> DbPrimary, mid x=33.0)
    // AND verify bCompressionFailed != 0 and out-of-range ObjectRef::Export fail cleanly!
    let make_anim_uasset =
        |codec_handle: &str, seq_hash: u32, compression_failed: i32, settings_ref: i32| {
            let anim_names = [
                "None",
                "CoreUObject",
                "Package",
                "Class",
                "/Script/Engine",
                "AnimSequence",
                "AnimBoneCompressionSettings",
                "/Game/Anims/MultiSettings",
                "MultiSettings",
                "TestSeq",
                "SequenceLength",
                "FloatProperty",
                "NumFrames",
                "IntProperty",
                "ObjectProperty",
                "BoneCompressionSettings",
            ];
            let mut p = BinaryWriter::new();
            p.write_u8(0x00);
            write_ue54_scalar(
                &mut p,
                name_idx(&anim_names, "SequenceLength"),
                name_idx(&anim_names, "FloatProperty"),
                &1.0f32.to_le_bytes(),
            );
            write_ue54_scalar(
                &mut p,
                name_idx(&anim_names, "NumFrames"),
                name_idx(&anim_names, "IntProperty"),
                &3i32.to_le_bytes(),
            );
            write_ue54_scalar(
                &mut p,
                name_idx(&anim_names, "BoneCompressionSettings"),
                name_idx(&anim_names, "ObjectProperty"),
                &settings_ref.to_le_bytes(),
            );
            write_fname(&mut p, name_idx(&anim_names, "None"));
            p.write_i32(0); // ObjectGuid
            p.write_bytes(&[0u8; 16]); // SkeletonGuid
            p.write_bytes(&[1u8, 0u8]); // FStripDataFlags
            p.write_i32(1); // bSerializeCompressedData
            p.write_i32(32); // CompressedRawDataSize
            p.write_i32(1);
            p.write_i32(0);
            p.write_i32(0); // CurveNames
            p.write_i32(0); // empty serializedByteStream
            p.write_i32(0); // bUseBulkDataForLoad
            write_fstring(&mut p, codec_handle);
            write_fstring(&mut p, "");
            p.write_i32(0); // curve bytes
            p.write_i32(3); // CompressedNumberOfFrames
            p.write_i32(compression_failed);
            p.write_u32(seq_hash);
            p.write_i32(0); // bUseRawDataOnly
            build_ue5_uasset(
                1013,
                PKG_FILTER_EDITOR_ONLY,
                &anim_names,
                &[
                    PkgImport {
                        class_package: 1,
                        class_name: 2,
                        outer: 0,
                        object_name: 4,
                    }, // -1
                    PkgImport {
                        class_package: 1,
                        class_name: 3,
                        outer: -1,
                        object_name: 5,
                    }, // -2
                    PkgImport {
                        class_package: 1,
                        class_name: 2,
                        outer: 0,
                        object_name: 7,
                    }, // -3
                    PkgImport {
                        class_package: 4,
                        class_name: 6,
                        outer: -3,
                        object_name: 8,
                    }, // -4
                ],
                &[PkgExport {
                    class_index: -2,
                    outer: 0,
                    object_name: name_idx(&anim_names, "TestSeq"),
                    payload: p.into_bytes(),
                }],
            )
        };

    let mut skel = IrSkeleton::new();
    skel.add_bone(IrBone::new("Root", -1));
    let content_root = dir.join("Content");

    // Case A: BoneCodecDDCHandle selects CodecSecondary (>16 MiB DbSecondary, mid=77.0)
    let anim_sec_path = anims_dir.join("SeqSecondary.uasset");
    std::fs::write(
        &anim_sec_path,
        make_anim_uasset("CodecSecondary.MultiSettings", 0x2222_2222, 0, -4),
    )
    .unwrap();
    let lp_sec = LoadedPackage::open(&anim_sec_path).unwrap();
    let seq_sec = read_anim_sequence_with_db(
        &lp_sec.package,
        &lp_sec.package.exports[0],
        &lp_sec.data,
        &skel,
        None,
        |p| open_relative_content_package(Some(&content_root), p),
    )
    .unwrap();
    assert_eq!(seq_sec.tracks[0].translations[1], [77.0, 0.0, 0.0]);

    // Case B: Generic BoneCodecDDCHandle still selects DbSecondary via SequenceNameHash!
    let anim_hash_path = anims_dir.join("SeqByHash.uasset");
    std::fs::write(
        &anim_hash_path,
        make_anim_uasset("AnimBoneCompressionCodec_ACLDatabase", 0x2222_2222, 0, -4),
    )
    .unwrap();
    let lp_hash = LoadedPackage::open(&anim_hash_path).unwrap();
    let seq_hash = read_anim_sequence_with_db(
        &lp_hash.package,
        &lp_hash.package.exports[0],
        &lp_hash.data,
        &skel,
        None,
        |p| open_relative_content_package(Some(&content_root), p),
    )
    .unwrap();
    assert_eq!(seq_hash.tracks[0].translations[1], [77.0, 0.0, 0.0]);

    // Case C: BoneCodecDDCHandle matches CodecAcl -> recurses SafetyFallbackCodec -> DbPrimary (mid=33.0)
    let anim_fb_path = anims_dir.join("SeqFallback.uasset");
    std::fs::write(
        &anim_fb_path,
        make_anim_uasset("CodecAcl.MultiSettings", 0x1111_1111, 0, -4),
    )
    .unwrap();
    let lp_fb = LoadedPackage::open(&anim_fb_path).unwrap();
    let seq_fb = read_anim_sequence_with_db(
        &lp_fb.package,
        &lp_fb.package.exports[0],
        &lp_fb.data,
        &skel,
        None,
        |p| open_relative_content_package(Some(&content_root), p),
    )
    .unwrap();
    assert_eq!(seq_fb.tracks[0].translations[1], [33.0, 0.0, 0.0]);

    // Case D: bCompressionFailed != 0 with no raw tracks -> InvalidData
    let anim_fail_path = anims_dir.join("SeqFailed.uasset");
    std::fs::write(
        &anim_fail_path,
        make_anim_uasset("CodecAcl.MultiSettings", 0x1111_1111, 1, -4),
    )
    .unwrap();
    let lp_fail = LoadedPackage::open(&anim_fail_path).unwrap();
    assert!(matches!(
        read_anim_sequence_with_db(
            &lp_fail.package,
            &lp_fail.package.exports[0],
            &lp_fail.data,
            &skel,
            None,
            |p| open_relative_content_package(Some(&content_root), p),
        ),
        Err(ParseError::InvalidData { .. })
    ));

    // Case E: Out-of-range ObjectRef::Export (999) for BoneCompressionSettings -> InvalidData (no panic!)
    let anim_bad_exp_path = anims_dir.join("SeqBadExport.uasset");
    std::fs::write(
        &anim_bad_exp_path,
        make_anim_uasset("CodecAcl.MultiSettings", 0x1111_1111, 0, 999),
    )
    .unwrap();
    let lp_bad = LoadedPackage::open(&anim_bad_exp_path).unwrap();
    assert!(matches!(
        read_anim_sequence_with_db(
            &lp_bad.package,
            &lp_bad.package.exports[0],
            &lp_bad.data,
            &skel,
            None,
            |p| open_relative_content_package(Some(&content_root), p),
        ),
        Err(ParseError::InvalidData { .. })
    ));

    // Case F: Shared DB cache across multiple AnimSequences avoids re-loading DbPrimary
    let mut db_cache: HashMap<String, Arc<AclDatabase>> = HashMap::new();
    let mut db_loads = 0usize;
    for _ in 0..2 {
        let seq = read_anim_sequence_with_db_cache(
            &lp_fb.package,
            &lp_fb.package.exports[0],
            &lp_fb.data,
            &skel,
            None,
            |p| {
                if p.ends_with("DbPrimary") {
                    db_loads += 1;
                }
                open_relative_content_package(Some(&content_root), p)
            },
            &mut db_cache,
        )
        .unwrap();
        assert_eq!(seq.tracks[0].translations[1], [33.0, 0.0, 0.0]);
    }
    assert_eq!(
        db_loads, 1,
        "DbPrimary should only be loaded & parsed once across multiple sequences"
    );

    // Case G: Renamed non-'acl' inline BoneCodecDDCHandle detected via ACL_TAG in serialized bytes
    let inline_names = [
        "None",
        "CoreUObject",
        "Package",
        "Class",
        "/Script/Engine",
        "AnimSequence",
        "RenamedAnim",
        "SequenceLength",
        "FloatProperty",
        "NumFrames",
        "IntProperty",
    ];
    let mut ip = BinaryWriter::new();
    ip.write_u8(0x00);
    write_ue54_scalar(
        &mut ip,
        name_idx(&inline_names, "SequenceLength"),
        name_idx(&inline_names, "FloatProperty"),
        &0.8f32.to_le_bytes(),
    );
    write_ue54_scalar(
        &mut ip,
        name_idx(&inline_names, "NumFrames"),
        name_idx(&inline_names, "IntProperty"),
        &25i32.to_le_bytes(),
    );
    write_fname(&mut ip, name_idx(&inline_names, "None"));
    ip.write_i32(0); // ObjectGuid
    ip.write_bytes(&[0u8; 16]); // SkeletonGuid
    ip.write_bytes(&[1u8, 0u8]); // FStripDataFlags
    ip.write_i32(1); // bSerializeCompressedData
    ip.write_i32(128);
    ip.write_i32(11);
    for b in 0..11i32 {
        ip.write_i32(b);
    }
    ip.write_i32(0); // CurveNames
    ip.write_i32(GOLDEN_MULTI_SEG_CLIP.len() as i32);
    ip.write_i32(0);
    ip.write_bytes(GOLDEN_MULTI_SEG_CLIP);
    write_fstring(&mut ip, "CustomHeroBoneCodec");
    write_fstring(&mut ip, "");
    ip.write_i32(0);
    ip.write_i32(25);
    ip.write_i32(0); // bCompressionFailed
    ip.write_i32(0); // bUseRawDataOnly
    let inline_uasset = build_ue5_uasset(
        1013,
        PKG_FILTER_EDITOR_ONLY,
        &inline_names,
        &[
            PkgImport {
                class_package: 1,
                class_name: 2,
                outer: 0,
                object_name: 4,
            },
            PkgImport {
                class_package: 1,
                class_name: 3,
                outer: -1,
                object_name: 5,
            },
        ],
        &[PkgExport {
            class_index: -2,
            outer: 0,
            object_name: name_idx(&inline_names, "RenamedAnim"),
            payload: ip.into_bytes(),
        }],
    );
    let inline_path = dir.join("RenamedInline.uasset");
    std::fs::write(&inline_path, &inline_uasset).unwrap();
    let inline_lp = LoadedPackage::open(&inline_path).unwrap();
    let mut big_skel = IrSkeleton::new();
    for i in 0..11 {
        big_skel.add_bone(IrBone::new(format!("Bone{i}"), if i == 0 { -1 } else { 0 }));
    }
    let renamed_seq = read_anim_sequence(
        &inline_lp.package,
        &inline_lp.package.exports[0],
        &inline_lp.data,
        &big_skel,
        None,
    )
    .unwrap();
    assert_eq!(renamed_seq.num_frames, 25);
    let b7 = renamed_seq.tracks.iter().find(|t| t.bone == 7).unwrap();
    assert!((b7.translations[24][0] - 51.079937).abs() < 1e-3);
}

fn assert_poses_match_cpp(
    clip: &[u8],
    db: Option<&unrealizer_core::assets::ue45::acl::AclDatabase>,
    expected_frames: &[GoldenFrame],
) {
    let num_bones = expected_frames[0].1.len();
    let map: Vec<i32> = (0..num_bones as i32).collect();
    let decoded = decode_acl_tracks_with_db(clip, &map, num_bones, db).unwrap();
    for &(frame, exp_trans, exp_rot) in expected_frames {
        for bone in 0..num_bones {
            let tr = decoded.tracks.iter().find(|t| t.bone == bone).unwrap();
            let got_t = tr.translations[frame];
            let got_r = tr.rotations[frame];
            for k in 0..3 {
                let err = (got_t[k] - exp_trans[bone][k]).abs();
                assert!(
                    err < 1e-4,
                    "frame {frame} bone {bone} trans[{k}] got {} expected {} (err {err})",
                    got_t[k],
                    exp_trans[bone][k]
                );
            }
            // Account for quaternion double-cover (q and -q represent the same rotation).
            let dot: f32 = (0..4).map(|k| got_r[k] * exp_rot[bone][k]).sum();
            let sign = if dot < 0.0 { -1.0 } else { 1.0 };
            for k in 0..4 {
                let err = (got_r[k] * sign - exp_rot[bone][k]).abs();
                assert!(
                    err < 1e-4,
                    "frame {frame} bone {bone} rot[{k}] got {:?} expected {:?} (err {err})",
                    got_r,
                    exp_rot[bone]
                );
            }
        }
    }
}

#[test]
fn real_nfrechette_acl_v210_golden_clips_and_database_match_cpp_poses() {
    assert_poses_match_cpp(GOLDEN_MULTI_SEG_CLIP, None, GOLDEN_MULTI_SEG_FRAMES);
    assert_poses_match_cpp(GOLDEN_STRIPPED_CLIP, None, GOLDEN_STRIPPED_FRAMES);
    let db = parse_acl_database_with_bulk(GOLDEN_DB_SPLIT_HDR, Some(GOLDEN_DB_EXT_BULK)).unwrap();
    assert_poses_match_cpp(GOLDEN_DB_CLIP0, Some(&db), GOLDEN_DB0_FRAMES);
    assert_poses_match_cpp(GOLDEN_DB_CLIP1, Some(&db), GOLDEN_DB1_FRAMES);
}
const GOLDEN_MULTI_SEG_CLIP: &[u8] = &[
    0x6c, 0x05, 0x00, 0x00, 0xeb, 0x34, 0x29, 0xe2, 0x11, 0xac, 0x11, 0xac, 0x0a, 0x00, 0x00, 0x0c,
    0x0b, 0x00, 0x00, 0x00, 0x19, 0x00, 0x00, 0x00, 0x00, 0x00, 0xf0, 0x41, 0x3f, 0x02, 0x00, 0x00,
    0x01, 0x00, 0x00, 0x00, 0x0b, 0x00, 0x00, 0x00, 0x05, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00,
    0x01, 0x00, 0x00, 0x00, 0x05, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0xff, 0xff, 0xff, 0xff, 0x34, 0x00, 0x00, 0x00, 0x44, 0x00, 0x00, 0x00, 0x50, 0x00, 0x00, 0x00,
    0x98, 0x00, 0x00, 0x00, 0x3b, 0x01, 0x00, 0x00, 0xbd, 0x00, 0x00, 0x00, 0x60, 0x00, 0x00, 0x00,
    0x58, 0x01, 0x00, 0x00, 0x00, 0xa8, 0x5a, 0x15, 0x00, 0x20, 0x02, 0x04, 0x00, 0x80, 0x00, 0x00,
    0x1c, 0x9d, 0x14, 0xbd, 0x62, 0xa6, 0xa0, 0xbc, 0x71, 0xe6, 0xff, 0x3b, 0x20, 0xf1, 0x37, 0x3d,
    0xed, 0xfb, 0x35, 0x3e, 0x2d, 0x08, 0x9b, 0x3d, 0x3d, 0xfd, 0xcb, 0xbc, 0xd7, 0xe5, 0xf9, 0xbd,
    0xed, 0x5a, 0x9d, 0xbd, 0x87, 0x31, 0x12, 0xbd, 0xde, 0xcb, 0x4f, 0x3c, 0x2c, 0x62, 0x88, 0x3d,
    0x06, 0xfb, 0xb8, 0x3d, 0x03, 0xf1, 0x5a, 0xbe, 0x94, 0x3b, 0xfe, 0x3d, 0x00, 0x00, 0xa0, 0x40,
    0x00, 0x00, 0x40, 0xc0, 0x00, 0x00, 0x40, 0x41, 0xc0, 0x9b, 0xe7, 0xbd, 0x5a, 0x64, 0x56, 0xbe,
    0xe6, 0x23, 0xab, 0xbe, 0xa0, 0x63, 0xb4, 0xbe, 0xe2, 0xf1, 0xe8, 0xbe, 0x82, 0x89, 0x03, 0xbf,
    0x7f, 0xa9, 0x0f, 0xbf, 0x91, 0xad, 0x00, 0xbf, 0x06, 0x93, 0xd6, 0xbd, 0xd2, 0x71, 0x91, 0xbe,
    0x3f, 0x54, 0xb4, 0xbe, 0xcc, 0x32, 0xb9, 0xbe, 0x46, 0x85, 0x5f, 0x3e, 0xa5, 0xbe, 0xe4, 0x3e,
    0x95, 0xf6, 0x08, 0x3f, 0x1a, 0x3c, 0xfb, 0x3e, 0x20, 0x51, 0x2a, 0x3f, 0x66, 0x94, 0x7a, 0x3f,
    0x00, 0x99, 0x8c, 0x3f, 0x6e, 0x31, 0x8d, 0x3f, 0x72, 0x5c, 0xa9, 0x3e, 0x80, 0xb9, 0xf5, 0x3e,
    0x1c, 0xf2, 0x13, 0x3f, 0xc0, 0xea, 0x2a, 0x3f, 0x06, 0x1b, 0xa8, 0xbe, 0x75, 0x4b, 0x13, 0xbf,
    0x62, 0x39, 0xbc, 0xbe, 0x54, 0x2d, 0x16, 0x3f, 0x6f, 0x47, 0x9d, 0x3f, 0x71, 0x19, 0x21, 0x3f,
    0xdb, 0x51, 0x4c, 0x42, 0x00, 0x00, 0xe0, 0xc1, 0x00, 0x00, 0x00, 0x00, 0x05, 0x6e, 0x2f, 0x42,
    0x00, 0x00, 0x70, 0x41, 0x00, 0x00, 0x90, 0x42, 0xee, 0x28, 0x8e, 0x42, 0x00, 0x00, 0x10, 0xc2,
    0x00, 0x00, 0x00, 0x00, 0x04, 0x6e, 0x2f, 0x42, 0x00, 0x00, 0x70, 0x41, 0x00, 0x00, 0x90, 0x42,
    0x00, 0x00, 0x80, 0x3f, 0x00, 0x00, 0x80, 0x3f, 0x00, 0x00, 0x80, 0x3f, 0x98, 0x99, 0x99, 0x3e,
    0xd0, 0xcc, 0xcc, 0x3d, 0x98, 0x99, 0x99, 0x3e, 0x0b, 0x0d, 0x0d, 0x0d, 0x0d, 0x00, 0x00, 0x00,
    0x10, 0x10, 0x0a, 0x00, 0x9c, 0x9c, 0x6f, 0xeb, 0x30, 0xe4, 0xa7, 0x9f, 0xff, 0x90, 0xa0, 0x00,
    0x33, 0xcb, 0x60, 0x03, 0x42, 0x7a, 0x3e, 0x48, 0x39, 0x3a, 0xff, 0xfb, 0x73, 0x80, 0x00, 0x00,
    0x00, 0x03, 0x73, 0x80, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0xd2, 0xcc, 0x7f, 0xf5,
    0xdb, 0x89, 0xe7, 0xb0, 0xb1, 0xf6, 0x07, 0xe6, 0xc1, 0xad, 0x0c, 0xb5, 0xaf, 0xff, 0xc8, 0x57,
    0x8f, 0x3c, 0x79, 0x86, 0xa5, 0x0a, 0xab, 0x0a, 0xab, 0x86, 0xa5, 0x0a, 0xab, 0x0a, 0xab, 0x21,
    0x82, 0xb2, 0x19, 0xbc, 0x41, 0x3f, 0x6c, 0xb4, 0x90, 0x5d, 0xed, 0x32, 0x39, 0x62, 0xf2, 0xe6,
    0x65, 0xd2, 0xa1, 0x19, 0xfc, 0xf8, 0xfe, 0x7a, 0x77, 0x21, 0x93, 0xc5, 0xe2, 0xaa, 0xa2, 0xaa,
    0xb3, 0xc5, 0xe2, 0xaa, 0xa2, 0xaa, 0xa8, 0x48, 0xaa, 0x84, 0xab, 0xe5, 0x5d, 0xc1, 0xd5, 0xa2,
    0x00, 0x0c, 0xe6, 0xc7, 0x4c, 0xbd, 0x3e, 0xa8, 0xc1, 0xcd, 0x60, 0xfb, 0xed, 0x23, 0x1f, 0xdf,
    0xd9, 0xfe, 0xd1, 0x98, 0x80, 0x00, 0x80, 0x02, 0xd1, 0x98, 0x80, 0x00, 0x80, 0x01, 0x87, 0x20,
    0x18, 0x74, 0x20, 0x61, 0xb0, 0xca, 0x92, 0xc0, 0x89, 0x93, 0x99, 0x26, 0x27, 0x1f, 0xfd, 0xb9,
    0x3a, 0xcd, 0xe6, 0xba, 0x65, 0xad, 0xff, 0xfa, 0x9e, 0xe4, 0x56, 0x15, 0x55, 0x95, 0x55, 0xe4,
    0x56, 0x15, 0x55, 0x95, 0x55, 0xbf, 0xe5, 0x53, 0xfe, 0x5c, 0x85, 0x75, 0x1b, 0x4e, 0xe0, 0x61,
    0xf2, 0xed, 0x35, 0x97, 0x22, 0xff, 0xff, 0x48, 0xbc, 0xeb, 0xbb, 0x1c, 0xf6, 0xfe, 0xc5, 0x55,
    0x0d, 0xa7, 0x23, 0x55, 0x53, 0x55, 0x5d, 0xa7, 0x23, 0x55, 0x53, 0x55, 0x59, 0xbc, 0xd5, 0x9b,
    0xc7, 0x28, 0x2b, 0x87, 0x29, 0xc6, 0x1e, 0x76, 0x89, 0xe9, 0xdf, 0x2f, 0x3f, 0x49, 0xed, 0x9b,
    0xdf, 0x74, 0x1f, 0xa7, 0xa7, 0x74, 0xec, 0xd5, 0xd2, 0x74, 0x80, 0x00, 0x80, 0x01, 0xd2, 0x74,
    0x80, 0x00, 0x80, 0x01, 0x69, 0xa0, 0x16, 0x98, 0x6d, 0x00, 0x0e, 0x41, 0x4b, 0x47, 0x0c, 0xd6,
    0x15, 0xb7, 0xee, 0xa3, 0xbc, 0x9e, 0x55, 0x7f, 0xee, 0x34, 0xd5, 0xa7, 0xd9, 0x95, 0xfb, 0xbd,
    0x26, 0xd2, 0xaa, 0x92, 0xaa, 0xbd, 0x26, 0xd2, 0xaa, 0x92, 0xaa, 0xb2, 0xc4, 0xab, 0x2c, 0x03,
    0x20, 0xb1, 0x93, 0x2f, 0x51, 0x62, 0xda, 0xb1, 0xc7, 0x6e, 0xbd, 0xb0, 0x49, 0xe0, 0x9f, 0xff,
    0xc0, 0xbe, 0xae, 0x17, 0x7d, 0xc8, 0x5f, 0xe2, 0x22, 0xaa, 0xaa, 0xaa, 0xaf, 0xe2, 0x22, 0xaa,
    0xaa, 0xaa, 0xae, 0xec, 0xaa, 0xee, 0xc0, 0x00, 0x56, 0xaf, 0x27, 0x1e, 0x3e, 0x5f, 0x30, 0xda,
    0xe6, 0xed, 0x35, 0x14, 0x3e, 0x97, 0xf0, 0xa7, 0xd6, 0x4f, 0xe6, 0x5d, 0xf8, 0xf8, 0xff, 0xff,
    0x60, 0x00, 0x60, 0x00, 0xff, 0xff, 0x60, 0x00, 0x60, 0x00, 0xec, 0x58, 0x0e, 0xc4, 0x22, 0x98,
    0x05, 0xaf, 0x15, 0xaa, 0x11, 0x5c, 0x87, 0x96, 0x3f, 0x51, 0x87, 0x57, 0xff, 0xfa, 0x20, 0xfc,
    0xd8, 0xa6, 0xb8, 0x0e, 0xe8, 0x7f, 0xf6, 0x2d, 0x55, 0x4d, 0x55, 0x5f, 0xf6, 0x2d, 0x55, 0x4d,
    0x55, 0x5e, 0xe3, 0x55, 0xee, 0x10, 0x35, 0x38, 0xac, 0x69, 0x9f, 0x84, 0x49, 0xe0, 0xf8, 0xf7,
    0xff, 0xee, 0x53, 0xfc, 0xb6, 0x83, 0x20, 0x32, 0xdd, 0xa4, 0xaa, 0xd0, 0x0f, 0xed, 0x75, 0xd5,
    0x55, 0xd5, 0x57, 0xed, 0x75, 0xd5, 0x55, 0xd5, 0x57, 0xf6, 0x75, 0x7f, 0x64, 0x8e, 0xfb, 0x93,
    0x06, 0x0c, 0x37, 0x4a, 0xfe, 0x5f, 0xb5, 0xfe, 0xfd, 0x95, 0x3d, 0x9a, 0xb0, 0xd4, 0x01, 0x54,
    0x74, 0x56, 0xb7, 0xe9, 0xf9, 0x90, 0x40, 0x00, 0x40, 0x00, 0x79, 0x90, 0x40, 0x00, 0x40, 0x00,
    0x7f, 0xef, 0xff, 0xfe, 0xff, 0x6a, 0xd1, 0xce, 0xd9, 0x4f, 0x85, 0x58, 0x43, 0xff, 0xff, 0x4b,
    0xaf, 0x37, 0x3e, 0x51, 0x88, 0x79, 0x21, 0xbb, 0xc5, 0x1a, 0xb8, 0x3e, 0x73, 0x78, 0xaa, 0xa8,
    0xaa, 0xae, 0x73, 0x78, 0xaa, 0xa8, 0xaa, 0xaf, 0xda, 0x2a, 0xfd, 0xaf, 0xce, 0xbf, 0x1f, 0xbd,
    0x89, 0xfc, 0x32, 0x3b, 0x3f, 0x3f, 0xc8, 0xa5, 0xb9, 0x53, 0xfd, 0x9a, 0x2d, 0x4e, 0x21, 0xd8,
    0x32, 0x0f, 0x8f, 0xaf, 0xe9, 0x2a, 0xab, 0x2a, 0xab, 0xaf, 0xe9, 0x2a, 0xab, 0x2a, 0xab, 0xee,
    0x4a, 0xbe, 0xe7, 0xff, 0xff, 0xe0, 0x03, 0xe6, 0x5f, 0xff, 0x34, 0x4f, 0x7b, 0xb3, 0x50, 0xb3,
    0x67, 0xc1, 0x21, 0xe5, 0x56, 0x22, 0x26, 0x00, 0x01, 0x40, 0xf1, 0x71, 0x67, 0xff, 0xe7, 0xff,
    0xf1, 0x71, 0x67, 0xff, 0xe7, 0xff, 0xfb, 0x19, 0xff, 0xb1, 0x51, 0xcf, 0xc9, 0xca, 0x7f, 0xff,
    0xf1, 0xa5, 0x02, 0xd6, 0x15, 0x85, 0xd5, 0x70, 0xa5, 0x12, 0x73, 0x1e, 0xf4, 0x16, 0x00, 0x15,
    0x1a, 0x4d, 0x89, 0x55, 0x55, 0x55, 0x55, 0x55, 0x89, 0x55, 0x55, 0x55, 0x55, 0x56, 0xed, 0x55,
    0x6e, 0xca, 0x39, 0xf9, 0x39, 0x4f, 0xdc, 0x78, 0xe4, 0x86, 0xd6, 0x44, 0x91, 0x0a, 0x6d, 0x0c,
    0x0c, 0x24, 0xc2, 0x78, 0x00, 0x00, 0x1e, 0x82, 0x74, 0x9a, 0xb6, 0xb5, 0x55, 0xb5, 0x55, 0x9a,
    0xb6, 0xb5, 0x55, 0xb5, 0x55, 0xcb, 0x2d, 0x5c, 0xb1, 0x47, 0x3f, 0x27, 0x29, 0xe1, 0x9e, 0x08,
    0x0f, 0x9e, 0x1f, 0xee, 0x25, 0x40, 0xf0, 0xb8, 0x01, 0x62, 0x2a, 0x90, 0x3b, 0x0a, 0x74, 0x48,
    0x10, 0x61, 0x17, 0xff, 0xf7, 0xff, 0xf0, 0x61, 0x17, 0xff, 0xf7, 0xff, 0xf6, 0x9d, 0xff, 0x69,
    0xa8, 0xe7, 0xe4, 0xe5, 0x35, 0xe5, 0x92, 0x61, 0xe4, 0x2e, 0xbd, 0x50, 0x06, 0x21, 0x07, 0x08,
    0x00, 0x02, 0x2a, 0x28, 0xc2, 0x87, 0x09, 0x71, 0xab, 0x1f, 0x2a, 0xab, 0x2a, 0xa9, 0xab, 0x1f,
    0x2a, 0xab, 0x2a, 0xaa, 0x6f, 0xca, 0xa6, 0xf5, 0x1c, 0xfc, 0x9c, 0xa5, 0x94, 0x2b, 0x4c, 0x39,
    0x03, 0x83, 0x9d, 0xec, 0x81, 0x80, 0x00, 0x01, 0x10, 0x0e, 0x8d, 0x28, 0x83, 0x51, 0x3b, 0xa9,
    0x50, 0xea, 0xaa, 0xea, 0xaa, 0xa9, 0x50, 0xea, 0xaa, 0xea, 0xaa, 0xc0, 0x1a, 0xac, 0x00, 0xa3,
    0x9f, 0x93, 0x94, 0x84, 0xc4, 0x74, 0x46, 0x1c, 0x37, 0x82, 0x9e, 0x08, 0xc4, 0x0b, 0x21, 0x0b,
    0x00, 0x03, 0x19, 0xd7, 0xc0, 0x25, 0x33, 0xb4, 0x0d, 0xff, 0xfd, 0xff, 0xf3, 0xb4, 0x0d, 0xff,
    0xfd, 0xff, 0xf6, 0x1f, 0x7f, 0x61, 0xd4, 0x73, 0xf2, 0x72, 0x8a, 0x77, 0x6f, 0xb8, 0x8d, 0x82,
    0x4a, 0x3c, 0x90, 0x69, 0x88, 0xcc, 0x57, 0x40, 0x46, 0x9a, 0x73, 0xef, 0xc3, 0xa2, 0x4a, 0x95,
    0xd5, 0x55, 0xd5, 0x54, 0x4a, 0x95, 0xd5, 0x55, 0xd5, 0x54, 0x84, 0xf5, 0x48, 0x4a, 0x8e, 0x7e,
    0x4e, 0x50, 0x97, 0x0a, 0x68, 0x08, 0xf8, 0x00, 0xc6, 0x3a, 0x01, 0x32, 0xed, 0x94, 0xc4, 0x1c,
    0x1a, 0x2f, 0x9b, 0xb0, 0x3e, 0xc4, 0x56, 0xfd, 0x55, 0x3d, 0x55, 0x04, 0x56, 0xfd, 0x55, 0x3d,
    0x55, 0x08, 0x6f, 0x50, 0x86, 0x51, 0xcf, 0xc9, 0xca, 0x00, 0x00, 0xec, 0x80, 0x00, 0x00, 0x00,
    0xcb, 0xc0, 0x00, 0xb5, 0xd4, 0x2f, 0x86, 0x77, 0xff, 0xf6, 0xb6, 0x00, 0x00, 0x00, 0x07, 0xff,
    0xff, 0xff, 0xf8, 0x00, 0x07, 0xff, 0xff, 0xff, 0xf8, 0x01, 0xff, 0x80, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
];
// GOLDEN_MULTI_SEG: version=10 num_bones=11 num_samples=25
const GOLDEN_MULTI_SEG_FRAMES: &[GoldenFrame] = &[
    (
        0,
        &[
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [5.00000000f32, -3.00000000f32, 12.00000000f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [70.00016785f32, -28.00000000f32, 0.00000000f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [90.00017548f32, -36.00000000f32, 0.00000000f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
        ],
        &[
            [0.00000000f32, 0.00000000f32, 0.00000000f32, 1.00000000f32],
            [-0.03628265f32, 0.17771885f32, -0.07683359f32, 0.98040622f32],
            [-0.01961059f32, 0.07569919f32, -0.03569176f32, 0.99629873f32],
            [0.00780945f32, -0.02490103f32, 0.01268288f32, 0.99957895f32],
            [0.04490769f32, -0.12202043f32, 0.06659351f32, 0.98927236f32],
            [0.09032254f32, -0.21381001f32, 0.12413707f32, 0.96473682f32],
            [0.02041698f32, 0.13622713f32, 0.21938546f32, 0.96586508f32],
            [-0.03870013f32, -0.35368657f32, 0.19585937f32, 0.91380918f32],
            [-0.03197062f32, -0.56118006f32, 0.11550143f32, 0.81897146f32],
            [-0.01493001f32, -0.27802110f32, 0.27593333f32, 0.91996855f32],
            [0.00634322f32, 0.39340276f32, 0.26166916f32, 0.88131905f32],
        ],
    ),
    (
        5,
        &[
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [5.00000000f32, -3.00000000f32, 12.00000000f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [88.50415039f32, -24.87502861f32, 14.99986267f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [108.50415039f32, -32.87503052f32, 14.99986267f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
        ],
        &[
            [0.00000000f32, 0.00000000f32, 0.00000000f32, 1.00000000f32],
            [-0.03628265f32, 0.17771885f32, -0.07683359f32, 0.98040622f32],
            [-0.01961059f32, 0.07569919f32, -0.03569176f32, 0.99629873f32],
            [0.00780945f32, -0.02490103f32, 0.01268288f32, 0.99957895f32],
            [0.04490769f32, -0.12202043f32, 0.06659351f32, 0.98927236f32],
            [0.09032254f32, -0.21381001f32, 0.12413707f32, 0.96473682f32],
            [-0.07363509f32, -0.39841825f32, 0.10643108f32, 0.90802711f32],
            [-0.07169902f32, -0.46709234f32, 0.09783420f32, 0.87584960f32],
            [-0.01074257f32, -0.07131007f32, 0.22570780f32, 0.97152221f32],
            [0.05054760f32, 0.49430364f32, 0.12628183f32, 0.85858124f32],
            [0.03570691f32, 0.62982053f32, 0.05154580f32, 0.77420551f32],
        ],
    ),
    (
        15,
        &[
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [5.00000000f32, -3.00000000f32, 12.00000000f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [84.96195984f32, -18.62508583f32, 44.99958801f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [104.96195984f32, -26.62508583f32, 44.99958801f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
        ],
        &[
            [0.00000000f32, 0.00000000f32, 0.00000000f32, 1.00000000f32],
            [-0.03628265f32, 0.17771885f32, -0.07683359f32, 0.98040622f32],
            [-0.01961059f32, 0.07569919f32, -0.03569176f32, 0.99629873f32],
            [0.00780945f32, -0.02490103f32, 0.01268288f32, 0.99957895f32],
            [0.04490769f32, -0.12202043f32, 0.06659351f32, 0.98927236f32],
            [0.09032254f32, -0.21381001f32, 0.12413707f32, 0.96473682f32],
            [0.10519180f32, 0.21032995f32, -0.10477261f32, 0.96629119f32],
            [0.22621834f32, 0.46500993f32, -0.18604630f32, 0.83545065f32],
            [0.16620153f32, 0.31959361f32, -0.14971344f32, 0.92077297f32],
            [
                -0.11449438f32,
                -0.21055216f32,
                -0.13862413f32,
                0.96090704f32,
            ],
            [
                -0.28894085f32,
                -0.57537013f32,
                -0.26905555f32,
                0.71629012f32,
            ],
        ],
    ),
    (
        16,
        &[
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [5.00000000f32, -3.00000000f32, 12.00000000f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [81.43181610f32, -18.00000000f32, 48.00000000f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [101.43181610f32, -26.00000000f32, 48.00000000f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
        ],
        &[
            [0.00000000f32, 0.00000000f32, 0.00000000f32, 1.00000000f32],
            [-0.03628265f32, 0.17771885f32, -0.07683359f32, 0.98040622f32],
            [-0.01961059f32, 0.07569919f32, -0.03569176f32, 0.99629873f32],
            [0.00780945f32, -0.02490103f32, 0.01268288f32, 0.99957895f32],
            [0.04490769f32, -0.12202043f32, 0.06659351f32, 0.98927236f32],
            [0.09032254f32, -0.21381001f32, 0.12413707f32, 0.96473682f32],
            [-0.04335075f32, -0.12670791f32, 0.04324773f32, 0.99004823f32],
            [0.23739982f32, 0.45138687f32, -0.20895597f32, 0.83440310f32],
            [0.11316401f32, 0.19715965f32, -0.15860333f32, 0.96081579f32],
            [
                -0.19410992f32,
                -0.33377391f32,
                -0.20024531f32,
                0.90045440f32,
            ],
            [
                -0.31572628f32,
                -0.57221991f32,
                -0.30301332f32,
                0.69358790f32,
            ],
        ],
    ),
    (
        20,
        &[
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [5.00000000f32, -3.00000000f32, 12.00000000f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [65.23598480f32, -15.49988556f32, 60.00054932f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [85.23598480f32, -23.49988556f32, 60.00054932f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
        ],
        &[
            [0.00000000f32, 0.00000000f32, 0.00000000f32, 1.00000000f32],
            [-0.03628265f32, 0.17771885f32, -0.07683359f32, 0.98040622f32],
            [-0.01961059f32, 0.07569919f32, -0.03569176f32, 0.99629873f32],
            [0.00780945f32, -0.02490103f32, 0.01268288f32, 0.99957895f32],
            [0.04490769f32, -0.12202043f32, 0.06659351f32, 0.98927236f32],
            [0.09032254f32, -0.21381001f32, 0.12413707f32, 0.96473682f32],
            [-0.04335075f32, -0.12670791f32, 0.04324773f32, 0.99004823f32],
            [0.10218611f32, 0.14845365f32, -0.23063518f32, 0.95620441f32],
            [
                -0.21675277f32,
                -0.30437714f32,
                -0.27911064f32,
                0.88457340f32,
            ],
            [
                -0.35232258f32,
                -0.49806967f32,
                -0.35698813f32,
                0.70735770f32,
            ],
            [
                -0.20772520f32,
                -0.26019645f32,
                -0.31914711f32,
                0.88729542f32,
            ],
        ],
    ),
    (
        24,
        &[
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [5.00000000f32, -3.00000000f32, 12.00000000f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [51.07993698f32, -13.00000000f32, 72.00000000f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [71.07994080f32, -21.00000000f32, 72.00000000f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
        ],
        &[
            [0.00000000f32, 0.00000000f32, 0.00000000f32, 1.00000000f32],
            [-0.03628265f32, 0.17771885f32, -0.07683359f32, 0.98040622f32],
            [-0.01961059f32, 0.07569919f32, -0.03569176f32, 0.99629873f32],
            [0.00780945f32, -0.02490103f32, 0.01268288f32, 0.99957895f32],
            [0.04490769f32, -0.12202043f32, 0.06659351f32, 0.98927236f32],
            [0.09032254f32, -0.21381001f32, 0.12413707f32, 0.96473682f32],
            [-0.04335075f32, -0.12670791f32, 0.04324773f32, 0.99004823f32],
            [
                -0.20936719f32,
                -0.28772241f32,
                -0.28407151f32,
                0.89032835f32,
            ],
            [
                -0.33425826f32,
                -0.45188797f32,
                -0.35220525f32,
                0.74834496f32,
            ],
            [
                -0.17805502f32,
                -0.21405348f32,
                -0.32805225f32,
                0.90269554f32,
            ],
            [0.25829798f32, 0.29679555f32, -0.36762530f32, 0.84264237f32],
        ],
    ),
];
const GOLDEN_STRIPPED_CLIP: &[u8] = &[
    0x7e, 0x03, 0x00, 0x00, 0x18, 0xa7, 0x7d, 0xfd, 0x11, 0xac, 0x11, 0xac, 0x0a, 0x00, 0x00, 0x0c,
    0x08, 0x00, 0x00, 0x00, 0x19, 0x00, 0x00, 0x00, 0x00, 0x00, 0xf0, 0x41, 0x3e, 0x06, 0x00, 0x00,
    0x01, 0x00, 0x00, 0x00, 0x0b, 0x00, 0x00, 0x00, 0x05, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0xff, 0xff, 0xff, 0xff, 0x34, 0x00, 0x00, 0x00, 0x48, 0x00, 0x00, 0x00, 0x50, 0x00, 0x00, 0x00,
    0x74, 0x00, 0x00, 0x00, 0x44, 0x01, 0x00, 0x00, 0xb4, 0x00, 0x00, 0x00, 0x90, 0x00, 0x00, 0x00,
    0x34, 0x01, 0x00, 0x00, 0x80, 0xaa, 0x51, 0xab, 0x00, 0x00, 0xaa, 0x16, 0x00, 0x00, 0x22, 0x06,
    0x4e, 0x11, 0xaa, 0x3d, 0x70, 0xe6, 0x27, 0xbd, 0xfb, 0x41, 0x4d, 0xbe, 0xc3, 0x98, 0x79, 0x3e,
    0x5a, 0x3e, 0xec, 0x3d, 0x09, 0xc2, 0xca, 0xbd, 0x00, 0x00, 0xa0, 0x40, 0x00, 0x00, 0x40, 0xc0,
    0x00, 0x00, 0x40, 0x41, 0x21, 0xdf, 0x11, 0xbe, 0xd3, 0x73, 0x27, 0xbe, 0x41, 0xd0, 0x2a, 0xbe,
    0x0c, 0x69, 0x14, 0xbe, 0x3e, 0x18, 0x84, 0xbe, 0xa1, 0xfd, 0xa0, 0xbe, 0xa9, 0xc2, 0xc1, 0xbe,
    0xbe, 0x2d, 0xe4, 0xbe, 0x15, 0x88, 0x22, 0xbe, 0x8f, 0x57, 0x37, 0xbe, 0xba, 0x4d, 0x74, 0xbe,
    0x6c, 0xa8, 0x80, 0xbe, 0xe5, 0x4c, 0x73, 0x3e, 0xa9, 0x8b, 0xaa, 0x3e, 0x32, 0x6c, 0xc5, 0x3e,
    0x9e, 0xa3, 0xc2, 0x3e, 0x08, 0x8a, 0x09, 0x3f, 0x1e, 0x9a, 0x28, 0x3f, 0x8a, 0xe6, 0x39, 0x3f,
    0x87, 0xca, 0x50, 0x3f, 0x7a, 0xd3, 0x82, 0x3e, 0x1f, 0xba, 0x82, 0x3e, 0xcd, 0x41, 0xbc, 0x3e,
    0x9b, 0x85, 0xd1, 0x3e, 0xe7, 0xe0, 0x89, 0xbe, 0xbd, 0xe7, 0x01, 0xbf, 0x49, 0x65, 0x8c, 0xbe,
    0xe9, 0x6c, 0x09, 0x3f, 0x72, 0xc7, 0x73, 0x3f, 0x47, 0x46, 0xb0, 0x3e, 0xb8, 0x0f, 0xa0, 0x40,
    0x00, 0x00, 0x40, 0xc1, 0x33, 0x33, 0x33, 0x3f, 0x13, 0xec, 0x47, 0x42, 0x00, 0x00, 0x70, 0x41,
    0x00, 0x00, 0x90, 0x42, 0xee, 0x03, 0xc8, 0x41, 0x00, 0x00, 0xa0, 0xc1, 0x33, 0x33, 0x33, 0x3f,
    0x13, 0xec, 0x47, 0x42, 0x00, 0x00, 0x70, 0x41, 0x00, 0x00, 0x90, 0x42, 0xf7, 0x01, 0x34, 0x42,
    0x00, 0x00, 0xe0, 0xc1, 0x33, 0x33, 0x33, 0x3f, 0x13, 0xec, 0x47, 0x42, 0x00, 0x00, 0x70, 0x41,
    0x00, 0x00, 0x90, 0x42, 0x0c, 0x0b, 0x0c, 0x0c, 0x0d, 0x00, 0x00, 0x00, 0x10, 0x10, 0x10, 0x00,
    0xc7, 0x5c, 0x3c, 0xff, 0xfb, 0xe3, 0xff, 0xff, 0xfc, 0x88, 0xea, 0xef, 0xff, 0xa3, 0x72, 0x76,
    0xff, 0xfa, 0xd5, 0x40, 0x0b, 0xff, 0xfd, 0x28, 0x70, 0x00, 0x00, 0x00, 0x0d, 0x28, 0x70, 0x00,
    0x00, 0x00, 0x0d, 0x28, 0x70, 0x00, 0x00, 0x00, 0x0e, 0xb4, 0xf2, 0x3d, 0x43, 0xbe, 0x9d, 0xd7,
    0xb5, 0xb9, 0x9c, 0x71, 0x7a, 0xb1, 0x29, 0x8b, 0x3e, 0x3b, 0xa8, 0x28, 0x20, 0x3d, 0x2f, 0xee,
    0x08, 0x15, 0x55, 0x15, 0x55, 0xee, 0x08, 0x15, 0x55, 0x15, 0x55, 0xee, 0x08, 0x15, 0x55, 0x15,
    0x55, 0xfe, 0xef, 0xff, 0xad, 0xba, 0xa7, 0x7d, 0x38, 0x1a, 0x41, 0x22, 0xa6, 0x5d, 0x85, 0x70,
    0x00, 0x4b, 0x1a, 0x9a, 0x4c, 0x1f, 0xd5, 0x7f, 0xd6, 0xd2, 0xaa, 0xb2, 0xaa, 0xbf, 0xd6, 0xd2,
    0xaa, 0xb2, 0xaa, 0xbf, 0xd6, 0xd2, 0xaa, 0xb2, 0xaa, 0xbf, 0x9c, 0xeb, 0x09, 0x43, 0x7e, 0xef,
    0x7b, 0x08, 0x0f, 0x78, 0x91, 0xc9, 0x68, 0x00, 0x06, 0x53, 0xeb, 0xb9, 0x0d, 0xcb, 0x5b, 0x4d,
    0xff, 0x05, 0x40, 0x00, 0x40, 0x00, 0xff, 0x05, 0x40, 0x00, 0x40, 0x00, 0xff, 0x05, 0x40, 0x00,
    0x40, 0x00, 0xeb, 0x7d, 0x4d, 0x8a, 0x46, 0x36, 0xb3, 0xaa, 0x38, 0x7a, 0x02, 0x63, 0xca, 0x02,
    0x90, 0xfb, 0xbb, 0xec, 0x5b, 0x25, 0xd7, 0x84, 0x5f, 0xa8, 0x64, 0xaa, 0xa4, 0xaa, 0xaf, 0xa8,
    0x64, 0xaa, 0xa4, 0xaa, 0xaf, 0xa8, 0x64, 0xaa, 0xa4, 0xaa, 0xab, 0x76, 0x98, 0x67, 0x31, 0x2d,
    0xa4, 0x25, 0xad, 0x00, 0x00, 0x1e, 0x2b, 0x21, 0x70, 0x2c, 0xe3, 0x5c, 0xe1, 0x93, 0x59, 0x2f,
    0x26, 0xe7, 0x90, 0x60, 0x00, 0x60, 0x00, 0xe7, 0x90, 0x60, 0x00, 0x60, 0x00, 0xe7, 0x90, 0x60,
    0x00, 0x60, 0x00, 0x6f, 0xc5, 0x54, 0x51, 0x20, 0x8a, 0x06, 0x8c, 0xe0, 0x74, 0x91, 0x9a, 0x35,
    0xbd, 0x3d, 0x06, 0xa7, 0x6f, 0x6e, 0x3e, 0x72, 0x62, 0xfc, 0x93, 0x67, 0x55, 0x57, 0x55, 0x5c,
    0x93, 0x67, 0x55, 0x57, 0x55, 0x5c, 0x93, 0x67, 0x55, 0x57, 0x55, 0x50, 0x59, 0x02, 0x80, 0xaf,
    0x1a, 0x44, 0x70, 0x2a, 0xc6, 0x8c, 0xf9, 0x94, 0xef, 0xff, 0xff, 0xf8, 0x00, 0x79, 0x8b, 0xa0,
    0xa0, 0x2e, 0x78, 0x90, 0x9f, 0xff, 0x9f, 0xff, 0x78, 0x90, 0x9f, 0xff, 0x9f, 0xff, 0x78, 0x90,
    0x9f, 0xff, 0x9f, 0xff, 0x00, 0x00, 0x00, 0x02, 0xc3, 0x4c, 0x78, 0x82, 0xbd, 0x95, 0xdf, 0x20,
    0xed, 0x22, 0x3b, 0x20, 0xdc, 0x26, 0xf0, 0x74, 0xcc, 0x09, 0x96, 0x37, 0x6a, 0xaa, 0xaa, 0xaa,
    0xa6, 0x37, 0x6a, 0xaa, 0xaa, 0xaa, 0xa6, 0x37, 0x6a, 0xaa, 0xaa, 0xaa, 0xa1, 0x41, 0x12, 0x90,
    0x22, 0x7b, 0xcf, 0x14, 0x2a, 0x75, 0xa7, 0x66, 0x83, 0xa2, 0x23, 0xb2, 0x0d, 0xc2, 0x4c, 0x66,
    0x6b, 0xa1, 0x89, 0x3c, 0x32, 0xbf, 0xff, 0xbf, 0xff, 0x3c, 0x32, 0xbf, 0xff, 0xbf, 0xff, 0x3c,
    0x32, 0xbf, 0xff, 0xbf, 0xff, 0x4e, 0x84, 0x09, 0x0f, 0xec, 0x47, 0x6a, 0x81, 0x17, 0xff, 0xff,
    0xf8, 0x00, 0x22, 0x3b, 0x20, 0xdc, 0x22, 0x3f, 0x57, 0x40, 0x12, 0xc1, 0xc6, 0x5d, 0x55, 0x5d,
    0x55, 0x51, 0xc6, 0x5d, 0x55, 0x5d, 0x55, 0x51, 0xc6, 0x5d, 0x55, 0x5d, 0x55, 0x59, 0xef, 0x7f,
    0x42, 0x05, 0xf4, 0x3c, 0x2c, 0x00, 0x77, 0xb7, 0xa8, 0x87, 0xd2, 0x23, 0xb2, 0x0d, 0xc2, 0x08,
    0x30, 0xb0, 0x20, 0x13, 0x07, 0x91, 0xea, 0xaa, 0xea, 0xaa, 0x07, 0x91, 0xea, 0xaa, 0xea, 0xaa,
    0x07, 0x91, 0xea, 0xaa, 0xea, 0xaa, 0xe9, 0x4b, 0xdd, 0x2c, 0x9f, 0xff, 0xe6, 0x03, 0x4d, 0xe8,
    0xe6, 0x49, 0x8e, 0x22, 0x3b, 0x20, 0xdc, 0x20, 0x00, 0x04, 0xc2, 0x0b, 0x10, 0x00, 0x0f, 0xff,
    0xff, 0xff, 0xf0, 0x00, 0x0f, 0xff, 0xff, 0xff, 0xf0, 0x00, 0x0f, 0xff, 0xff, 0xff, 0xf0, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
];
// GOLDEN_STRIPPED: version=10 num_bones=8 num_samples=25
const GOLDEN_STRIPPED_FRAMES: &[GoldenFrame] = &[
    (
        0,
        &[
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [5.00000000f32, -3.00000000f32, 12.00000000f32],
            [46.10516739f32, -12.00000000f32, 0.69999999f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [66.10516357f32, -20.00000000f32, 0.69999999f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [86.10516357f32, -28.00000000f32, 0.69999999f32],
        ],
        &[
            [0.00000000f32, 0.00000000f32, 0.00000000f32, 1.00000000f32],
            [0.08304082f32, -0.20044701f32, 0.11535330f32, 0.96933937f32],
            [-0.04099125f32, 0.24374680f32, -0.09900291f32, 0.96390128f32],
            [0.04257783f32, 0.15291980f32, 0.09679745f32, 0.98256445f32],
            [0.08397599f32, 0.34416661f32, 0.07628129f32, 0.93202925f32],
            [0.05173866f32, 0.22821411f32, 0.12911177f32, 0.96362418f32],
            [-0.03965840f32, -0.19451144f32, 0.15793750f32, 0.96728915f32],
            [-0.07916957f32, -0.50686103f32, 0.07007593f32, 0.85551935f32],
        ],
    ),
    (
        4,
        &[
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [5.00000000f32, -3.00000000f32, 12.00000000f32],
            [54.48063278f32, -9.49988556f32, 12.70054913f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [74.48063660f32, -17.49988556f32, 12.70054913f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [94.48063660f32, -25.49988556f32, 12.70054913f32],
        ],
        &[
            [0.00000000f32, 0.00000000f32, 0.00000000f32, 1.00000000f32],
            [0.08304082f32, -0.20044701f32, 0.11535330f32, 0.96933937f32],
            [-0.04099125f32, 0.24374680f32, -0.09900291f32, 0.96390128f32],
            [0.09415893f32, 0.27926499f32, 0.01468173f32, 0.95547354f32],
            [0.05826554f32, 0.17589661f32, 0.04484886f32, 0.98165882f32],
            [-0.05814774f32, -0.18195455f32, 0.05404747f32, 0.98009712f32],
            [
                -0.12877889f32,
                -0.44566149f32,
                -0.01114781f32,
                0.88582027f32,
            ],
            [-0.09463643f32, -0.32712752f32, 0.04149401f32, 0.93931347f32],
        ],
    ),
    (
        8,
        &[
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [5.00000000f32, -3.00000000f32, 12.00000000f32],
            [52.06301880f32, -7.00000000f32, 24.70000076f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [72.06301880f32, -15.00000000f32, 24.70000076f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [92.06301880f32, -23.00000000f32, 24.70000076f32],
        ],
        &[
            [0.00000000f32, 0.00000000f32, 0.00000000f32, 1.00000000f32],
            [0.08304082f32, -0.20044701f32, 0.11535330f32, 0.96933937f32],
            [-0.04099125f32, 0.24374680f32, -0.09900291f32, 0.96390128f32],
            [0.05207399f32, 0.12560543f32, -0.03235083f32, 0.99018425f32],
            [
                -0.06941599f32,
                -0.15690641f32,
                -0.04143873f32,
                0.98429906f32,
            ],
            [
                -0.15538381f32,
                -0.36652470f32,
                -0.08956200f32,
                0.91295910f32,
            ],
            [
                -0.10752325f32,
                -0.25389180f32,
                -0.06987233f32,
                0.95869476f32,
            ],
            [0.08230547f32, 0.17444751f32, -0.06277914f32, 0.97921032f32],
        ],
    ),
    (
        15,
        &[
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [5.00000000f32, -3.00000000f32, 12.00000000f32],
            [28.54047775f32, -2.62508583f32, 45.69958878f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [48.54047775f32, -10.62508583f32, 45.69958878f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [68.54048157f32, -18.62508583f32, 45.69958878f32],
        ],
        &[
            [0.00000000f32, 0.00000000f32, 0.00000000f32, 1.00000000f32],
            [0.08304082f32, -0.20044701f32, 0.11535330f32, 0.96933937f32],
            [-0.04099125f32, 0.24374680f32, -0.09900291f32, 0.96390128f32],
            [
                -0.13728882f32,
                -0.25274947f32,
                -0.14780259f32,
                0.94626838f32,
            ],
            [
                -0.12935565f32,
                -0.22306091f32,
                -0.16844273f32,
                0.95138741f32,
            ],
            [0.04571232f32, 0.07322600f32, -0.17850833f32, 0.98014444f32],
            [0.23522258f32, 0.36992884f32, -0.25128496f32, 0.86294776f32],
            [0.24045709f32, 0.35623181f32, -0.27227676f32, 0.86089760f32],
        ],
    ),
    (
        16,
        &[
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [5.00000000f32, -3.00000000f32, 12.00000000f32],
            [24.42061996f32, -2.00000000f32, 48.70000076f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [44.42061996f32, -10.00000000f32, 48.70000076f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [64.42062378f32, -18.00000000f32, 48.70000076f32],
        ],
        &[
            [0.00000000f32, 0.00000000f32, 0.00000000f32, 1.00000000f32],
            [0.08304082f32, -0.20044701f32, 0.11535330f32, 0.96933937f32],
            [-0.04099125f32, 0.24374680f32, -0.09900291f32, 0.96390128f32],
            [
                -0.14245273f32,
                -0.25799745f32,
                -0.15597673f32,
                0.94277030f32,
            ],
            [
                -0.09485810f32,
                -0.15935639f32,
                -0.16819327f32,
                0.96815217f32,
            ],
            [0.10239752f32, 0.16135994f32, -0.19601735f32, 0.96179777f32],
            [-0.04327892f32, -0.12679453f32, 0.04331524f32, 0.99003738f32],
            [0.19635031f32, 0.27822334f32, -0.26777932f32, 0.90129495f32],
        ],
    ),
    (
        21,
        &[
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [5.00000000f32, -3.00000000f32, 12.00000000f32],
            [8.51241589f32, 1.12508583f32, 63.70040894f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [28.51241684f32, -6.87491417f32, 63.70040894f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [48.51241302f32, -14.87491417f32, 63.70040894f32],
        ],
        &[
            [0.00000000f32, 0.00000000f32, 0.00000000f32, 1.00000000f32],
            [0.08304082f32, -0.20044701f32, 0.11535330f32, 0.96933937f32],
            [-0.04099125f32, 0.24374680f32, -0.09900291f32, 0.96390128f32],
            [
                -0.03233527f32,
                -0.05683750f32,
                -0.13506199f32,
                0.98867702f32,
            ],
            [0.12346946f32, 0.20934448f32, -0.17732216f32, 0.95367026f32],
            [0.20637195f32, 0.33241627f32, -0.22742817f32, 0.89173234f32],
            [-0.04327892f32, -0.12679453f32, 0.04331524f32, 0.99003738f32],
            [
                -0.17790073f32,
                -0.25423273f32,
                -0.26929003f32,
                0.91170162f32,
            ],
        ],
    ),
    (
        24,
        &[
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [5.00000000f32, -3.00000000f32, 12.00000000f32],
            [5.00191879f32, 3.00000000f32, 72.69999695f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [25.00191879f32, -5.00000000f32, 72.69999695f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [45.00191879f32, -13.00000000f32, 72.69999695f32],
        ],
        &[
            [0.00000000f32, 0.00000000f32, 0.00000000f32, 1.00000000f32],
            [0.08304082f32, -0.20044701f32, 0.11535330f32, 0.96933937f32],
            [-0.04099125f32, 0.24374680f32, -0.09900291f32, 0.96390128f32],
            [0.07408349f32, 0.14045581f32, -0.11423248f32, 0.98068076f32],
            [0.16956900f32, 0.31102738f32, -0.16594809f32, 0.92030948f32],
            [0.11802830f32, 0.20196900f32, -0.16710502f32, 0.95778590f32],
            [-0.04327892f32, -0.12679453f32, 0.04331524f32, 0.99003738f32],
            [
                -0.26929399f32,
                -0.43664172f32,
                -0.26677054f32,
                0.81587881f32,
            ],
        ],
    ),
];
const GOLDEN_DB_CLIP0: &[u8] = &[
    0x8f, 0x02, 0x00, 0x00, 0x0f, 0x4b, 0xa9, 0xe7, 0x11, 0xac, 0x11, 0xac, 0x0a, 0x00, 0x00, 0x0c,
    0x08, 0x00, 0x00, 0x00, 0x19, 0x00, 0x00, 0x00, 0x00, 0x00, 0xf0, 0x41, 0x3e, 0x07, 0x00, 0x00,
    0x01, 0x00, 0x00, 0x00, 0x0b, 0x00, 0x00, 0x00, 0x05, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x34, 0x00, 0x00, 0x00, 0x38, 0x00, 0x00, 0x00, 0x4c, 0x00, 0x00, 0x00, 0x54, 0x00, 0x00, 0x00,
    0x78, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x44, 0x01, 0x00, 0x00, 0xb4, 0x00, 0x00, 0x00,
    0x90, 0x00, 0x00, 0x00, 0x38, 0x01, 0x00, 0x00, 0x80, 0x08, 0x51, 0x88, 0x00, 0x00, 0xaa, 0x16,
    0x00, 0x00, 0x22, 0x06, 0xa4, 0xaf, 0x96, 0x3d, 0x93, 0xbe, 0x29, 0xbd, 0xd5, 0xc5, 0x3a, 0xbe,
    0xa3, 0x1d, 0x87, 0x3e, 0xa1, 0x65, 0xd4, 0x3d, 0xb4, 0x1b, 0xd7, 0xbd, 0x00, 0x00, 0xa0, 0x40,
    0x00, 0x00, 0x40, 0xc0, 0x00, 0x00, 0x40, 0x41, 0x16, 0x36, 0x0e, 0xbe, 0x0e, 0x11, 0x20, 0xbe,
    0x62, 0x2d, 0x1c, 0xbe, 0x38, 0x89, 0x00, 0xbe, 0x37, 0xbc, 0x84, 0xbe, 0xf7, 0x57, 0xa2, 0xbe,
    0xc5, 0xe2, 0xc3, 0xbe, 0xea, 0x23, 0xe7, 0xbe, 0xd3, 0x3a, 0x1b, 0xbe, 0xe4, 0xdf, 0x42, 0xbe,
    0xcc, 0xf1, 0x76, 0xbe, 0x76, 0xe3, 0x37, 0xbe, 0xd5, 0x92, 0x68, 0x3e, 0xe2, 0xfa, 0xa4, 0x3e,
    0xb0, 0x9a, 0xbe, 0x3e, 0x66, 0x91, 0x97, 0x3e, 0x1e, 0x4b, 0x0a, 0x3f, 0x8e, 0x0f, 0x29, 0x3f,
    0x4e, 0xc6, 0x3a, 0x3f, 0xd6, 0x67, 0x40, 0x3f, 0x98, 0x6a, 0x91, 0x3e, 0x8d, 0x62, 0x9c, 0x3e,
    0xe2, 0xd5, 0xc9, 0x3e, 0x9a, 0x86, 0xcb, 0x3e, 0xde, 0xf4, 0x83, 0xbe, 0xab, 0x6b, 0x03, 0xbf,
    0x59, 0x5c, 0x95, 0xbe, 0x60, 0x79, 0x02, 0x3f, 0xa8, 0x4e, 0x78, 0x3f, 0x4b, 0xf9, 0xdf, 0x3e,
    0x34, 0x11, 0xe3, 0x40, 0x00, 0x00, 0x40, 0xc1, 0x9a, 0x99, 0x99, 0x3e, 0xce, 0x6b, 0x3f, 0x42,
    0x00, 0x00, 0x70, 0x41, 0x00, 0x00, 0x90, 0x42, 0x4d, 0xc4, 0xd8, 0x41, 0x00, 0x00, 0xa0, 0xc1,
    0x9a, 0x99, 0x99, 0x3e, 0xce, 0x6b, 0x3f, 0x42, 0x00, 0x00, 0x70, 0x41, 0x00, 0x00, 0x90, 0x42,
    0x26, 0x62, 0x3c, 0x42, 0x00, 0x00, 0xe0, 0xc1, 0x9a, 0x99, 0x99, 0x3e, 0xce, 0x6b, 0x3f, 0x42,
    0x00, 0x00, 0x70, 0x41, 0x00, 0x00, 0x90, 0x42, 0x0c, 0x0b, 0x0c, 0x0c, 0x0d, 0x00, 0x00, 0x00,
    0x10, 0x10, 0x10, 0x00, 0xa9, 0x99, 0x0b, 0xff, 0xfb, 0x1d, 0xed, 0x3f, 0xfc, 0x9a, 0x7f, 0x17,
    0xa3, 0xb5, 0xb4, 0xb7, 0xff, 0xfb, 0x40, 0x44, 0x5b, 0xff, 0xfa, 0x20, 0xb0, 0x00, 0x00, 0x00,
    0x0a, 0x20, 0xb0, 0x00, 0x00, 0x00, 0x0a, 0x20, 0xb0, 0x00, 0x00, 0x00, 0x0f, 0x22, 0xf8, 0xac,
    0x2a, 0xb6, 0x9c, 0xe3, 0x8d, 0x32, 0x23, 0xe6, 0xfa, 0x29, 0x15, 0x07, 0xfd, 0x36, 0xab, 0x84,
    0x3b, 0xda, 0xe0, 0xe8, 0x96, 0x2a, 0xab, 0x2a, 0xab, 0xe8, 0x96, 0x2a, 0xab, 0x2a, 0xab, 0xe8,
    0x96, 0x2a, 0xab, 0x2a, 0xab, 0xe3, 0x2c, 0x88, 0x8a, 0x75, 0x6a, 0x95, 0xa9, 0xd8, 0x53, 0x80,
    0x74, 0x06, 0x04, 0xd1, 0x75, 0xb3, 0x5c, 0xbe, 0x69, 0xc9, 0x6a, 0xbf, 0xcc, 0x36, 0x00, 0x06,
    0x00, 0x0f, 0xcc, 0x36, 0x00, 0x06, 0x00, 0x0f, 0xcc, 0x36, 0x00, 0x06, 0x00, 0x0a, 0xa4, 0x88,
    0x67, 0x31, 0x25, 0x02, 0xdd, 0xc4, 0x80, 0x00, 0x3d, 0x32, 0x22, 0x14, 0x3a, 0x3a, 0xbd, 0xe5,
    0xeb, 0x83, 0xee, 0xbf, 0xeb, 0xa6, 0x75, 0x55, 0x75, 0x55, 0xeb, 0xa6, 0x75, 0x55, 0x75, 0x55,
    0xeb, 0xa6, 0x75, 0x55, 0x75, 0x55, 0x22, 0xf1, 0x4f, 0x28, 0x40, 0x2c, 0x11, 0xca, 0x4a, 0x65,
    0x36, 0x2a, 0x44, 0xff, 0xff, 0xff, 0x80, 0x07, 0xff, 0xfe, 0xda, 0x3f, 0x3a, 0x75, 0x39, 0xff,
    0xf9, 0xff, 0xfa, 0x75, 0x39, 0xff, 0xf9, 0xff, 0xfa, 0x75, 0x39, 0xff, 0xf9, 0xff, 0xf1, 0xce,
    0x1b, 0x70, 0x09, 0x8c, 0xf1, 0x08, 0x53, 0xf8, 0xb7, 0xa5, 0x04, 0x02, 0x38, 0xb7, 0x4c, 0x7c,
    0x43, 0x42, 0x2c, 0x62, 0xfd, 0x3b, 0x61, 0xd5, 0x55, 0xd5, 0x55, 0x3b, 0x61, 0xd5, 0x55, 0xd5,
    0x55, 0x3b, 0x61, 0xd5, 0x55, 0xd5, 0x55, 0xb6, 0xd8, 0xe7, 0x0f, 0xef, 0xff, 0xcf, 0x80, 0x07,
    0x3e, 0xf6, 0xb8, 0x6b, 0xa3, 0x8b, 0x74, 0xc7, 0xc0, 0x00, 0x09, 0x82, 0x00, 0x00, 0x00, 0x0f,
    0xff, 0xff, 0xff, 0xf0, 0x00, 0x0f, 0xff, 0xff, 0xff, 0xf0, 0x00, 0x0f, 0xff, 0xff, 0xff, 0xf0,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
];
const GOLDEN_DB_CLIP1: &[u8] = &[
    0xb4, 0x02, 0x00, 0x00, 0xf7, 0x44, 0x52, 0x81, 0x11, 0xac, 0x11, 0xac, 0x0a, 0x00, 0x00, 0x0c,
    0x08, 0x00, 0x00, 0x00, 0x15, 0x00, 0x00, 0x00, 0x00, 0x00, 0xf0, 0x41, 0x3e, 0x07, 0x00, 0x00,
    0x01, 0x00, 0x00, 0x00, 0x0b, 0x00, 0x00, 0x00, 0x05, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x34, 0x00, 0x00, 0x00, 0x38, 0x00, 0x00, 0x00, 0x4c, 0x00, 0x00, 0x00, 0x54, 0x00, 0x00, 0x00,
    0x78, 0x00, 0x00, 0x00, 0x18, 0x00, 0x00, 0x00, 0x41, 0x01, 0x00, 0x00, 0xb1, 0x00, 0x00, 0x00,
    0x90, 0x00, 0x00, 0x00, 0x38, 0x01, 0x00, 0x00, 0x00, 0xa8, 0x14, 0x94, 0x00, 0x00, 0xaa, 0x16,
    0x00, 0x00, 0x22, 0x06, 0x39, 0x58, 0xcd, 0x3d, 0x8c, 0x06, 0x20, 0xbd, 0xcd, 0xef, 0x6c, 0xbe,
    0x83, 0x45, 0x55, 0x3e, 0x31, 0x2a, 0x0b, 0x3e, 0xb3, 0x49, 0xb3, 0xbd, 0x00, 0x00, 0xa0, 0x40,
    0x00, 0x00, 0x40, 0xc0, 0x00, 0x00, 0x40, 0x41, 0x2c, 0x27, 0x14, 0xbe, 0x29, 0xd2, 0x33, 0xbe,
    0x62, 0x71, 0x41, 0xbe, 0x26, 0x53, 0x34, 0xbe, 0xf0, 0x8e, 0x83, 0xbe, 0x07, 0x31, 0x9d, 0xbe,
    0xe3, 0x08, 0xba, 0xbe, 0xd8, 0xc5, 0xdd, 0xbe, 0xe9, 0xc5, 0x27, 0xbe, 0x41, 0x6e, 0x42, 0xbe,
    0x58, 0xbd, 0x64, 0xbe, 0x06, 0xd1, 0x8e, 0xbe, 0x68, 0xcb, 0x81, 0x3e, 0x1e, 0xd5, 0xa9, 0x3e,
    0xbc, 0xf5, 0xcb, 0x3e, 0x0c, 0xc7, 0xdd, 0x3e, 0xb1, 0x22, 0x08, 0x3f, 0x42, 0x30, 0x20, 0x3f,
    0x1c, 0x70, 0x37, 0x3f, 0xde, 0x3a, 0x51, 0x3f, 0x53, 0x78, 0x22, 0x3e, 0x06, 0xf4, 0x42, 0x3e,
    0xf4, 0x4d, 0x83, 0x3e, 0xf3, 0xfc, 0xa4, 0x3e, 0xe2, 0x11, 0x73, 0xbe, 0x3d, 0x4d, 0xeb, 0xbe,
    0x10, 0x4a, 0x9b, 0xbe, 0xda, 0x0c, 0x06, 0x3f, 0xca, 0x0a, 0x64, 0x3f, 0xa6, 0x81, 0x88, 0x3e,
    0x7c, 0x11, 0xa3, 0x40, 0x00, 0x00, 0x40, 0xc1, 0x33, 0x33, 0xb3, 0x3f, 0xe6, 0x92, 0x47, 0x42,
    0x00, 0x00, 0x70, 0x41, 0x00, 0x00, 0x70, 0x42, 0x5f, 0xc4, 0xc8, 0x41, 0x00, 0x00, 0xa0, 0xc1,
    0x33, 0x33, 0xb3, 0x3f, 0xe6, 0x92, 0x47, 0x42, 0x00, 0x00, 0x70, 0x41, 0x00, 0x00, 0x70, 0x42,
    0x30, 0x62, 0x34, 0x42, 0x00, 0x00, 0xe0, 0xc1, 0x33, 0x33, 0xb3, 0x3f, 0xe6, 0x92, 0x47, 0x42,
    0x00, 0x00, 0x70, 0x41, 0x00, 0x00, 0x70, 0x42, 0x0c, 0x0b, 0x0c, 0x0c, 0x0c, 0x00, 0x00, 0x00,
    0x10, 0x10, 0x10, 0x00, 0xf3, 0x6f, 0xad, 0xff, 0xfc, 0xff, 0xd0, 0xff, 0xfb, 0x73, 0xb8, 0x7f,
    0xff, 0x8c, 0x18, 0x4e, 0xe2, 0x91, 0x79, 0x84, 0x4f, 0xff, 0xff, 0x17, 0x80, 0x00, 0x00, 0x00,
    0x7f, 0x17, 0x80, 0x00, 0x00, 0x00, 0x7f, 0x17, 0x80, 0x00, 0x00, 0x00, 0x7a, 0x27, 0x2a, 0xd3,
    0x64, 0x04, 0x75, 0x97, 0x6c, 0x62, 0xc2, 0xf9, 0xe2, 0x80, 0x30, 0x44, 0x1e, 0x7d, 0xa8, 0x5e,
    0x0f, 0x63, 0x3d, 0x1a, 0xc9, 0x99, 0x89, 0x99, 0xbd, 0x1a, 0xc9, 0x99, 0x89, 0x99, 0xbd, 0x1a,
    0xc9, 0x99, 0x89, 0x99, 0xae, 0xe6, 0x8e, 0x60, 0x80, 0xdb, 0x15, 0x16, 0x68, 0x00, 0x00, 0x08,
    0x73, 0x65, 0x46, 0x99, 0xed, 0x49, 0x73, 0x59, 0x5e, 0xfd, 0x1a, 0xcd, 0x88, 0x00, 0x08, 0x00,
    0x1a, 0xcd, 0x88, 0x00, 0x08, 0x00, 0x1a, 0xcd, 0x88, 0x00, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x72, 0x0e, 0x50, 0x75, 0xb8, 0x0b, 0x73, 0x11, 0x0f, 0xff, 0xff, 0xf0, 0x00, 0xd9, 0xbd,
    0x63, 0x12, 0xd4, 0x70, 0x48, 0xcc, 0xc8, 0xcc, 0xc4, 0x70, 0x48, 0xcc, 0xc8, 0xcc, 0xc4, 0x70,
    0x48, 0xcc, 0xc8, 0xcc, 0xc1, 0xbe, 0x16, 0xc1, 0x72, 0x90, 0x30, 0xa4, 0x97, 0x7a, 0x97, 0x7d,
    0x00, 0x07, 0x7f, 0xfa, 0x58, 0x78, 0xc0, 0xa4, 0x76, 0x1b, 0x60, 0xf5, 0xa5, 0x33, 0x35, 0x33,
    0x30, 0xf5, 0xa5, 0x33, 0x35, 0x33, 0x30, 0xf5, 0xa5, 0x33, 0x35, 0x33, 0x34, 0x92, 0xbd, 0xf3,
    0x35, 0xfa, 0xee, 0xa0, 0x70, 0xfb, 0xf3, 0xdc, 0xca, 0x0d, 0x39, 0xd7, 0xff, 0xff, 0xc3, 0x04,
    0x82, 0xd2, 0x08, 0x01, 0x47, 0x33, 0x33, 0x33, 0x30, 0x01, 0x47, 0x33, 0x33, 0x33, 0x30, 0x01,
    0x47, 0x33, 0x33, 0x33, 0x33, 0x79, 0xb2, 0x16, 0x3d, 0x7f, 0x77, 0xff, 0x5f, 0x76, 0xc3, 0x88,
    0x6e, 0x9e, 0x9c, 0xeb, 0xff, 0xff, 0xe0, 0x14, 0x00, 0x0b, 0xea, 0x09, 0x8f, 0xcc, 0xcd, 0xcc,
    0xcc, 0x09, 0x8f, 0xcc, 0xcd, 0xcc, 0xcc, 0x09, 0x8f, 0xcc, 0xcd, 0xcc, 0xcd, 0xff, 0xff, 0x0f,
    0x6c, 0xbb, 0x6f, 0x97, 0xda, 0xa6, 0xc6, 0x71, 0x6b, 0xc3, 0x4e, 0x75, 0xff, 0xff, 0xf1, 0xcf,
    0x0c, 0xab, 0x49, 0x1c, 0xa8, 0xff, 0xff, 0xff, 0xff, 0x1c, 0xa8, 0xff, 0xff, 0xff, 0xff, 0x1c,
    0xa8, 0xff, 0xff, 0xff, 0xff, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00,
];
const GOLDEN_DB_SPLIT_HDR: &[u8] = &[
    0x60, 0x00, 0x00, 0x00, 0x1b, 0xfd, 0x3c, 0x5a, 0x01, 0xdb, 0x11, 0xac, 0x0a, 0x00, 0x00, 0x00,
    0x01, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x02, 0x00, 0x00, 0x00,
    0x02, 0x00, 0x00, 0x00, 0x48, 0x00, 0x00, 0x00, 0x50, 0x02, 0x00, 0x00, 0x1a, 0x03, 0x00, 0x00,
    0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x26, 0x5b, 0x22, 0x04, 0xfc, 0xc8, 0x69, 0x42,
    0x4f, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x1a, 0x03, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x0f, 0x4b, 0xa9, 0xe7, 0x00, 0x00, 0x00, 0x00, 0xf7, 0x44, 0x52, 0x81, 0x18, 0x00, 0x00, 0x00,
];
const GOLDEN_DB_EXT_BULK: &[u8] = &[
    0x00, 0x00, 0x00, 0x00, 0x4f, 0x02, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x0f, 0x4b, 0xa9, 0xe7,
    0x00, 0x82, 0x84, 0x22, 0x34, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x08, 0x00, 0x00, 0x00,
    0xf7, 0x44, 0x52, 0x81, 0x00, 0x50, 0x43, 0x41, 0x27, 0x01, 0x00, 0x00, 0x18, 0x00, 0x00, 0x00,
    0x20, 0x00, 0x00, 0x00, 0xd2, 0xed, 0x12, 0xe6, 0x2b, 0xab, 0xff, 0xfa, 0xac, 0x1e, 0x63, 0x9f,
    0xff, 0xa2, 0xd2, 0x2d, 0xef, 0x12, 0xf7, 0x40, 0x01, 0xb9, 0x4c, 0x9a, 0xc1, 0x55, 0x51, 0x55,
    0x5c, 0x9a, 0xc1, 0x55, 0x51, 0x55, 0x5c, 0x9a, 0xc1, 0x55, 0x51, 0x55, 0x5f, 0xff, 0xfe, 0x6a,
    0x5c, 0x9e, 0x76, 0x1f, 0x6b, 0x9d, 0xe1, 0xb7, 0x65, 0x60, 0x40, 0x00, 0x03, 0xe3, 0x2e, 0xac,
    0xf7, 0x3b, 0xaa, 0xfb, 0x62, 0x40, 0x00, 0x40, 0x00, 0xfb, 0x62, 0x40, 0x00, 0x40, 0x00, 0xfb,
    0x62, 0x40, 0x00, 0x40, 0x00, 0xf4, 0x8e, 0x1d, 0x92, 0xf7, 0x14, 0xd8, 0x2f, 0xa0, 0xbc, 0x05,
    0x3c, 0xb6, 0x00, 0x00, 0xb1, 0x35, 0x63, 0xf5, 0xe0, 0xcf, 0x98, 0xbf, 0xff, 0xf5, 0x55, 0x55,
    0x55, 0x5f, 0xff, 0xf5, 0x55, 0x55, 0x55, 0x5f, 0xff, 0xf5, 0x55, 0x55, 0x55, 0x56, 0x1f, 0x46,
    0x44, 0xfa, 0x05, 0x80, 0x01, 0x0b, 0x8a, 0x19, 0x73, 0xab, 0x65, 0x11, 0x61, 0x69, 0x93, 0x78,
    0xdf, 0xf5, 0x67, 0xa3, 0xce, 0x16, 0x8a, 0xaa, 0x8a, 0xaa, 0xce, 0x16, 0x8a, 0xaa, 0x8a, 0xaa,
    0xce, 0x16, 0x8a, 0xaa, 0x8a, 0xaa, 0x0d, 0xb0, 0x69, 0x17, 0xa0, 0xea, 0x31, 0x48, 0xcb, 0x93,
    0x47, 0x49, 0xec, 0x23, 0x8b, 0x74, 0xc7, 0xc7, 0xdb, 0x7b, 0xfe, 0x35, 0x39, 0x1c, 0xca, 0xaa,
    0xaa, 0xaa, 0xa9, 0x1c, 0xca, 0xaa, 0xaa, 0xaa, 0xa9, 0x1c, 0xca, 0xaa, 0xaa, 0xaa, 0xa6, 0x07,
    0x4e, 0xb0, 0x82, 0xd4, 0xd8, 0x3c, 0x1f, 0x7f, 0xff, 0xff, 0x80, 0x02, 0x38, 0xb7, 0x4c, 0x7c,
    0x19, 0xf1, 0x40, 0x61, 0x82, 0x18, 0x48, 0xea, 0xaa, 0xea, 0xaa, 0x18, 0x48, 0xea, 0xaa, 0xea,
    0xaa, 0x18, 0x48, 0xea, 0xaa, 0xea, 0xaa, 0xfe, 0x0f, 0xff, 0xd9, 0x7b, 0xeb, 0x8f, 0xfc, 0x1a,
    0x7b, 0x23, 0x3e, 0xb4, 0x84, 0x58, 0x00, 0x50, 0x39, 0xb2, 0x12, 0x9f, 0xd9, 0x7f, 0xff, 0x86,
    0x66, 0x86, 0x66, 0xff, 0xff, 0x86, 0x66, 0x86, 0x66, 0xff, 0xff, 0x86, 0x66, 0x86, 0x66, 0xb2,
    0xc2, 0xa0, 0x27, 0xe0, 0x38, 0x02, 0xa3, 0x74, 0x52, 0xc8, 0xac, 0x98, 0xa0, 0xca, 0x79, 0x52,
    0xab, 0xca, 0xfe, 0x54, 0x8e, 0xea, 0xb0, 0x16, 0x66, 0x56, 0x66, 0x6a, 0xb0, 0x16, 0x66, 0x56,
    0x66, 0x6a, 0xb0, 0x16, 0x66, 0x56, 0x66, 0x46, 0xf4, 0x59, 0xc6, 0x38, 0x17, 0x84, 0x60, 0x00,
    0xb8, 0x6d, 0x0e, 0x42, 0xdb, 0x25, 0xc3, 0x43, 0x6f, 0xff, 0xff, 0x82, 0x00, 0x0f, 0x09, 0x6e,
    0x66, 0x6e, 0x66, 0x6f, 0x09, 0x6e, 0x66, 0x6e, 0x66, 0x6f, 0x09, 0x6e, 0x66, 0x6e, 0x66, 0x67,
    0x94, 0x63, 0x66, 0x07, 0x77, 0x2b, 0x19, 0x65, 0xff, 0xff, 0xd4, 0x01, 0xbd, 0x3c, 0xdf, 0x62,
    0x53, 0x50, 0x06, 0x5f, 0x41, 0xc0, 0xff, 0xbb, 0x33, 0x3b, 0x33, 0x30, 0xff, 0xbb, 0x33, 0x3b,
    0x33, 0x30, 0xff, 0xbb, 0x33, 0x3b, 0x33, 0x36, 0x5d, 0x54, 0x84, 0xc4, 0xde, 0xb9, 0xe4, 0xc6,
    0x7e, 0xef, 0xff, 0x87, 0x6d, 0x5f, 0xe0, 0x3a, 0x00, 0x93, 0x89, 0xff, 0x23, 0x20, 0x2d, 0xbd,
    0xff, 0xfd, 0xff, 0xf8, 0x2d, 0xbd, 0xff, 0xfd, 0xff, 0xf8, 0x2d, 0xbd, 0xff, 0xfd, 0xff, 0xfd,
    0xe2, 0x51, 0xfb, 0xe7, 0xff, 0xff, 0xac, 0x8c, 0xf5, 0xc7, 0x8c, 0x52, 0xf9, 0x39, 0xd7, 0xff,
    0xff, 0xc0, 0x00, 0x2c, 0x13, 0x84, 0x00, 0x03, 0x66, 0x67, 0x66, 0x64, 0x00, 0x03, 0x66, 0x67,
    0x66, 0x64, 0x00, 0x03, 0x66, 0x67, 0x66, 0x67, 0xd5, 0x79, 0x5e, 0x83, 0xfc, 0x3f, 0xc8, 0x85,
    0x32, 0x17, 0x3a, 0x13, 0x90, 0x9c, 0xeb, 0xff, 0xff, 0xe1, 0x5e, 0x00, 0xb0, 0x24, 0x1c, 0xeb,
    0xe6, 0x65, 0xe6, 0x64, 0x1c, 0xeb, 0xe6, 0x65, 0xe6, 0x64, 0x1c, 0xeb, 0xe6, 0x65, 0xe6, 0x64,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x1a, 0x03, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x0f, 0x4b, 0xa9, 0xe7,
    0x00, 0x75, 0x2a, 0x55, 0x34, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x08, 0x00, 0x00, 0x00,
    0xf7, 0x44, 0x52, 0x81, 0x00, 0x00, 0xa8, 0x2a, 0x1a, 0x02, 0x00, 0x00, 0x18, 0x00, 0x00, 0x00,
    0x20, 0x00, 0x00, 0x00, 0xbe, 0xfb, 0x31, 0xf5, 0x6b, 0x79, 0xff, 0x3c, 0xdc, 0x6b, 0xf3, 0x27,
    0xdd, 0x2c, 0x5b, 0x61, 0xf9, 0xfb, 0x1c, 0xc1, 0x29, 0xd5, 0xcb, 0x6b, 0x10, 0xaa, 0xb0, 0xaa,
    0xbb, 0x6b, 0x10, 0xaa, 0xb0, 0xaa, 0xbb, 0x6b, 0x10, 0xaa, 0xb0, 0xaa, 0xbe, 0x44, 0xe8, 0xcd,
    0x46, 0xba, 0xbe, 0xf7, 0x97, 0x3a, 0xf5, 0x19, 0x7f, 0x19, 0x9b, 0x13, 0x36, 0x16, 0x2d, 0x24,
    0x0d, 0xda, 0xce, 0xda, 0x75, 0x20, 0x00, 0x20, 0x00, 0xda, 0x75, 0x20, 0x00, 0x20, 0x00, 0xda,
    0x75, 0x20, 0x00, 0x20, 0x00, 0xfb, 0xbf, 0xff, 0xb2, 0xca, 0xd5, 0x9e, 0x38, 0x2a, 0x82, 0xab,
    0xe7, 0x14, 0x09, 0xf8, 0x19, 0x47, 0x42, 0xba, 0x88, 0xa5, 0xb5, 0xcf, 0x3a, 0xa3, 0x55, 0x53,
    0x55, 0x5f, 0x3a, 0xa3, 0x55, 0x53, 0x55, 0x5f, 0x3a, 0xa3, 0x55, 0x53, 0x55, 0x5f, 0xde, 0xf4,
    0x29, 0xb8, 0x89, 0xf1, 0xe3, 0x3f, 0x94, 0x28, 0xe5, 0x58, 0x28, 0x04, 0x03, 0x33, 0x87, 0xb5,
    0x49, 0x7b, 0xbb, 0x31, 0xff, 0x88, 0x4a, 0xaa, 0x4a, 0xaa, 0xff, 0x88, 0x4a, 0xaa, 0x4a, 0xaa,
    0xff, 0x88, 0x4a, 0xaa, 0x4a, 0xaa, 0xc9, 0xfa, 0xa0, 0x80, 0x33, 0xc6, 0x5b, 0xa3, 0x28, 0x11,
    0x00, 0x03, 0x7f, 0x8f, 0xd2, 0x77, 0x30, 0xbd, 0x94, 0x71, 0xcf, 0x2e, 0x2f, 0x5e, 0xa6, 0xaa,
    0xa6, 0xaa, 0xaf, 0x5e, 0xa6, 0xaa, 0xa6, 0xaa, 0xaf, 0x5e, 0xa6, 0xaa, 0xa6, 0xaa, 0xa8, 0x69,
    0x66, 0x46, 0x2b, 0x12, 0x20, 0xf1, 0x5f, 0x82, 0xc8, 0xbb, 0x2e, 0x43, 0x7d, 0x4e, 0x2a, 0x3f,
    0x70, 0xab, 0xcc, 0x6a, 0xda, 0xde, 0x40, 0x80, 0x00, 0x80, 0x00, 0xde, 0x40, 0x80, 0x00, 0x80,
    0x00, 0xde, 0x40, 0x80, 0x00, 0x80, 0x00, 0x3f, 0xc2, 0xa8, 0x3b, 0x90, 0x00, 0x01, 0x0c, 0xd9,
    0x62, 0x25, 0xb2, 0x85, 0xea, 0x0f, 0x26, 0x8c, 0xaf, 0xe2, 0x3f, 0xfe, 0x55, 0x6b, 0xb9, 0xb9,
    0x55, 0x59, 0x55, 0x5b, 0xb9, 0xb9, 0x55, 0x59, 0x55, 0x5b, 0xb9, 0xb9, 0x55, 0x59, 0x55, 0x50,
    0x1c, 0x00, 0x00, 0xb1, 0x23, 0xe5, 0xd8, 0x7f, 0x4c, 0xcd, 0x7b, 0x97, 0xf2, 0x38, 0xb7, 0x4c,
    0x7c, 0x76, 0x7b, 0x77, 0xe3, 0x33, 0x7b, 0xa1, 0xb5, 0x55, 0xb5, 0x55, 0x7b, 0xa1, 0xb5, 0x55,
    0xb5, 0x55, 0x7b, 0xa1, 0xb5, 0x55, 0xb5, 0x55, 0x00, 0x00, 0x18, 0x03, 0x44, 0x1a, 0x94, 0x07,
    0x4d, 0xee, 0xe6, 0x41, 0x09, 0x23, 0x8b, 0x74, 0xc7, 0xc6, 0x9c, 0xf1, 0x8a, 0x34, 0x86, 0x56,
    0xdb, 0xff, 0xfb, 0xff, 0xf6, 0x56, 0xdb, 0xff, 0xfb, 0xff, 0xf6, 0x56, 0xdb, 0xff, 0xfb, 0xff,
    0xf0, 0x91, 0x0a, 0xd0, 0x00, 0x65, 0xcd, 0x14, 0x67, 0x6d, 0xef, 0x1f, 0x89, 0x92, 0x38, 0xb7,
    0x4c, 0x7c, 0x58, 0x2e, 0xa7, 0x63, 0x46, 0x4f, 0xd0, 0xca, 0xaa, 0xca, 0xaa, 0x4f, 0xd0, 0xca,
    0xaa, 0xca, 0xaa, 0x4f, 0xd0, 0xca, 0xaa, 0xca, 0xaa, 0x3a, 0xa3, 0x28, 0x03, 0xcb, 0x33, 0x4d,
    0x83, 0xa7, 0xec, 0x7f, 0x00, 0x0a, 0xa3, 0x8b, 0x74, 0xc7, 0xc2, 0xd9, 0x5b, 0x16, 0x25, 0xe2,
    0x8b, 0x2d, 0xff, 0xfd, 0xff, 0xf2, 0x8b, 0x2d, 0xff, 0xfd, 0xff, 0xf2, 0x8b, 0x2d, 0xff, 0xfd,
    0xff, 0xf8, 0xb2, 0x6e, 0x00, 0xc6, 0xee, 0xfb, 0x00, 0x09, 0xfc, 0x5f, 0xd3, 0x02, 0x1a, 0x38,
    0xb7, 0x4c, 0x7c, 0x0a, 0x64, 0xe0, 0xe0, 0xa1, 0x0a, 0x97, 0xf5, 0x54, 0xf5, 0x54, 0x0a, 0x97,
    0xf5, 0x54, 0xf5, 0x54, 0x0a, 0x97, 0xf5, 0x54, 0xf5, 0x54, 0xfe, 0xdf, 0x88, 0xbc, 0x4a, 0x37,
    0x40, 0x76, 0xb1, 0x8c, 0x11, 0xe5, 0x35, 0x80, 0x00, 0x14, 0xc3, 0xf2, 0x50, 0x25, 0xef, 0x88,
    0x7e, 0x59, 0x0c, 0xcd, 0x0c, 0xcd, 0x7e, 0x59, 0x0c, 0xcd, 0x0c, 0xcd, 0x7e, 0x59, 0x0c, 0xcd,
    0x0c, 0xcd, 0x6e, 0xc6, 0x40, 0xca, 0x72, 0xd4, 0x4c, 0xb2, 0x60, 0x1e, 0x40, 0x01, 0x4c, 0xc3,
    0x90, 0xa9, 0x9c, 0x86, 0x47, 0x29, 0x1e, 0xc2, 0xb9, 0xdf, 0x4c, 0xcc, 0xcc, 0xcc, 0xf9, 0xdf,
    0x4c, 0xcc, 0xcc, 0xcc, 0xf9, 0xdf, 0x4c, 0xcc, 0xcc, 0xcc, 0xe4, 0x75, 0xed, 0xda, 0xc4, 0x67,
    0x88, 0x73, 0xca, 0x07, 0xa1, 0x84, 0x57, 0x8a, 0x62, 0xea, 0x4b, 0xb7, 0xb6, 0x5c, 0xf6, 0x98,
    0xd8, 0x3c, 0xe9, 0x99, 0xa9, 0x99, 0xb8, 0x3c, 0xe9, 0x99, 0xa9, 0x99, 0xb8, 0x3c, 0xe9, 0x99,
    0xa9, 0x99, 0xa7, 0x8e, 0x62, 0x86, 0x5a, 0x00, 0x00, 0x00, 0x39, 0x32, 0xe4, 0x27, 0x24, 0x3b,
    0x24, 0xc3, 0xc3, 0x30, 0xff, 0x2f, 0xff, 0x09, 0xd9, 0x1e, 0x26, 0x66, 0x66, 0x66, 0x69, 0x1e,
    0x26, 0x66, 0x66, 0x66, 0x69, 0x1e, 0x26, 0x66, 0x66, 0x66, 0x60, 0x71, 0x05, 0xa0, 0x6c, 0x19,
    0x43, 0x88, 0x0f, 0xc5, 0x7c, 0x86, 0x8d, 0x77, 0x9b, 0xfa, 0xf8, 0x49, 0x79, 0xff, 0x70, 0x02,
    0x32, 0xf8, 0x04, 0x00, 0x04, 0x00, 0x02, 0xf8, 0x04, 0x00, 0x04, 0x00, 0x02, 0xf8, 0x04, 0x00,
    0x04, 0x00, 0x00, 0x39, 0x02, 0xe8, 0x2f, 0x31, 0x35, 0xd6, 0x36, 0xb7, 0x33, 0x5f, 0x01, 0xa7,
    0xfb, 0x3f, 0xe0, 0x08, 0x2c, 0x7e, 0xd6, 0x49, 0x6c, 0xc5, 0x32, 0x66, 0x66, 0x66, 0x64, 0xc5,
    0x32, 0x66, 0x66, 0x66, 0x64, 0xc5, 0x32, 0x66, 0x66, 0x66, 0x64, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
];
// GOLDEN_DB0: version=10 num_bones=8 num_samples=25
const GOLDEN_DB0_FRAMES: &[GoldenFrame] = &[
    (
        0,
        &[
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [5.00000000f32, -3.00000000f32, 12.00000000f32],
            [37.38776398f32, -12.00000000f32, 0.30000001f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [57.38776398f32, -20.00000000f32, 0.30000001f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [77.38775635f32, -28.00000000f32, 0.30000001f32],
        ],
        &[
            [0.00000000f32, 0.00000000f32, 0.00000000f32, 1.00000000f32],
            [0.07357720f32, -0.18239529f32, 0.10370947f32, 0.97496808f32],
            [-0.04144151f32, 0.26389799f32, -0.10503331f32, 0.95791882f32],
            [0.01159401f32, 0.04614425f32, 0.13242479f32, 0.99005049f32],
            [0.06752774f32, 0.31912008f32, 0.11513218f32, 0.93826807f32],
            [0.06166564f32, 0.34183213f32, 0.13534021f32, 0.92791766f32],
            [-0.00132769f32, -0.00820377f32, 0.21793267f32, 0.97592843f32],
            [-0.05058886f32, -0.44740361f32, 0.14572865f32, 0.88092786f32],
        ],
    ),
    (
        3,
        &[
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [5.00000000f32, -3.00000000f32, 12.00000000f32],
            [47.93367004f32, -10.12497139f32, 9.30013752f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [67.93367004f32, -18.12497139f32, 9.30013752f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [87.93367004f32, -26.12497139f32, 9.30013752f32],
        ],
        &[
            [0.00000000f32, 0.00000000f32, 0.00000000f32, 1.00000000f32],
            [0.07357720f32, -0.18239529f32, 0.10370947f32, 0.97496808f32],
            [-0.04144151f32, 0.26389799f32, -0.10503331f32, 0.95791882f32],
            [0.06367415f32, 0.23201829f32, 0.08408307f32, 0.96697628f32],
            [0.07870413f32, 0.32202360f32, 0.08394665f32, 0.93971241f32],
            [0.01893824f32, 0.08242291f32, 0.15035772f32, 0.98500782f32],
            [-0.06610033f32, -0.33875409f32, 0.12289888f32, 0.93046886f32],
            [-0.07796676f32, -0.50033581f32, 0.07475203f32, 0.85906774f32],
        ],
    ),
    (
        7,
        &[
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [5.00000000f32, -3.00000000f32, 12.00000000f32],
            [54.86423492f32, -7.62508583f32, 21.29958725f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [74.86423492f32, -15.62508583f32, 21.29958725f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [94.86422729f32, -23.62508583f32, 21.29958725f32],
        ],
        &[
            [0.00000000f32, 0.00000000f32, 0.00000000f32, 1.00000000f32],
            [0.07357720f32, -0.18239529f32, 0.10370947f32, 0.97496808f32],
            [-0.04144151f32, 0.26389799f32, -0.10503331f32, 0.95791882f32],
            [0.08641414f32, 0.25602755f32, 0.02096830f32, 0.96257097f32],
            [0.01731265f32, 0.05199456f32, 0.05783431f32, 0.99682093f32],
            [-0.09388032f32, -0.30098963f32, 0.03041008f32, 0.94850779f32],
            [
                -0.12494512f32,
                -0.43272510f32,
                -0.00416887f32,
                0.89281595f32,
            ],
            [-0.04554883f32, -0.15373051f32, 0.08003920f32, 0.98381197f32],
        ],
    ),
    (
        15,
        &[
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [5.00000000f32, -3.00000000f32, 12.00000000f32],
            [38.37502289f32, -2.62508583f32, 45.29958725f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [58.37502289f32, -10.62508583f32, 45.29958725f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [78.37502289f32, -18.62508583f32, 45.29958725f32],
        ],
        &[
            [0.00000000f32, 0.00000000f32, 0.00000000f32, 1.00000000f32],
            [0.07357720f32, -0.18239529f32, 0.10370947f32, 0.97496808f32],
            [-0.04144151f32, 0.26389799f32, -0.10503331f32, 0.95791882f32],
            [
                -0.10787416f32,
                -0.21505557f32,
                -0.10692576f32,
                0.96471816f32,
            ],
            [
                -0.15285195f32,
                -0.29417169f32,
                -0.14121607f32,
                0.93282223f32,
            ],
            [
                -0.04106197f32,
                -0.07382837f32,
                -0.12939174f32,
                0.98798841f32,
            ],
            [0.17050773f32, 0.30013853f32, -0.17957863f32, 0.92119241f32],
            [0.25193697f32, 0.43929970f32, -0.23772669f32, 0.82887244f32],
        ],
    ),
    (
        16,
        &[
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [5.00000000f32, -3.00000000f32, 12.00000000f32],
            [34.35076141f32, -2.00000000f32, 48.29999924f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [54.35076141f32, -10.00000000f32, 48.29999924f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [74.35075378f32, -18.00000000f32, 48.29999924f32],
        ],
        &[
            [0.00000000f32, 0.00000000f32, 0.00000000f32, 1.00000000f32],
            [0.07357720f32, -0.18239529f32, 0.10370947f32, 0.97496808f32],
            [-0.04144151f32, 0.26389799f32, -0.10503331f32, 0.95791882f32],
            [
                -0.12673171f32,
                -0.24539696f32,
                -0.12537469f32,
                0.95289063f32,
            ],
            [
                -0.13789761f32,
                -0.25352216f32,
                -0.14837830f32,
                0.94588304f32,
            ],
            [0.01384731f32, 0.02380639f32, -0.14643085f32, 0.98883748f32],
            [-0.04332871f32, -0.12676874f32, 0.04329951f32, 0.99003911f32],
            [0.24285245f32, 0.39595926f32, -0.24627164f32, 0.85064048f32],
        ],
    ),
    (
        19,
        &[
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [5.00000000f32, -3.00000000f32, 12.00000000f32],
            [22.01580238f32, -0.12497139f32, 57.30013657f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [42.01580048f32, -8.12497139f32, 57.30013657f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [62.01580048f32, -16.12497139f32, 57.30013657f32],
        ],
        &[
            [0.00000000f32, 0.00000000f32, 0.00000000f32, 1.00000000f32],
            [0.07357720f32, -0.18239529f32, 0.10370947f32, 0.97496808f32],
            [-0.04144151f32, 0.26389799f32, -0.10503331f32, 0.95791882f32],
            [
                -0.13083601f32,
                -0.23642646f32,
                -0.15159158f32,
                0.95079148f32,
            ],
            [
                -0.02818002f32,
                -0.04704833f32,
                -0.15956929f32,
                0.98566222f32,
            ],
            [0.16721144f32, 0.26718071f32, -0.21169931f32, 0.92511523f32],
            [-0.04332871f32, -0.12676874f32, 0.04329951f32, 0.99003911f32],
            [0.09339404f32, 0.13023245f32, -0.24696593f32, 0.95568031f32],
        ],
    ),
    (
        24,
        &[
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [5.00000000f32, -3.00000000f32, 12.00000000f32],
            [7.09584999f32, 3.00000000f32, 72.30000305f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [27.09584999f32, -5.00000000f32, 72.30000305f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [47.09584808f32, -13.00000000f32, 72.30000305f32],
        ],
        &[
            [0.00000000f32, 0.00000000f32, 0.00000000f32, 1.00000000f32],
            [0.07357720f32, -0.18239529f32, 0.10370947f32, 0.97496808f32],
            [-0.04144151f32, 0.26389799f32, -0.10503331f32, 0.95791882f32],
            [0.02335225f32, 0.04139516f32, -0.13397495f32, 0.98984444f32],
            [0.16591153f32, 0.28105149f32, -0.19030720f32, 0.92588693f32],
            [0.18466607f32, 0.29426190f32, -0.22045954f32, 0.91143072f32],
            [-0.04332871f32, -0.12676874f32, 0.04329951f32, 0.99003911f32],
            [
                -0.25772756f32,
                -0.36924866f32,
                -0.29172018f32,
                0.84387875f32,
            ],
        ],
    ),
];
// GOLDEN_DB1: version=10 num_bones=8 num_samples=21
const GOLDEN_DB1_FRAMES: &[GoldenFrame] = &[
    (
        0,
        &[
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [5.00000000f32, -3.00000000f32, 12.00000000f32],
            [54.63608551f32, -12.00000000f32, 1.39999998f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [74.63608551f32, -20.00000000f32, 1.39999998f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [94.63608551f32, -28.00000000f32, 1.39999998f32],
        ],
        &[
            [0.00000000f32, 0.00000000f32, 0.00000000f32, 1.00000000f32],
            [0.10026593f32, -0.23138352f32, 0.13590313f32, 0.95809120f32],
            [-0.03906874f32, 0.20827298f32, -0.08754291f32, 0.97336131f32],
            [0.09638123f32, 0.26418090f32, -0.00517878f32, 0.95963132f32],
            [0.09387280f32, 0.26125297f32, 0.00051029f32, 0.96069479f32],
            [-0.01701635f32, -0.04715517f32, 0.03307557f32, 0.99819481f32],
            [
                -0.13516250f32,
                -0.40181506f32,
                -0.03074495f32,
                0.90516877f32,
            ],
            [
                -0.14082995f32,
                -0.42977190f32,
                -0.03668529f32,
                0.89113253f32,
            ],
        ],
    ),
    (
        5,
        &[
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [5.00000000f32, -3.00000000f32, 12.00000000f32],
            [46.88655090f32, -8.24994278f32, 16.40022850f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [66.88655090f32, -16.24994278f32, 16.40022850f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [86.88655090f32, -24.24994278f32, 16.40022850f32],
        ],
        &[
            [0.00000000f32, 0.00000000f32, 0.00000000f32, 1.00000000f32],
            [0.10026593f32, -0.23138352f32, 0.13590313f32, 0.95809120f32],
            [-0.03906874f32, 0.20827298f32, -0.08754291f32, 0.97336131f32],
            [0.04109918f32, 0.08289543f32, -0.08325061f32, 0.99222404f32],
            [
                -0.10463111f32,
                -0.20399895f32,
                -0.11360850f32,
                0.96671087f32,
            ],
            [
                -0.18890908f32,
                -0.36264911f32,
                -0.16557460f32,
                0.89743197f32,
            ],
            [
                -0.10469856f32,
                -0.18745974f32,
                -0.14516264f32,
                0.96582860f32,
            ],
            [0.14240533f32, 0.24674973f32, -0.17152236f32, 0.94308823f32],
        ],
    ),
    (
        15,
        &[
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [5.00000000f32, -3.00000000f32, 12.00000000f32],
            [6.20970345f32, -0.75005722f32, 46.39977264f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [26.20970345f32, -8.75005722f32, 46.39977264f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [46.20970535f32, -16.75005722f32, 46.39977264f32],
        ],
        &[
            [0.00000000f32, 0.00000000f32, 0.00000000f32, 1.00000000f32],
            [0.10026593f32, -0.23138352f32, 0.13590313f32, 0.95809120f32],
            [-0.03906874f32, 0.20827298f32, -0.08754291f32, 0.97336131f32],
            [
                -0.04383583f32,
                -0.08137830f32,
                -0.11657161f32,
                0.98887157f32,
            ],
            [0.11299397f32, 0.19950470f32, -0.15304320f32, 0.96125335f32],
            [0.20614263f32, 0.35320535f32, -0.20853613f32, 0.88840526f32],
            [0.11489573f32, 0.18137515f32, -0.19827951f32, 0.95634055f32],
            [
                -0.15745324f32,
                -0.23725691f32,
                -0.23011889f32,
                0.93057132f32,
            ],
        ],
    ),
    (
        16,
        &[
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [5.00000000f32, -3.00000000f32, 12.00000000f32],
            [5.15755177f32, 0.00000000f32, 49.40000153f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [25.15755081f32, -8.00000000f32, 49.40000153f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [45.15755463f32, -16.00000000f32, 49.40000153f32],
        ],
        &[
            [0.00000000f32, 0.00000000f32, 0.00000000f32, 1.00000000f32],
            [0.10026593f32, -0.23138352f32, 0.13590313f32, 0.95809120f32],
            [-0.03906874f32, 0.20827298f32, -0.08754291f32, 0.97336131f32],
            [0.00024123f32, 0.00043392f32, -0.10018232f32, 0.99496901f32],
            [0.14297213f32, 0.26522687f32, -0.14792785f32, 0.94198251f32],
            [0.18425477f32, 0.32870778f32, -0.18310992f32, 0.90800452f32],
            [-0.04334755f32, -0.12678561f32, 0.04330388f32, 0.99003595f32],
            [
                -0.21269371f32,
                -0.34580493f32,
                -0.22816567f32,
                0.88494110f32,
            ],
        ],
    ),
    (
        18,
        &[
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [5.00000000f32, -3.00000000f32, 12.00000000f32],
            [6.02698517f32, 1.50011444f32, 55.40045929f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [26.02698517f32, -6.49988556f32, 55.40045929f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [46.02698898f32, -14.49988556f32, 55.40045929f32],
        ],
        &[
            [0.00000000f32, 0.00000000f32, 0.00000000f32, 1.00000000f32],
            [0.10026593f32, -0.23138352f32, 0.13590313f32, 0.95809120f32],
            [-0.03906874f32, 0.20827298f32, -0.08754291f32, 0.97336131f32],
            [0.07558082f32, 0.15925351f32, -0.07499786f32, 0.98147911f32],
            [0.15334295f32, 0.31872168f32, -0.11890987f32, 0.92777312f32],
            [0.09446585f32, 0.18592188f32, -0.10620499f32, 0.97222930f32],
            [-0.04334755f32, -0.12678561f32, 0.04330388f32, 0.99003595f32],
            [
                -0.23609419f32,
                -0.45957366f32,
                -0.20401089f32,
                0.83152342f32,
            ],
        ],
    ),
    (
        20,
        &[
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [5.00000000f32, -3.00000000f32, 12.00000000f32],
            [10.68096733f32, 3.00000000f32, 61.40000153f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [30.68096733f32, -5.00000000f32, 61.40000153f32],
            [0.00000000f32, 0.00000000f32, 0.00000000f32],
            [50.68096924f32, -13.00000000f32, 61.40000153f32],
        ],
        &[
            [0.00000000f32, 0.00000000f32, 0.00000000f32, 1.00000000f32],
            [0.10026593f32, -0.23138352f32, 0.13590313f32, 0.95809120f32],
            [-0.03906874f32, 0.20827298f32, -0.08754291f32, 0.97336131f32],
            [0.10882431f32, 0.25924623f32, -0.05082078f32, 0.95831412f32],
            [0.10878085f32, 0.25513932f32, -0.05501451f32, 0.95918930f32],
            [
                -0.02022657f32,
                -0.04593030f32,
                -0.03481118f32,
                0.99813300f32,
            ],
            [-0.04334755f32, -0.12678561f32, 0.04330388f32, 0.99003595f32],
            [
                -0.17816842f32,
                -0.41563237f32,
                -0.11520462f32,
                0.88443977f32,
            ],
        ],
    ),
];

fn build_synthetic_db_assets(x_mid: f32, seq_hash: u32) -> (Vec<u8>, Vec<u8>, u64) {
    let mut bw0 = BitWriterBe::new();
    for f in [0.0f32, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0] {
        bw0.push_f32(f);
    }
    for f in [0.0f32, 0.0, 0.0, 1.0, 20.0, 0.0, 0.0] {
        bw0.push_f32(f);
    }
    let clip = build_acl_clip(
        10,
        0,
        0,
        1,
        3,
        30.0,
        true,
        false,
        false,
        0,
        &[2],
        &[2],
        &[],
        &[0, 3],
        &[SynthSeg {
            pose_bits: 7 * 32,
            sample_indices: 0xA000_0000,
            fmts: vec![],
            ranges: vec![],
            anim: bw0.finish(),
        }],
    );
    let clip_hash = u32::from_le_bytes(clip[4..8].try_into().unwrap());
    let mut t1_bw = BitWriterBe::new();
    for f in [0.0f32, 0.0, 0.0, 1.0, x_mid, 0.0, 0.0] {
        t1_bw.push_f32(f);
    }
    let med_seg = ChunkSeg {
        clip_hash,
        sample_indices: 0x4000_0000,
        clip_header_offset: 0,
        segment_header_offset: 8,
        sample_bytes: t1_bw.finish(),
    };
    let (split_db, ubulk_bytes) = build_acl_db_buf(false, &[(clip_hash, 0)], &[vec![med_seg]], &[]);
    let mut cooked_bytes = split_db;
    while cooked_bytes.len() % 16 != 0 {
        cooked_bytes.push(0);
    }
    let clip_off = cooked_bytes.len() as u64;
    cooked_bytes.extend_from_slice(&clip);
    let mapping = ((seq_hash as u64) << 32) | clip_off;
    (cooked_bytes, ubulk_bytes, mapping)
}

fn build_synthetic_db_uasset(
    ue5_ver: i32,
    db_name: &str,
    cooked_bytes: &[u8],
    mapping: u64,
    ubulk_len: usize,
) -> Vec<u8> {
    let db_names = [
        "None",
        "CoreUObject",
        "Package",
        "Class",
        "/Script/ACLPlugin",
        "AnimationCompressionLibraryDatabase",
        db_name,
        "CookedCompressedBytes",
        "ArrayProperty",
        "ByteProperty",
        "CookedAnimSequenceMappings",
        "UInt64Property",
    ];
    let mut db_payload = BinaryWriter::new();
    db_payload.write_u8(0x00);
    let mut ccb_arr = BinaryWriter::new();
    ccb_arr.write_i32(cooked_bytes.len() as i32);
    ccb_arr.write_bytes(cooked_bytes);
    write_ue54_array(
        &mut db_payload,
        name_idx(&db_names, "CookedCompressedBytes"),
        name_idx(&db_names, "ArrayProperty"),
        name_idx(&db_names, "ByteProperty"),
        &ccb_arr.into_bytes(),
    );
    let mut map_arr = BinaryWriter::new();
    map_arr.write_i32(1);
    map_arr.write_u64(mapping);
    write_ue54_array(
        &mut db_payload,
        name_idx(&db_names, "CookedAnimSequenceMappings"),
        name_idx(&db_names, "ArrayProperty"),
        name_idx(&db_names, "UInt64Property"),
        &map_arr.into_bytes(),
    );
    write_fname(&mut db_payload, name_idx(&db_names, "None"));
    db_payload.write_i32(0); // ObjectGuid
    db_payload.write_i32(1); // bCooked = true
    db_payload.write_u32(1 << 8); // IN_SEPARATE_FILE (.ubulk)
    db_payload.write_i32(ubulk_len as i32);
    db_payload.write_u32(ubulk_len as u32);
    db_payload.write_i64(0);
    build_ue5_uasset(
        ue5_ver,
        PKG_FILTER_EDITOR_ONLY,
        &db_names,
        &[
            PkgImport {
                class_package: 1,
                class_name: 2,
                outer: 0,
                object_name: 4,
            },
            PkgImport {
                class_package: 1,
                class_name: 3,
                outer: -1,
                object_name: 5,
            },
        ],
        &[PkgExport {
            class_index: -2,
            outer: 0,
            object_name: 6,
            payload: db_payload.into_bytes(),
        }],
    )
}

#[test]
fn failed_codec_matching_bone_codec_ddc_handle_is_not_masked_by_fallback() {
    let dir = std::env::temp_dir().join(format!(
        "unrealizer-acl-r12-med1-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let anims_dir = dir.join("Content/Anims");
    std::fs::create_dir_all(&anims_dir).unwrap();
    let _guard = TempDirGuard(dir.clone());

    // DbMissingUbulk intentionally has NO .ubulk written on disk; DbValid has its .ubulk.
    let (cb_a, ub_a, map_a) = build_synthetic_db_assets(44.0, 0xAAAA_1111);
    let (cb_b, ub_b, map_b) = build_synthetic_db_assets(88.0, 0xBBBB_2222);
    std::fs::write(
        anims_dir.join("DbMissingUbulk.uasset"),
        build_synthetic_db_uasset(1013, "DbMissingUbulk", &cb_a, map_a, ub_a.len()),
    )
    .unwrap();
    std::fs::write(
        anims_dir.join("DbValid.uasset"),
        build_synthetic_db_uasset(1013, "DbValid", &cb_b, map_b, ub_b.len()),
    )
    .unwrap();
    std::fs::write(anims_dir.join("DbValid.ubulk"), &ub_b).unwrap();

    // BoneCompressionSettings with Codecs = [CodecA (DbMissingUbulk), CodecB (DbValid)].
    let set_names = [
        "None",
        "CoreUObject",
        "Package",
        "Class",
        "/Script/Engine",
        "AnimBoneCompressionSettings",
        "/Script/ACLPlugin",
        "AnimBoneCompressionCodec_ACLDatabase",
        "/Game/Anims/DbMissingUbulk",
        "/Game/Anims/DbValid",
        "AnimationCompressionLibraryDatabase",
        "DbMissingUbulk",
        "DbValid",
        "FailSettings",
        "CodecA",
        "CodecB",
        "Codecs",
        "ArrayProperty",
        "ObjectProperty",
        "DatabaseAsset",
    ];
    let mut settings_p = BinaryWriter::new();
    settings_p.write_u8(0x00);
    let mut codecs_arr = BinaryWriter::new();
    codecs_arr.write_i32(2);
    codecs_arr.write_i32(2); // Export(1) CodecA
    codecs_arr.write_i32(3); // Export(2) CodecB
    write_ue54_array(
        &mut settings_p,
        name_idx(&set_names, "Codecs"),
        name_idx(&set_names, "ArrayProperty"),
        name_idx(&set_names, "ObjectProperty"),
        &codecs_arr.into_bytes(),
    );
    write_fname(&mut settings_p, name_idx(&set_names, "None"));

    let mut codec_a_p = BinaryWriter::new();
    codec_a_p.write_u8(0x00);
    write_ue54_scalar(
        &mut codec_a_p,
        name_idx(&set_names, "DatabaseAsset"),
        name_idx(&set_names, "ObjectProperty"),
        &(-6i32).to_le_bytes(), // Import(5) DbMissingUbulk
    );
    write_fname(&mut codec_a_p, name_idx(&set_names, "None"));

    let mut codec_b_p = BinaryWriter::new();
    codec_b_p.write_u8(0x00);
    write_ue54_scalar(
        &mut codec_b_p,
        name_idx(&set_names, "DatabaseAsset"),
        name_idx(&set_names, "ObjectProperty"),
        &(-8i32).to_le_bytes(), // Import(7) DbValid
    );
    write_fname(&mut codec_b_p, name_idx(&set_names, "None"));

    let settings_uasset = build_ue5_uasset(
        1013,
        PKG_FILTER_EDITOR_ONLY,
        &set_names,
        &[
            PkgImport {
                class_package: 1,
                class_name: 2,
                outer: 0,
                object_name: 4,
            }, // -1 /Script/Engine
            PkgImport {
                class_package: 1,
                class_name: 3,
                outer: -1,
                object_name: 5,
            }, // -2 AnimBoneCompressionSettings
            PkgImport {
                class_package: 1,
                class_name: 2,
                outer: 0,
                object_name: 6,
            }, // -3 /Script/ACLPlugin
            PkgImport {
                class_package: 1,
                class_name: 3,
                outer: -3,
                object_name: 7,
            }, // -4 AnimBoneCompressionCodec_ACLDatabase
            PkgImport {
                class_package: 1,
                class_name: 2,
                outer: 0,
                object_name: 8,
            }, // -5 /Game/Anims/DbMissingUbulk
            PkgImport {
                class_package: 6,
                class_name: 10,
                outer: -5,
                object_name: 11,
            }, // -6 DbMissingUbulk
            PkgImport {
                class_package: 1,
                class_name: 2,
                outer: 0,
                object_name: 9,
            }, // -7 /Game/Anims/DbValid
            PkgImport {
                class_package: 6,
                class_name: 10,
                outer: -7,
                object_name: 12,
            }, // -8 DbValid
        ],
        &[
            PkgExport {
                class_index: -2,
                outer: 0,
                object_name: name_idx(&set_names, "FailSettings"),
                payload: settings_p.into_bytes(),
            },
            PkgExport {
                class_index: -4,
                outer: 1,
                object_name: name_idx(&set_names, "CodecA"),
                payload: codec_a_p.into_bytes(),
            },
            PkgExport {
                class_index: -4,
                outer: 1,
                object_name: name_idx(&set_names, "CodecB"),
                payload: codec_b_p.into_bytes(),
            },
        ],
    );
    std::fs::write(anims_dir.join("FailSettings.uasset"), &settings_uasset).unwrap();

    let make_anim = |codec_handle: &str, seq_hash: u32| {
        let anim_names = [
            "None",
            "CoreUObject",
            "Package",
            "Class",
            "/Script/Engine",
            "AnimSequence",
            "AnimBoneCompressionSettings",
            "/Game/Anims/FailSettings",
            "FailSettings",
            "SeqMed1",
            "SequenceLength",
            "FloatProperty",
            "NumFrames",
            "IntProperty",
            "ObjectProperty",
            "BoneCompressionSettings",
        ];
        let mut p = BinaryWriter::new();
        p.write_u8(0x00);
        write_ue54_scalar(
            &mut p,
            name_idx(&anim_names, "SequenceLength"),
            name_idx(&anim_names, "FloatProperty"),
            &1.0f32.to_le_bytes(),
        );
        write_ue54_scalar(
            &mut p,
            name_idx(&anim_names, "NumFrames"),
            name_idx(&anim_names, "IntProperty"),
            &3i32.to_le_bytes(),
        );
        write_ue54_scalar(
            &mut p,
            name_idx(&anim_names, "BoneCompressionSettings"),
            name_idx(&anim_names, "ObjectProperty"),
            &(-4i32).to_le_bytes(),
        );
        write_fname(&mut p, name_idx(&anim_names, "None"));
        p.write_i32(0); // ObjectGuid
        p.write_bytes(&[0u8; 16]); // SkeletonGuid
        p.write_bytes(&[1u8, 0u8]); // FStripDataFlags
        p.write_i32(1); // bSerializeCompressedData
        p.write_i32(32);
        p.write_i32(1);
        p.write_i32(0);
        p.write_i32(0); // CurveNames
        p.write_i32(0); // serializedByteStream len
        p.write_i32(0); // bUseBulkDataForLoad
        write_fstring(&mut p, codec_handle);
        write_fstring(&mut p, "");
        p.write_i32(0); // curve bytes
        p.write_i32(3); // CompressedNumberOfFrames
        p.write_i32(0); // bCompressionFailed
        p.write_u32(seq_hash);
        p.write_i32(0); // bUseRawDataOnly
        build_ue5_uasset(
            1013,
            PKG_FILTER_EDITOR_ONLY,
            &anim_names,
            &[
                PkgImport {
                    class_package: 1,
                    class_name: 2,
                    outer: 0,
                    object_name: 4,
                },
                PkgImport {
                    class_package: 1,
                    class_name: 3,
                    outer: -1,
                    object_name: 5,
                },
                PkgImport {
                    class_package: 1,
                    class_name: 2,
                    outer: 0,
                    object_name: 7,
                },
                PkgImport {
                    class_package: 4,
                    class_name: 6,
                    outer: -3,
                    object_name: 8,
                },
            ],
            &[PkgExport {
                class_index: -2,
                outer: 0,
                object_name: name_idx(&anim_names, "SeqMed1"),
                payload: p.into_bytes(),
            }],
        )
    };

    let mut skel = IrSkeleton::new();
    skel.add_bone(IrBone::new("Root", -1));
    let content_root = dir.join("Content");

    // 1. BoneCodecDDCHandle matches CodecA -> MUST return CodecA's missing-.ubulk error, NOT CodecB!
    let anim_a_path = anims_dir.join("SeqA.uasset");
    std::fs::write(&anim_a_path, make_anim("CodecA.FailSettings", 0xAAAA_1111)).unwrap();
    let lp_a = LoadedPackage::open(&anim_a_path).unwrap();
    let err_a = read_anim_sequence_with_db(
        &lp_a.package,
        &lp_a.package.exports[0],
        &lp_a.data,
        &skel,
        None,
        |p| open_relative_content_package(Some(&content_root), p),
    )
    .unwrap_err();
    match err_a {
        ParseError::InvalidData { message, .. } => {
            assert!(
                message.contains("DbMissingUbulk") && message.contains(".ubulk"),
                "expected CodecA missing-.ubulk error, got: {message}"
            );
        }
        other => panic!("expected InvalidData missing-.ubulk error, got: {other:?}"),
    }

    // 2. BoneCodecDDCHandle matches CodecB -> succeeds with CodecB even though CodecA failed!
    let anim_b_path = anims_dir.join("SeqB.uasset");
    std::fs::write(&anim_b_path, make_anim("CodecB.FailSettings", 0xBBBB_2222)).unwrap();
    let lp_b = LoadedPackage::open(&anim_b_path).unwrap();
    let seq_b = read_anim_sequence_with_db(
        &lp_b.package,
        &lp_b.package.exports[0],
        &lp_b.data,
        &skel,
        None,
        |p| open_relative_content_package(Some(&content_root), p),
    )
    .unwrap();
    assert_eq!(seq_b.tracks[0].translations[1], [88.0, 0.0, 0.0]);
}

#[test]
fn read_compressed_v3_version_gated_ue54_ue55_and_non_acl_empty_stream() {
    let dir = std::env::temp_dir().join(format!(
        "unrealizer-acl-r12-med2-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let anims_dir = dir.join("Content/Anims");
    std::fs::create_dir_all(&anims_dir).unwrap();
    let _guard = TempDirGuard(dir.clone());

    // Use SequenceNameHash = 1 (non-zero!) so if UE5.4 mistakenly reads bCompressionFailed it fails!
    let seq_hash = 1u32;
    let (cb, ub, map) = build_synthetic_db_assets(44.0, seq_hash);
    std::fs::write(
        anims_dir.join("DbVer.uasset"),
        build_synthetic_db_uasset(1012, "DbVer", &cb, map, ub.len()),
    )
    .unwrap();
    std::fs::write(anims_dir.join("DbVer.ubulk"), &ub).unwrap();

    let set_names = [
        "None",
        "CoreUObject",
        "Package",
        "Class",
        "/Script/Engine",
        "AnimBoneCompressionSettings",
        "/Script/ACLPlugin",
        "AnimBoneCompressionCodec_ACLDatabase",
        "/Game/Anims/DbVer",
        "AnimationCompressionLibraryDatabase",
        "DbVer",
        "VerSettings",
        "CodecDb",
        "Codecs",
        "ArrayProperty",
        "ObjectProperty",
        "DatabaseAsset",
    ];
    let mut settings_p = BinaryWriter::new();
    settings_p.write_u8(0x00);
    let mut codecs_arr = BinaryWriter::new();
    codecs_arr.write_i32(1);
    codecs_arr.write_i32(2);
    write_ue54_array(
        &mut settings_p,
        name_idx(&set_names, "Codecs"),
        name_idx(&set_names, "ArrayProperty"),
        name_idx(&set_names, "ObjectProperty"),
        &codecs_arr.into_bytes(),
    );
    write_fname(&mut settings_p, name_idx(&set_names, "None"));

    let mut codec_p = BinaryWriter::new();
    codec_p.write_u8(0x00);
    write_ue54_scalar(
        &mut codec_p,
        name_idx(&set_names, "DatabaseAsset"),
        name_idx(&set_names, "ObjectProperty"),
        &(-6i32).to_le_bytes(),
    );
    write_fname(&mut codec_p, name_idx(&set_names, "None"));

    let set_uasset = build_ue5_uasset(
        1012,
        PKG_FILTER_EDITOR_ONLY,
        &set_names,
        &[
            PkgImport {
                class_package: 1,
                class_name: 2,
                outer: 0,
                object_name: 4,
            },
            PkgImport {
                class_package: 1,
                class_name: 3,
                outer: -1,
                object_name: 5,
            },
            PkgImport {
                class_package: 1,
                class_name: 2,
                outer: 0,
                object_name: 6,
            },
            PkgImport {
                class_package: 1,
                class_name: 3,
                outer: -3,
                object_name: 7,
            },
            PkgImport {
                class_package: 1,
                class_name: 2,
                outer: 0,
                object_name: 8,
            },
            PkgImport {
                class_package: 6,
                class_name: 9,
                outer: -5,
                object_name: 10,
            },
        ],
        &[
            PkgExport {
                class_index: -2,
                outer: 0,
                object_name: name_idx(&set_names, "VerSettings"),
                payload: settings_p.into_bytes(),
            },
            PkgExport {
                class_index: -4,
                outer: 1,
                object_name: name_idx(&set_names, "CodecDb"),
                payload: codec_p.into_bytes(),
            },
        ],
    );
    std::fs::write(anims_dir.join("VerSettings.uasset"), &set_uasset).unwrap();

    let build_anim_with_tail =
        |ue5_ver: i32, has_settings: bool, codec_handle: &str, tail_words: &[u32]| {
            let anim_names = [
                "None",
                "CoreUObject",
                "Package",
                "Class",
                "/Script/Engine",
                "AnimSequence",
                "AnimBoneCompressionSettings",
                "/Game/Anims/VerSettings",
                "VerSettings",
                "SeqTail",
                "SequenceLength",
                "FloatProperty",
                "NumFrames",
                "IntProperty",
                "ObjectProperty",
                "BoneCompressionSettings",
            ];
            let mut p = BinaryWriter::new();
            p.write_u8(0x00);
            write_ue54_scalar(
                &mut p,
                name_idx(&anim_names, "SequenceLength"),
                name_idx(&anim_names, "FloatProperty"),
                &1.0f32.to_le_bytes(),
            );
            write_ue54_scalar(
                &mut p,
                name_idx(&anim_names, "NumFrames"),
                name_idx(&anim_names, "IntProperty"),
                &3i32.to_le_bytes(),
            );
            if has_settings {
                write_ue54_scalar(
                    &mut p,
                    name_idx(&anim_names, "BoneCompressionSettings"),
                    name_idx(&anim_names, "ObjectProperty"),
                    &(-4i32).to_le_bytes(),
                );
            }
            write_fname(&mut p, name_idx(&anim_names, "None"));
            p.write_i32(0); // ObjectGuid
            p.write_bytes(&[0u8; 16]); // SkeletonGuid
            p.write_bytes(&[1u8, 0u8]); // FStripDataFlags
            p.write_i32(1); // bSerializeCompressedData
            p.write_i32(32);
            p.write_i32(1);
            p.write_i32(0);
            p.write_i32(0); // CurveNames
            p.write_i32(0); // empty serializedByteStream
            p.write_i32(0); // bUseBulkDataForLoad
            write_fstring(&mut p, codec_handle);
            write_fstring(&mut p, "");
            p.write_i32(0); // curve bytes
            for &w in tail_words {
                p.write_u32(w);
            }
            build_ue5_uasset(
                ue5_ver,
                PKG_FILTER_EDITOR_ONLY,
                &anim_names,
                &[
                    PkgImport {
                        class_package: 1,
                        class_name: 2,
                        outer: 0,
                        object_name: 4,
                    },
                    PkgImport {
                        class_package: 1,
                        class_name: 3,
                        outer: -1,
                        object_name: 5,
                    },
                    PkgImport {
                        class_package: 1,
                        class_name: 2,
                        outer: 0,
                        object_name: 7,
                    },
                    PkgImport {
                        class_package: 4,
                        class_name: 6,
                        outer: -3,
                        object_name: 8,
                    },
                ],
                &[PkgExport {
                    class_index: -2,
                    outer: 0,
                    object_name: name_idx(&anim_names, "SeqTail"),
                    payload: p.into_bytes(),
                }],
            )
        };

    let mut skel = IrSkeleton::new();
    skel.add_bone(IrBone::new("Root", -1));
    let content_root = dir.join("Content");

    // 1. UE5.4 cooked ACLDatabase (NO bCompressionFailed): SequenceNameHash=1 + bUseRawDataOnly=0, and also 8B-only without bUseRawDataOnly.
    for (idx, tail) in [&[3u32, seq_hash, 0][..], &[3u32, seq_hash][..]]
        .into_iter()
        .enumerate()
    {
        let path = anims_dir.join(format!("Ue54Cooked_{idx}.uasset"));
        std::fs::write(
            &path,
            build_anim_with_tail(1012, true, "AnimBoneCompressionCodec_ACLDatabase", tail),
        )
        .unwrap();
        let lp = LoadedPackage::open(&path).unwrap();
        let seq = read_anim_sequence_with_db(
            &lp.package,
            &lp.package.exports[0],
            &lp.data,
            &skel,
            None,
            |p| open_relative_content_package(Some(&content_root), p),
        )
        .unwrap();
        assert_eq!(
            seq.tracks[0].translations,
            vec![[0.0, 0.0, 0.0], [44.0, 0.0, 0.0], [20.0, 0.0, 0.0]]
        );
    }

    // 2. UE5.5 cooked ACLDatabase with bCompressionFailed = 0 -> succeeds!
    let ue55_ok_path = anims_dir.join("Ue55Ok.uasset");
    std::fs::write(
        &ue55_ok_path,
        build_anim_with_tail(
            1013,
            true,
            "AnimBoneCompressionCodec_ACLDatabase",
            &[3, 0, seq_hash, 0],
        ),
    )
    .unwrap();
    let lp_55_ok = LoadedPackage::open(&ue55_ok_path).unwrap();
    let seq_55 = read_anim_sequence_with_db(
        &lp_55_ok.package,
        &lp_55_ok.package.exports[0],
        &lp_55_ok.data,
        &skel,
        None,
        |p| open_relative_content_package(Some(&content_root), p),
    )
    .unwrap();
    assert_eq!(seq_55.tracks[0].translations[1], [44.0, 0.0, 0.0]);

    // 3. UE5.5 cooked ACLDatabase with bCompressionFailed = 1 -> InvalidData mentioning bCompressionFailed!
    let ue55_fail_path = anims_dir.join("Ue55DbFail.uasset");
    std::fs::write(
        &ue55_fail_path,
        build_anim_with_tail(
            1013,
            true,
            "AnimBoneCompressionCodec_ACLDatabase",
            &[3, 1, seq_hash, 0],
        ),
    )
    .unwrap();
    let lp_55_fail = LoadedPackage::open(&ue55_fail_path).unwrap();
    let err_55 = read_anim_sequence_with_db(
        &lp_55_fail.package,
        &lp_55_fail.package.exports[0],
        &lp_55_fail.data,
        &skel,
        None,
        |p| open_relative_content_package(Some(&content_root), p),
    )
    .unwrap_err();
    assert!(matches!(
        err_55,
        ParseError::InvalidData { ref message, .. } if message.contains("bCompressionFailed")
    ));

    // 4. UE5.5 cooked inline ACL with bCompressionFailed = 1 and ONLY 4 bytes remaining after CompressedNumberOfFrames!
    let ue55_4b_fail_path = anims_dir.join("Ue55Inline4BFail.uasset");
    std::fs::write(
        &ue55_4b_fail_path,
        build_anim_with_tail(1013, false, "AnimBoneCompressionCodec_ACL", &[3, 1]),
    )
    .unwrap();
    let lp_4b_fail = LoadedPackage::open(&ue55_4b_fail_path).unwrap();
    let err_4b = read_anim_sequence_with_db(
        &lp_4b_fail.package,
        &lp_4b_fail.package.exports[0],
        &lp_4b_fail.data,
        &skel,
        None,
        |_| unreachable!("inline failed ACL clip must not look up DB"),
    )
    .unwrap_err();
    assert!(matches!(
        err_4b,
        ParseError::InvalidData { ref message, .. } if message.contains("bCompressionFailed")
    ));

    // 5. Non-ACL codec with empty serialized stream near end of export (< 24 bytes remaining) must NOT be classified as ACL!
    let non_acl_path = anims_dir.join("NonAclEmptyTail.uasset");
    std::fs::write(
        &non_acl_path,
        build_anim_with_tail(1013, false, "AnimCompress_BitwiseCompressOnly", &[3, 0, 0]),
    )
    .unwrap();
    let lp_non_acl = LoadedPackage::open(&non_acl_path).unwrap();
    let err_non_acl = read_anim_sequence_with_db(
        &lp_non_acl.package,
        &lp_non_acl.package.exports[0],
        &lp_non_acl.data,
        &skel,
        None,
        |_| unreachable!("non-ACL codec must not query ACL DB"),
    )
    .unwrap_err();
    assert!(
        matches!(err_non_acl, ParseError::UnexpectedEof { .. }),
        "expected UnexpectedEof from truncated FUECompressedAnimData, got: {err_non_acl:?}"
    );
}

#[test]
fn acl_only_handle_without_database_resolves_db_across_ue54_ue55_cooked_and_uncooked() {
    let dir = std::env::temp_dir().join(format!(
        "unrealizer-acl-r12-iter4-aclonly-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let anims_dir = dir.join("Content/Anims");
    std::fs::create_dir_all(&anims_dir).unwrap();
    let _guard = TempDirGuard(dir.clone());

    let seq_hash = 0x5566_7788u32;
    let (cb, ub, map) = build_synthetic_db_assets(77.0, seq_hash);
    std::fs::write(
        anims_dir.join("DbAclOnly.uasset"),
        build_synthetic_db_uasset(1013, "DbAclOnly", &cb, map, ub.len()),
    )
    .unwrap();
    std::fs::write(anims_dir.join("DbAclOnly.ubulk"), &ub).unwrap();

    // Settings export "CustomSettings" -> Codec "CustomAclOnly" (contains "acl", NO "database")
    // of class AnimBoneCompressionCodec_ACLDatabase pointing to DbAclOnly.
    let set_names = [
        "None",
        "CoreUObject",
        "Package",
        "Class",
        "/Script/Engine",
        "AnimBoneCompressionSettings",
        "/Script/ACLPlugin",
        "AnimBoneCompressionCodec_ACLDatabase",
        "/Game/Anims/DbAclOnly",
        "AnimationCompressionLibraryDatabase",
        "DbAclOnly",
        "CustomSettings",
        "CustomAclOnly",
        "Codecs",
        "ArrayProperty",
        "ObjectProperty",
        "DatabaseAsset",
    ];
    let mut settings_p = BinaryWriter::new();
    settings_p.write_u8(0x00);
    let mut codecs_arr = BinaryWriter::new();
    codecs_arr.write_i32(1);
    codecs_arr.write_i32(2); // Export(1) CustomAclOnly
    write_ue54_array(
        &mut settings_p,
        name_idx(&set_names, "Codecs"),
        name_idx(&set_names, "ArrayProperty"),
        name_idx(&set_names, "ObjectProperty"),
        &codecs_arr.into_bytes(),
    );
    write_fname(&mut settings_p, name_idx(&set_names, "None"));

    let mut codec_p = BinaryWriter::new();
    codec_p.write_u8(0x00);
    write_ue54_scalar(
        &mut codec_p,
        name_idx(&set_names, "DatabaseAsset"),
        name_idx(&set_names, "ObjectProperty"),
        &(-6i32).to_le_bytes(),
    );
    write_fname(&mut codec_p, name_idx(&set_names, "None"));

    let set_uasset = build_ue5_uasset(
        1013,
        PKG_FILTER_EDITOR_ONLY,
        &set_names,
        &[
            PkgImport {
                class_package: 1,
                class_name: 2,
                outer: 0,
                object_name: 4,
            },
            PkgImport {
                class_package: 1,
                class_name: 3,
                outer: -1,
                object_name: 5,
            },
            PkgImport {
                class_package: 1,
                class_name: 2,
                outer: 0,
                object_name: 6,
            },
            PkgImport {
                class_package: 1,
                class_name: 3,
                outer: -3,
                object_name: 7,
            },
            PkgImport {
                class_package: 1,
                class_name: 2,
                outer: 0,
                object_name: 8,
            },
            PkgImport {
                class_package: 6,
                class_name: 9,
                outer: -5,
                object_name: 10,
            },
        ],
        &[
            PkgExport {
                class_index: -2,
                outer: 0,
                object_name: name_idx(&set_names, "CustomSettings"),
                payload: settings_p.into_bytes(),
            },
            PkgExport {
                class_index: -4,
                outer: 1,
                object_name: name_idx(&set_names, "CustomAclOnly"),
                payload: codec_p.into_bytes(),
            },
        ],
    );
    std::fs::write(anims_dir.join("CustomSettings.uasset"), &set_uasset).unwrap();

    let make_anim = |ue5_ver: i32, pkg_flags: u32, serialized: &[u8], tail_words: &[u32]| {
        let anim_names = [
            "None",
            "CoreUObject",
            "Package",
            "Class",
            "/Script/Engine",
            "AnimSequence",
            "AnimBoneCompressionSettings",
            "/Game/Anims/CustomSettings",
            "CustomSettings",
            "SeqAclOnly",
            "SequenceLength",
            "FloatProperty",
            "NumFrames",
            "IntProperty",
            "ObjectProperty",
            "BoneCompressionSettings",
        ];
        let mut p = BinaryWriter::new();
        p.write_u8(0x00);
        write_ue54_scalar(
            &mut p,
            name_idx(&anim_names, "SequenceLength"),
            name_idx(&anim_names, "FloatProperty"),
            &1.0f32.to_le_bytes(),
        );
        write_ue54_scalar(
            &mut p,
            name_idx(&anim_names, "NumFrames"),
            name_idx(&anim_names, "IntProperty"),
            &3i32.to_le_bytes(),
        );
        write_ue54_scalar(
            &mut p,
            name_idx(&anim_names, "BoneCompressionSettings"),
            name_idx(&anim_names, "ObjectProperty"),
            &(-4i32).to_le_bytes(),
        );
        write_fname(&mut p, name_idx(&anim_names, "None"));
        p.write_i32(0); // ObjectGuid
        p.write_bytes(&[0u8; 16]); // SkeletonGuid
        p.write_bytes(&[1u8, 0u8]); // FStripDataFlags
        p.write_i32(1); // bSerializeCompressedData
        p.write_i32(32); // CompressedRawDataSize
        p.write_i32(1); // TrackToSkeletonMap len
        p.write_i32(0); // TrackToSkeletonMap[0]
        p.write_i32(0); // CurveNames
        p.write_i32(serialized.len() as i32);
        p.write_i32(0); // bUseBulkDataForLoad
        p.write_bytes(serialized);
        write_fstring(&mut p, "CustomAclOnly.CustomSettings");
        write_fstring(&mut p, "");
        p.write_i32(0); // curve bytes
        for &w in tail_words {
            p.write_u32(w);
        }
        build_ue5_uasset(
            ue5_ver,
            pkg_flags,
            &anim_names,
            &[
                PkgImport {
                    class_package: 1,
                    class_name: 2,
                    outer: 0,
                    object_name: 4,
                },
                PkgImport {
                    class_package: 1,
                    class_name: 3,
                    outer: -1,
                    object_name: 5,
                },
                PkgImport {
                    class_package: 1,
                    class_name: 2,
                    outer: 0,
                    object_name: 7,
                },
                PkgImport {
                    class_package: 4,
                    class_name: 6,
                    outer: -3,
                    object_name: 8,
                },
            ],
            &[PkgExport {
                class_index: -2,
                outer: 0,
                object_name: name_idx(&anim_names, "SeqAclOnly"),
                payload: p.into_bytes(),
            }],
        )
    };

    let mut skel = IrSkeleton::new();
    skel.add_bone(IrBone::new("Root", -1));
    let content_root = dir.join("Content");

    let cases: [(&str, i32, u32, &[u32]); 4] = [
        (
            "ue54_cooked_8b",
            1012,
            PKG_FILTER_EDITOR_ONLY,
            &[3, seq_hash],
        ),
        (
            "ue55_cooked_12b",
            1013,
            PKG_FILTER_EDITOR_ONLY,
            &[3, 0, seq_hash],
        ),
        ("ue54_uncooked_24b", 1012, 0, &[3, 0, 0, 0, 0, seq_hash]),
        ("ue55_uncooked_28b", 1013, 0, &[3, 0, 0, 0, 0, 0, seq_hash]),
    ];

    for (label, ver, flags, tail) in cases {
        let anim_path = anims_dir.join(format!("{label}.uasset"));
        std::fs::write(&anim_path, make_anim(ver, flags, &[], tail)).unwrap();
        let lp = LoadedPackage::open(&anim_path).unwrap();
        let seq = read_anim_sequence_with_db(
            &lp.package,
            &lp.package.exports[0],
            &lp.data,
            &skel,
            None,
            |p| open_relative_content_package(Some(&content_root), p),
        )
        .unwrap_or_else(|e| panic!("{label} failed: {e:?}"));
        assert_eq!(seq.tracks.len(), 1, "{label}: expected 1 decoded track");
        assert_eq!(
            seq.tracks[0].translations,
            vec![[0.0, 0.0, 0.0], [77.0, 0.0, 0.0], [20.0, 0.0, 0.0]],
            "{label}: unexpected translations"
        );
    }

    // Claude LOW-4: non-empty DB-stripped inline clip (`has_database` set) with a non-"database"
    // handle ("CustomAclOnly.CustomSettings") must still read SequenceNameHash cleanly.
    let mut bw_inline = BitWriterBe::new();
    for f in [0.0f32, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0] {
        bw_inline.push_f32(f);
    }
    for f in [0.0f32, 0.0, 0.0, 1.0, 20.0, 0.0, 0.0] {
        bw_inline.push_f32(f);
    }
    // Same clip layout as build_synthetic_db_assets(77.0, seq_hash) so clip_hash matches DbAclOnly!
    let db_inline_clip = build_acl_clip(
        10,
        0,
        0,
        1,
        3,
        30.0,
        true,
        false,
        false,
        0,
        &[2],
        &[2],
        &[],
        &[0, 3],
        &[SynthSeg {
            pose_bits: 7 * 32,
            sample_indices: 0xA000_0000,
            fmts: vec![],
            ranges: vec![],
            anim: bw_inline.finish(),
        }],
    );
    let inline_db_path = anims_dir.join("ue55_inline_db_non_db_handle.uasset");
    std::fs::write(
        &inline_db_path,
        make_anim(
            1013,
            PKG_FILTER_EDITOR_ONLY,
            &db_inline_clip,
            &[3, 0, seq_hash, 0],
        ),
    )
    .unwrap();
    let lp_inline = LoadedPackage::open(&inline_db_path).unwrap();
    let seq_inline = read_anim_sequence_with_db(
        &lp_inline.package,
        &lp_inline.package.exports[0],
        &lp_inline.data,
        &skel,
        None,
        |p| open_relative_content_package(Some(&content_root), p),
    )
    .unwrap();
    assert_eq!(seq_inline.tracks.len(), 1);
    assert_eq!(seq_inline.tracks[0].translations[1], [77.0, 0.0, 0.0]);
}

#[test]
fn acl_codec_without_clip_or_database_returns_invalid_data_not_empty_tracks() {
    let dir = std::env::temp_dir().join(format!(
        "unrealizer-acl-r12-iter4-noclip-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let _guard = TempDirGuard(dir.clone());

    let make_empty_acl = |ue5_ver: i32, tail_words: &[u32]| {
        let names = [
            "None",
            "CoreUObject",
            "Package",
            "Class",
            "/Script/Engine",
            "AnimSequence",
            "SeqEmptyAcl",
            "SequenceLength",
            "FloatProperty",
            "NumFrames",
            "IntProperty",
        ];
        let mut p = BinaryWriter::new();
        p.write_u8(0x00);
        write_ue54_scalar(
            &mut p,
            name_idx(&names, "SequenceLength"),
            name_idx(&names, "FloatProperty"),
            &1.0f32.to_le_bytes(),
        );
        write_ue54_scalar(
            &mut p,
            name_idx(&names, "NumFrames"),
            name_idx(&names, "IntProperty"),
            &3i32.to_le_bytes(),
        );
        write_fname(&mut p, name_idx(&names, "None"));
        p.write_i32(0); // ObjectGuid
        p.write_bytes(&[0u8; 16]); // SkeletonGuid
        p.write_bytes(&[1u8, 0u8]); // FStripDataFlags (raw stripped)
        p.write_i32(1); // bSerializeCompressedData
        p.write_i32(32); // CompressedRawDataSize
        p.write_i32(1);
        p.write_i32(0);
        p.write_i32(0); // CurveNames
        p.write_i32(0); // empty serializedByteStream
        p.write_i32(0); // bUseBulkDataForLoad
        write_fstring(&mut p, "AnimBoneCompressionCodec_ACL");
        write_fstring(&mut p, "");
        p.write_i32(0); // curve bytes
        for &w in tail_words {
            p.write_u32(w);
        }
        build_ue5_uasset(
            ue5_ver,
            PKG_FILTER_EDITOR_ONLY,
            &names,
            &[
                PkgImport {
                    class_package: 1,
                    class_name: 2,
                    outer: 0,
                    object_name: 4,
                },
                PkgImport {
                    class_package: 1,
                    class_name: 3,
                    outer: -1,
                    object_name: 5,
                },
            ],
            &[PkgExport {
                class_index: -2,
                outer: 0,
                object_name: name_idx(&names, "SeqEmptyAcl"),
                payload: p.into_bytes(),
            }],
        )
    };

    let mut skel = IrSkeleton::new();
    skel.add_bone(IrBone::new("Root", -1));

    for (label, ver, tail) in [
        ("ue54_empty_acl", 1012, &[3u32][..]),
        ("ue55_empty_acl_not_failed", 1013, &[3u32, 0][..]),
    ] {
        let path = dir.join(format!("{label}.uasset"));
        std::fs::write(&path, make_empty_acl(ver, tail)).unwrap();
        let lp = LoadedPackage::open(&path).unwrap();
        let err = read_anim_sequence_with_db(
            &lp.package,
            &lp.package.exports[0],
            &lp.data,
            &skel,
            None,
            |_| unreachable!("inline ACL without database must not query DB"),
        )
        .unwrap_err();
        assert!(
            matches!(err, ParseError::InvalidData { .. }),
            "{label}: expected InvalidData instead of empty tracks, got: {err:?}"
        );
    }
}

#[test]
fn missing_external_acl_database_import_codec_without_acl_name_surfaces_missing_package_error() {
    let dir = std::env::temp_dir().join(format!(
        "unrealizer-acl-r12-iter4-imp-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let anims_dir = dir.join("Content/Anims");
    std::fs::create_dir_all(&anims_dir).unwrap();
    let _guard = TempDirGuard(dir.clone());

    // BoneCompressionSettings referencing an Import codec of class AnimBoneCompressionCodec_ACLDatabase
    // in /Game/Anims/DoesNotExistCodecPkg whose object name ("MissingCodecObj") lacks "acl"/"database".
    let set_names = [
        "None",
        "CoreUObject",
        "Package",
        "Class",
        "/Script/Engine",
        "AnimBoneCompressionSettings",
        "/Script/ACLPlugin",
        "AnimBoneCompressionCodec_ACLDatabase",
        "/Game/Anims/DoesNotExistCodecPkg",
        "MissingCodecObj",
        "ImportSettings",
        "Codecs",
        "ArrayProperty",
        "ObjectProperty",
    ];
    let mut settings_p = BinaryWriter::new();
    settings_p.write_u8(0x00);
    let mut codecs_arr = BinaryWriter::new();
    codecs_arr.write_i32(1);
    codecs_arr.write_i32(-4); // Import(3) MissingCodecObj
    write_ue54_array(
        &mut settings_p,
        name_idx(&set_names, "Codecs"),
        name_idx(&set_names, "ArrayProperty"),
        name_idx(&set_names, "ObjectProperty"),
        &codecs_arr.into_bytes(),
    );
    write_fname(&mut settings_p, name_idx(&set_names, "None"));

    let set_uasset = build_ue5_uasset(
        1013,
        PKG_FILTER_EDITOR_ONLY,
        &set_names,
        &[
            PkgImport {
                class_package: 1,
                class_name: 2,
                outer: 0,
                object_name: 4,
            },
            PkgImport {
                class_package: 1,
                class_name: 3,
                outer: -1,
                object_name: 5,
            },
            PkgImport {
                class_package: 1,
                class_name: 2,
                outer: 0,
                object_name: 8,
            }, // -3 /Game/Anims/DoesNotExistCodecPkg
            PkgImport {
                class_package: 6,
                class_name: 7,
                outer: -3,
                object_name: 9,
            }, // -4 MissingCodecObj (class AnimBoneCompressionCodec_ACLDatabase)
        ],
        &[PkgExport {
            class_index: -2,
            outer: 0,
            object_name: name_idx(&set_names, "ImportSettings"),
            payload: settings_p.into_bytes(),
        }],
    );
    std::fs::write(anims_dir.join("ImportSettings.uasset"), &set_uasset).unwrap();

    let anim_names = [
        "None",
        "CoreUObject",
        "Package",
        "Class",
        "/Script/Engine",
        "AnimSequence",
        "AnimBoneCompressionSettings",
        "/Game/Anims/ImportSettings",
        "ImportSettings",
        "SeqMissingImp",
        "SequenceLength",
        "FloatProperty",
        "NumFrames",
        "IntProperty",
        "ObjectProperty",
        "BoneCompressionSettings",
    ];
    let mut anim_p = BinaryWriter::new();
    anim_p.write_u8(0x00);
    write_ue54_scalar(
        &mut anim_p,
        name_idx(&anim_names, "SequenceLength"),
        name_idx(&anim_names, "FloatProperty"),
        &1.0f32.to_le_bytes(),
    );
    write_ue54_scalar(
        &mut anim_p,
        name_idx(&anim_names, "NumFrames"),
        name_idx(&anim_names, "IntProperty"),
        &3i32.to_le_bytes(),
    );
    write_ue54_scalar(
        &mut anim_p,
        name_idx(&anim_names, "BoneCompressionSettings"),
        name_idx(&anim_names, "ObjectProperty"),
        &(-4i32).to_le_bytes(),
    );
    write_fname(&mut anim_p, name_idx(&anim_names, "None"));
    anim_p.write_i32(0);
    anim_p.write_bytes(&[0u8; 16]);
    anim_p.write_bytes(&[1u8, 0u8]);
    anim_p.write_i32(1);
    anim_p.write_i32(32);
    anim_p.write_i32(1);
    anim_p.write_i32(0);
    anim_p.write_i32(0);
    anim_p.write_i32(0); // empty serialized
    anim_p.write_i32(0);
    write_fstring(&mut anim_p, "MissingCodecObj.ImportSettings");
    write_fstring(&mut anim_p, "");
    anim_p.write_i32(0);
    anim_p.write_i32(3);
    anim_p.write_i32(0);
    anim_p.write_u32(0x1111_2222);
    anim_p.write_i32(0);

    let anim_uasset = build_ue5_uasset(
        1013,
        PKG_FILTER_EDITOR_ONLY,
        &anim_names,
        &[
            PkgImport {
                class_package: 1,
                class_name: 2,
                outer: 0,
                object_name: 4,
            },
            PkgImport {
                class_package: 1,
                class_name: 3,
                outer: -1,
                object_name: 5,
            },
            PkgImport {
                class_package: 1,
                class_name: 2,
                outer: 0,
                object_name: 7,
            },
            PkgImport {
                class_package: 4,
                class_name: 6,
                outer: -3,
                object_name: 8,
            },
        ],
        &[PkgExport {
            class_index: -2,
            outer: 0,
            object_name: name_idx(&anim_names, "SeqMissingImp"),
            payload: anim_p.into_bytes(),
        }],
    );
    let anim_path = anims_dir.join("SeqMissingImp.uasset");
    std::fs::write(&anim_path, &anim_uasset).unwrap();

    let mut skel = IrSkeleton::new();
    skel.add_bone(IrBone::new("Root", -1));
    let content_root = dir.join("Content");
    let lp = LoadedPackage::open(&anim_path).unwrap();
    let err = read_anim_sequence_with_db(
        &lp.package,
        &lp.package.exports[0],
        &lp.data,
        &skel,
        None,
        |p| open_relative_content_package(Some(&content_root), p),
    )
    .unwrap_err();
    assert!(
        matches!(err, ParseError::Io(_)),
        "expected missing package Io(NotFound) error rather than UnexpectedEof, got: {err:?}"
    );
}
