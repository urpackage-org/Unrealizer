// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Pure-Rust ACL (`AnimBoneCompressionCodec_ACL` / `AnimBoneCompressionCodec_ACLDatabase` /
//! `nfrechette::acl` `compressed_tracks` with `track_type8::qvvf`) animation decompressor.
//!
//! Decodes inline, stripped-keyframe (`has_stripped_keyframes`), and database-split
//! (`has_database` + `UAnimationCompressionLibraryDatabase` `0xAC11_DB01`)
//! `acl::compressed_tracks` streams (versions 7..=10 / ACL 2.0–2.1):
//! default tracks, constant tracks (`quatf_full`, `quatf_drop_w_full`,
//! `quatf_drop_w_variable`, `vector3f_full`), single- and multi-segment
//! variable-bit-rate packed tracks (`bit_rate == 0` constant-in-segment and
//! `bit_rate` 1..=23/32 big-endian bitstream), clip-range & segment-range
//! unquantization, sparse `stripped_segment_header_t` bitsets with temporal
//! NLERP/LERP interpolation, and multi-tier database chunk merging.

use super::bulk::{read_bulk_inflated, BulkFiles};
use super::props::{skip_class_serialization_control, skip_object_guid, Ctx, Prop};
use crate::binary::BinaryReader;
use crate::error::{ParseError, Result};
use crate::ir::IrBoneTrack;
use crate::package::{ExportEntry, Package};
use std::collections::HashMap;

const ACL_TAG: u32 = 0xAC11_AC11;
const ACL_DB_TAG: u32 = 0xAC11_DB01;
const TRACK_TYPE_QVVF: u8 = 12;

const MAX_TRACKS: usize = 16_384;
const MAX_SAMPLES: usize = 1_000_000;
const MAX_SEGMENTS: usize = 65_536;
const MAX_TOTAL_ELEMENTS: usize = 2_000_000;
const MAX_DB_CHUNKS: usize = 65_536;
const MAX_DB_CLIPS: usize = 1_000_000;
const MAX_DB_SEGMENTS: usize = 4_000_000;
const MAX_DB_BULK_BYTES: usize = 512 * 1024 * 1024;

/// ACL 2.0 (`compressed_tracks_version16::v02_00_00 = 7`) bit-rate table.
const K_BIT_RATE_NUM_BITS_V0: [u8; 19] = [
    0, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 32,
];

/// ACL 2.1 (`v02_01_99 = 8`) bit-rate table.
const K_BIT_RATE_NUM_BITS: [u8; 25] = [
    0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 32,
];

const ROT_FMT_QUATF_FULL: u8 = 0;
const ROT_FMT_QUATF_DROP_W_FULL: u8 = 2;
const ROT_FMT_QUATF_DROP_W_VARIABLE: u8 = 3;

const VEC_FMT_FULL: u8 = 0;
const VEC_FMT_VARIABLE: u8 = 1;

#[cfg_attr(not(test), allow(dead_code))]
const SUBTRACK_DEFAULT: u8 = 0;
const SUBTRACK_CONSTANT: u8 = 1;
const SUBTRACK_ANIMATED: u8 = 2;

#[derive(Debug, Clone, Copy)]
struct DbSegmentEntry {
    sample_indices: u32,
    samples_offset: u32,
}

/// Parsed `acl::compressed_database` (`0xAC11_DB01`) holding medium/low-tier
/// keyframe chunks indexed by `(clip_hash, segment_header_offset)` and
/// optional cooked clip lookup by `SequenceNameHash`.
#[derive(Debug, Clone)]
pub struct AclDatabase {
    version: u16,
    is_bulk_inline: bool,
    num_clips: u32,
    num_segments: u32,
    bulk_data_size: [u32; 2],
    medium_bulk: Vec<u8>,
    low_bulk: Vec<u8>,
    clip_header_offsets: HashMap<u32, u32>,
    medium_segments: HashMap<(u32, u32), DbSegmentEntry>,
    low_segments: HashMap<(u32, u32), DbSegmentEntry>,
    medium_by_clip: HashMap<u32, Vec<(u32, DbSegmentEntry)>>,
    low_by_clip: HashMap<u32, Vec<(u32, DbSegmentEntry)>>,
    sequence_clips: HashMap<u32, Vec<u8>>,
}

impl AclDatabase {
    /// Returns the cooked `compressed_tracks` clip for `seq_name_hash` when
    /// loaded from a `UAnimationCompressionLibraryDatabase` asset.
    pub fn clip_for_sequence_hash(&self, seq_name_hash: u32) -> Option<&[u8]> {
        self.sequence_clips.get(&seq_name_hash).map(Vec::as_slice)
    }

    pub fn has_clip(&self, clip_hash: u32) -> bool {
        self.clip_header_offsets.contains_key(&clip_hash)
    }

    pub fn is_bulk_inline(&self) -> bool {
        self.is_bulk_inline
    }

    pub fn version(&self) -> u16 {
        self.version
    }

    pub fn num_clips(&self) -> u32 {
        self.num_clips
    }

    pub fn num_segments(&self) -> u32 {
        self.num_segments
    }

    pub fn bulk_data_size(&self) -> [u32; 2] {
        self.bulk_data_size
    }

    pub fn has_medium_bulk(&self) -> bool {
        !self.medium_bulk.is_empty()
    }

    pub fn has_low_bulk(&self) -> bool {
        !self.low_bulk.is_empty()
    }

    fn lookup_tier(
        &self,
        tier: usize,
        clip_hash: u32,
        seg_hdr_off: Option<u32>,
        seg_idx: usize,
    ) -> Option<DbSegmentEntry> {
        let (seg_map, by_clip) = if tier == 0 {
            (&self.medium_segments, &self.medium_by_clip)
        } else {
            (&self.low_segments, &self.low_by_clip)
        };
        if let Some(off) = seg_hdr_off {
            return seg_map.get(&(clip_hash, off)).copied();
        }
        by_clip
            .get(&clip_hash)
            .and_then(|list| list.get(seg_idx).map(|&(_, e)| e))
    }
}

/// FNV-1a 32-bit hash matching `acl::hash32`.
pub(crate) fn fnv1a_32(bytes: &[u8]) -> u32 {
    let mut hash = 2166136261u32;
    for &b in bytes {
        hash ^= b as u32;
        hash = hash.wrapping_mul(16777619);
    }
    hash
}

/// Parses raw `acl::compressed_database` bytes (`0xAC11_DB01`) with inline bulk data.
pub fn parse_acl_database(bytes: &[u8]) -> Result<AclDatabase> {
    parse_acl_database_with_bulk(bytes, None)
}

/// Parses raw `acl::compressed_database` bytes (`0xAC11_DB01`), optionally
/// paired with external tier bulk data (`CookedBulkData`: `[medium][low]`).
pub fn parse_acl_database_with_bulk(bytes: &[u8], bulk: Option<&[u8]>) -> Result<AclDatabase> {
    let db_off = [8usize, 0]
        .into_iter()
        .find(|&off| {
            off.checked_add(56).is_some_and(|e| e <= bytes.len())
                && read_u32_le(bytes, off).ok() == Some(ACL_DB_TAG)
        })
        .ok_or_else(|| {
            ParseError::Unsupported("not a recognized ACL compressed_database buffer".into())
        })?;

    let db_bytes = if db_off == 8 {
        let raw_size = read_u32_le(bytes, 0)? as usize;
        if raw_size < 64 || raw_size > bytes.len() {
            return Err(bad_data(
                0,
                format!(
                    "ACL compressed_database raw_buffer_header size {raw_size} invalid (len {})",
                    bytes.len()
                ),
            ));
        }
        &bytes[..raw_size]
    } else {
        bytes
    };

    if db_off + 56 > db_bytes.len() {
        return Err(eof(db_off + 56));
    }

    let version = read_u16_le(db_bytes, db_off + 4)?;
    if !(7..=13).contains(&version) {
        return Err(ParseError::Unsupported(format!(
            "unsupported ACL compressed_database version {version} (expected 7..=13)"
        )));
    }
    let misc_packed = read_u16_le(db_bytes, db_off + 6)?;
    let is_bulk_inline = (misc_packed & 1) != 0;

    let num_chunks = [
        read_u32_le(db_bytes, db_off + 8)?,
        read_u32_le(db_bytes, db_off + 12)?,
    ];
    let _max_chunk_size = read_u32_le(db_bytes, db_off + 16)?;
    let num_clips = read_u32_le(db_bytes, db_off + 20)?;
    let num_segments = read_u32_le(db_bytes, db_off + 24)?;
    let clip_metadata_rel = read_u32_le(db_bytes, db_off + 28)? as usize;
    let bulk_data_size = [
        read_u32_le(db_bytes, db_off + 32)?,
        read_u32_le(db_bytes, db_off + 36)?,
    ];
    let bulk_data_offset = [
        read_u32_le(db_bytes, db_off + 40)?,
        read_u32_le(db_bytes, db_off + 44)?,
    ];
    let _bulk_data_hash = [
        read_u32_le(db_bytes, db_off + 48)?,
        read_u32_le(db_bytes, db_off + 52)?,
    ];

    if num_chunks[0] as usize > MAX_DB_CHUNKS || num_chunks[1] as usize > MAX_DB_CHUNKS {
        return Err(bad_data(
            db_off + 8,
            format!("implausible ACL database chunk count {:?}", num_chunks),
        ));
    }
    if num_clips as usize > MAX_DB_CLIPS {
        return Err(bad_data(
            db_off + 20,
            format!("implausible ACL database clip count {num_clips}"),
        ));
    }
    if num_segments as usize > MAX_DB_SEGMENTS {
        return Err(bad_data(
            db_off + 24,
            format!("implausible ACL database segment count {num_segments}"),
        ));
    }
    let total_bulk_size = (bulk_data_size[0] as usize)
        .checked_add(bulk_data_size[1] as usize)
        .ok_or_else(|| bad_data(db_off + 32, "ACL database bulk_data_size overflow"))?;
    if total_bulk_size > MAX_DB_BULK_BYTES {
        return Err(bad_data(
            db_off + 32,
            format!("ACL database bulk_data_size {total_bulk_size} exceeds limit"),
        ));
    }

    let descs_off = db_off + 56;
    let total_chunks = (num_chunks[0] as usize)
        .checked_add(num_chunks[1] as usize)
        .ok_or_else(|| bad_data(db_off + 8, "ACL database chunk total overflow"))?;
    let descs_bytes = total_chunks
        .checked_mul(8)
        .ok_or_else(|| bad_data(descs_off, "ACL database chunk descriptor size overflow"))?;
    let descs_end = checked_add(descs_off, descs_bytes, "chunk_descriptions")?;
    if descs_end > db_bytes.len() {
        return Err(eof(descs_end));
    }

    let mut chunk_descs = [Vec::new(), Vec::new()];
    let mut pos = descs_off;
    for tier in 0..2 {
        let cnt = num_chunks[tier] as usize;
        chunk_descs[tier].reserve(cnt);
        for _ in 0..cnt {
            let size = read_u32_le(db_bytes, pos)?;
            let offset = read_u32_le(db_bytes, pos + 4)?;
            chunk_descs[tier].push((size, offset));
            pos += 8;
        }
    }

    let mut clip_header_offsets = HashMap::new();
    if num_clips > 0 {
        let meta_off = checked_add(db_off, clip_metadata_rel, "clip_metadata")?;
        let meta_bytes = (num_clips as usize)
            .checked_mul(8)
            .ok_or_else(|| bad_data(meta_off, "ACL clip metadata size overflow"))?;
        let meta_end = checked_add(meta_off, meta_bytes, "clip_metadata_end")?;
        if meta_end > db_bytes.len() {
            return Err(eof(meta_end));
        }
        clip_header_offsets.reserve(num_clips as usize);
        for i in 0..num_clips as usize {
            let entry_off = meta_off + i * 8;
            let clip_hash = read_u32_le(db_bytes, entry_off)?;
            let clip_hdr_off = read_u32_le(db_bytes, entry_off + 4)?;
            clip_header_offsets.insert(clip_hash, clip_hdr_off);
        }
    }

    let (medium_bulk, low_bulk) = if is_bulk_inline {
        let mut slices = [Vec::new(), Vec::new()];
        for tier in 0..2 {
            let sz = bulk_data_size[tier] as usize;
            if sz > 0 {
                if bulk_data_offset[tier] == u32::MAX {
                    return Err(bad_data(
                        db_off + 40 + tier * 4,
                        "inline ACL database has missing bulk_data_offset",
                    ));
                }
                let off = checked_add(db_off, bulk_data_offset[tier] as usize, "inline_bulk")?;
                let end = checked_add(off, sz, "inline_bulk_end")?;
                if end > db_bytes.len() {
                    return Err(eof(end));
                }
                slices[tier] = db_bytes[off..end].to_vec();
            }
        }
        let [m, l] = slices;
        (m, l)
    } else if let Some(ext_bulk) = bulk {
        let m_sz = bulk_data_size[0] as usize;
        let l_sz = bulk_data_size[1] as usize;
        if ext_bulk.len() < total_bulk_size {
            return Err(eof(total_bulk_size));
        }
        (
            ext_bulk[..m_sz].to_vec(),
            ext_bulk[m_sz..m_sz + l_sz].to_vec(),
        )
    } else {
        (Vec::new(), Vec::new())
    };

    let mut medium_segments = HashMap::new();
    let mut low_segments = HashMap::new();
    let mut medium_by_clip: HashMap<u32, Vec<(u32, DbSegmentEntry)>> = HashMap::new();
    let mut low_by_clip: HashMap<u32, Vec<(u32, DbSegmentEntry)>> = HashMap::new();

    for (tier, tier_buf) in [&medium_bulk, &low_bulk].into_iter().enumerate() {
        if tier_buf.is_empty() {
            if is_bulk_inline && bulk_data_size[tier] > 0 {
                return Err(bad_data(db_off, "inline ACL database tier bulk missing"));
            }
            continue;
        }
        let (seg_map, by_clip) = if tier == 0 {
            (&mut medium_segments, &mut medium_by_clip)
        } else {
            (&mut low_segments, &mut low_by_clip)
        };
        for &(chunk_size_u32, chunk_off_u32) in &chunk_descs[tier] {
            let chunk_size = chunk_size_u32 as usize;
            let chunk_off = chunk_off_u32 as usize;
            if chunk_size == 0 {
                continue;
            }
            let chunk_end = checked_add(chunk_off, chunk_size, "chunk_end")?;
            if chunk_end > tier_buf.len() {
                return Err(eof(chunk_end));
            }
            if chunk_size < 12 {
                return Err(bad_data(
                    chunk_off,
                    "ACL database chunk smaller than 12-byte header",
                ));
            }
            let _chunk_index = read_u32_le(tier_buf, chunk_off)?;
            let _hdr_size = read_u32_le(tier_buf, chunk_off + 4)?;
            let seg_count = read_u32_le(tier_buf, chunk_off + 8)? as usize;
            let segs_bytes = seg_count
                .checked_mul(20)
                .and_then(|b| b.checked_add(12))
                .ok_or_else(|| bad_data(chunk_off + 8, "ACL chunk segment count overflow"))?;
            if segs_bytes > chunk_size {
                return Err(bad_data(
                    chunk_off + 8,
                    format!(
                        "ACL chunk segment table ({segs_bytes} B) exceeds chunk size {chunk_size}"
                    ),
                ));
            }
            for s in 0..seg_count {
                let sh = chunk_off + 12 + s * 20;
                let clip_hash = read_u32_le(tier_buf, sh)?;
                let sample_indices = read_u32_le(tier_buf, sh + 4)?;
                let samples_offset = read_u32_le(tier_buf, sh + 8)?;
                let _clip_hdr_off = read_u32_le(tier_buf, sh + 12)?;
                let seg_hdr_off = read_u32_le(tier_buf, sh + 16)?;
                if (samples_offset as usize) > tier_buf.len() {
                    return Err(bad_data(
                        sh + 8,
                        format!(
                            "ACL chunk samples_offset {samples_offset} exceeds tier bulk len {}",
                            tier_buf.len()
                        ),
                    ));
                }
                let entry = DbSegmentEntry {
                    sample_indices,
                    samples_offset,
                };
                seg_map.insert((clip_hash, seg_hdr_off), entry);
                by_clip
                    .entry(clip_hash)
                    .or_default()
                    .push((seg_hdr_off, entry));
            }
        }
        for list in by_clip.values_mut() {
            list.sort_by_key(|&(off, _)| off);
        }
    }

    Ok(AclDatabase {
        version,
        is_bulk_inline,
        num_clips,
        num_segments,
        bulk_data_size,
        medium_bulk,
        low_bulk,
        clip_header_offsets,
        medium_segments,
        low_segments,
        medium_by_clip,
        low_by_clip,
        sequence_clips: HashMap::new(),
    })
}

/// Parses a `UAnimationCompressionLibraryDatabase` export from a UE4/UE5 package
/// (`CookedCompressedBytes`, `CookedAnimSequenceMappings`, and optional `CookedBulkData`).
pub fn read_acl_database_export(
    pkg: &Package,
    export: &ExportEntry,
    data: &[u8],
    ubulk: Option<&[u8]>,
) -> Result<AclDatabase> {
    let ctx = Ctx::new(pkg)?;
    let off = usize::try_from(export.serial_offset).map_err(|_| ParseError::InvalidData {
        offset: 0,
        message: format!(
            "AnimationCompressionLibraryDatabase {}: negative serial offset",
            export.object_name
        ),
    })?;
    let end = if export.serial_size > 0 {
        off.saturating_add(export.serial_size as usize)
            .min(data.len())
    } else {
        data.len()
    };
    if off > end {
        return Err(ParseError::InvalidData {
            offset: off as u64,
            message: format!(
                "AnimationCompressionLibraryDatabase {} offset exceeds buffer",
                export.object_name
            ),
        });
    }
    let mut r = BinaryReader::new(&data[..end]);
    r.seek(off as u64);

    skip_class_serialization_control(&mut r, &ctx)?;
    let mut props = ctx.read_object_props(&mut r, "AnimationCompressionLibraryDatabase")?;
    skip_object_guid(&mut r)?;

    let cooked_bytes: Vec<u8> = match props
        .0
        .iter_mut()
        .find(|(n, _)| n == "CookedCompressedBytes")
        .map(|(_, p)| std::mem::replace(p, Prop::Opaque))
    {
        Some(Prop::ByteArray(b)) => b,
        Some(other) => other
            .as_array()
            .iter()
            .filter_map(Prop::as_i64)
            .map(|v| v as u8)
            .collect(),
        None => Vec::new(),
    };
    if cooked_bytes.is_empty() {
        return Err(ParseError::Unsupported(format!(
            "AnimationCompressionLibraryDatabase {} has empty CookedCompressedBytes",
            export.object_name
        )));
    }

    let cooked_mappings: Vec<u64> = props
        .get("CookedAnimSequenceMappings")
        .map(Prop::as_array)
        .unwrap_or(&[])
        .iter()
        .filter_map(Prop::as_i64)
        .map(|v| v as u64)
        .collect();

    let (b_cooked, bulk_data) = if r.remaining() >= 4 {
        let b_cooked = r.read_bool32()?;
        let bulk = if b_cooked && r.remaining() >= 4 {
            read_bulk_inflated(
                &mut r,
                &BulkFiles {
                    data,
                    ubulk,
                    uptnl: None,
                    start: pkg.header.bulk_data_start_offset,
                    ue4: ctx.ue4,
                },
            )?
        } else {
            None
        };
        (b_cooked, bulk)
    } else {
        (false, None)
    };

    let mut db = parse_acl_database_with_bulk(&cooked_bytes, bulk_data.as_deref())?;
    if b_cooked
        && !db.is_bulk_inline
        && (db.bulk_data_size[0] > 0 || db.bulk_data_size[1] > 0)
        && bulk_data.is_none()
    {
        return Err(ParseError::InvalidData {
            offset: r.position(),
            message: format!(
                "AnimationCompressionLibraryDatabase {} requires external CookedBulkData (.ubulk) ({} + {} bytes)",
                export.object_name, db.bulk_data_size[0], db.bulk_data_size[1]
            ),
        });
    }
    for mapping in cooked_mappings {
        let seq_hash = (mapping >> 32) as u32;
        let clip_off = (mapping & 0xFFFF_FFFF) as usize;
        if checked_add(clip_off, 8, "cooked_clip_hdr")? > cooked_bytes.len() {
            return Err(bad_data(
                clip_off,
                format!(
                    "CookedAnimSequenceMappings offset {clip_off} exceeds CookedCompressedBytes len {}",
                    cooked_bytes.len()
                ),
            ));
        }
        let clip_size = read_u32_le(&cooked_bytes, clip_off)? as usize;
        let clip_end = checked_add(clip_off, clip_size, "cooked_clip_end")?;
        if clip_size < 24 || clip_end > cooked_bytes.len() {
            return Err(bad_data(
                clip_off,
                format!(
                    "CookedAnimSequenceMappings clip range {clip_off}..{clip_end} invalid (len {})",
                    cooked_bytes.len()
                ),
            ));
        }
        db.sequence_clips
            .insert(seq_hash, cooked_bytes[clip_off..clip_end].to_vec());
    }

    Ok(db)
}

/// Returns `true` if the `compressed_tracks` buffer has `has_database` set in `misc_packed`.
pub fn acl_clip_needs_database(bytes: &[u8]) -> bool {
    let Some(th_off) = [8usize, 0, 4, 12, 16].into_iter().find(|&off| {
        off.checked_add(24).is_some_and(|e| e <= bytes.len())
            && read_u32_le(bytes, off).ok() == Some(ACL_TAG)
    }) else {
        return false;
    };
    read_u32_le(bytes, th_off + 20).is_ok_and(|misc| (misc & (1 << 8)) != 0)
}

/// Decompressed ACL animation clip mapped onto target skeleton bones.
#[derive(Debug, Clone, PartialEq)]
pub struct DecodedAcl {
    pub num_frames: i32,
    pub rate: f32,
    pub tracks: Vec<IrBoneTrack>,
}

pub(crate) type AclTrackSamples = (Option<Vec<[f32; 3]>>, Option<Vec<[f32; 4]>>, Vec<[f32; 3]>);

/// Decoded per-ACL-track vectors before skeleton remapping.
pub(crate) struct RawAclClip {
    pub num_samples: usize,
    pub sample_rate: f32,
    /// One entry per ACL track: `(translations, rotations, scales)`.
    pub tracks: Vec<AclTrackSamples>,
}

/// Decompress ACL `compressed_tracks` bytes (inline or `has_stripped_keyframes`)
/// and map them through `track_to_skeleton` into [`IrBoneTrack`] entries bounded
/// by `num_bones`. Returns `ParseError::Unsupported` if `has_database` is set.
pub fn decode_acl_tracks(
    bytes: &[u8],
    track_to_skeleton: &[i32],
    num_bones: usize,
) -> Result<DecodedAcl> {
    decode_acl_tracks_with_db(bytes, track_to_skeleton, num_bones, None)
}

/// Decompress ACL `compressed_tracks` bytes (inline, `has_stripped_keyframes`,
/// or `has_database` using `db`) and map them through `track_to_skeleton` into
/// [`IrBoneTrack`] entries bounded by `num_bones`.
pub fn decode_acl_tracks_with_db(
    bytes: &[u8],
    track_to_skeleton: &[i32],
    num_bones: usize,
    db: Option<&AclDatabase>,
) -> Result<DecodedAcl> {
    let clip = decode_raw_acl_clip_with_db(bytes, db)?;
    let rate = clip.sample_rate;
    let num_samples = clip.num_samples;
    let times: Vec<f32> = (0..num_samples).map(|f| f as f32 / rate).collect();

    let mut seen = vec![false; num_bones];
    let mut tracks = Vec::new();
    for (track_idx, (trans_opt, rot_opt, scales)) in clip.tracks.into_iter().enumerate() {
        let skel_bone = super::anim::track_bone_index(track_to_skeleton, track_idx);
        let Ok(bone) = usize::try_from(skel_bone) else {
            continue;
        };
        if bone >= num_bones || seen[bone] {
            continue;
        }
        seen[bone] = true;
        tracks.push(IrBoneTrack {
            bone,
            times: times.clone(),
            rotations: rot_opt.unwrap_or_else(|| vec![[0.0, 0.0, 0.0, 1.0]; num_samples]),
            translations: trans_opt.unwrap_or_else(|| vec![[0.0, 0.0, 0.0]; num_samples]),
            scales,
        });
    }

    Ok(DecodedAcl {
        num_frames: num_samples as i32,
        rate,
        tracks,
    })
}

/// Decompress inline or stripped-keyframe ACL `compressed_tracks` bytes into raw
/// per-track transform arrays (before skeleton bone remapping).
#[allow(dead_code)]
pub(crate) fn decode_raw_acl_clip(bytes: &[u8]) -> Result<RawAclClip> {
    decode_raw_acl_clip_with_db(bytes, None)
}

/// Decompress ACL `compressed_tracks` bytes into raw per-track transform
/// arrays, resolving `has_database` chunks from `db` when present.
pub(crate) fn decode_raw_acl_clip_with_db(
    bytes: &[u8],
    db: Option<&AclDatabase>,
) -> Result<RawAclClip> {
    // UE wraps `acl::raw_buffer_header` (8B: size + hash) immediately before
    // `tracks_header`, or occasionally adds a 4-8B codec prefix.
    let th_off = [8usize, 0, 4, 12, 16]
        .into_iter()
        .find(|&off| {
            off.checked_add(24).is_some_and(|e| e <= bytes.len())
                && read_u32_le(bytes, off).ok() == Some(ACL_TAG)
        })
        .ok_or_else(|| {
            ParseError::Unsupported("not a recognized ACL compressed_tracks buffer".into())
        })?;

    let version = read_u16_le(bytes, th_off + 4)?;
    if !(7..=10).contains(&version) {
        return Err(ParseError::Unsupported(format!(
            "unsupported ACL compressed_tracks version {version} (expected 7..=10)"
        )));
    }
    let _algorithm_type = *bytes.get(th_off + 6).ok_or(eof(th_off + 6))?;
    let track_type = *bytes.get(th_off + 7).ok_or(eof(th_off + 7))?;
    if track_type != TRACK_TYPE_QVVF {
        return Err(ParseError::Unsupported(format!(
            "unsupported ACL track type {track_type} (expected qvvf = 12)"
        )));
    }

    let num_tracks = read_u32_le(bytes, th_off + 8)? as usize;
    let num_samples = read_u32_le(bytes, th_off + 12)? as usize;
    let sample_rate_raw = read_f32_le(bytes, th_off + 16)?;
    let sample_rate = if sample_rate_raw.is_finite() && sample_rate_raw > 0.0 {
        sample_rate_raw
    } else {
        30.0
    };
    let misc_packed = read_u32_le(bytes, th_off + 20)?;

    if num_tracks == 0 || num_tracks > MAX_TRACKS {
        return Err(ParseError::InvalidData {
            offset: (th_off + 8) as u64,
            message: format!("implausible ACL track count {num_tracks}"),
        });
    }
    if num_samples == 0 || num_samples > MAX_SAMPLES {
        return Err(ParseError::InvalidData {
            offset: (th_off + 12) as u64,
            message: format!("implausible ACL sample count {num_samples}"),
        });
    }
    if num_tracks.saturating_mul(num_samples) > MAX_TOTAL_ELEMENTS {
        return Err(ParseError::InvalidData {
            offset: (th_off + 8) as u64,
            message: format!("ACL track*sample grid ({num_tracks}*{num_samples}) exceeds limit"),
        });
    }

    let has_scale = (misc_packed & 1) != 0;
    // Bit 1 selects zero for additive clips and one for ordinary clips.
    let default_scale = [((misc_packed >> 1) & 1) as f32; 3];
    let scale_format = ((misc_packed >> 2) & 1) as u8;
    let trans_format = ((misc_packed >> 3) & 1) as u8;
    let rot_format = ((misc_packed >> 4) & 0xF) as u8;
    let has_database = (misc_packed & (1 << 8)) != 0;
    let has_stripped_keyframes = (misc_packed & (1 << 10)) != 0;
    let is_stripped = has_database || has_stripped_keyframes;

    if has_database && db.is_none() {
        return Err(ParseError::Unsupported(
            "ACL animations streamed from an AnimationDatabase require a companion database asset"
                .into(),
        ));
    }
    if !matches!(
        rot_format,
        ROT_FMT_QUATF_FULL | ROT_FMT_QUATF_DROP_W_FULL | ROT_FMT_QUATF_DROP_W_VARIABLE
    ) {
        return Err(ParseError::Unsupported(format!(
            "unsupported ACL rotation format {rot_format}"
        )));
    }
    if !matches!(trans_format, VEC_FMT_FULL | VEC_FMT_VARIABLE) {
        return Err(ParseError::Unsupported(format!(
            "unsupported ACL translation format {trans_format}"
        )));
    }
    if has_scale && !matches!(scale_format, VEC_FMT_FULL | VEC_FMT_VARIABLE) {
        return Err(ParseError::Unsupported(format!(
            "unsupported ACL scale format {scale_format}"
        )));
    }

    let clip_hash = if th_off >= 8 {
        let raw_size = read_u32_le(bytes, th_off - 8)? as usize;
        let raw_hash = read_u32_le(bytes, th_off - 4)?;
        if raw_hash != 0 {
            raw_hash
        } else {
            let end = if raw_size >= 8 {
                (th_off - 8).saturating_add(raw_size).min(bytes.len())
            } else {
                bytes.len()
            };
            fnv1a_32(&bytes[th_off..end])
        }
    } else {
        fnv1a_32(&bytes[th_off..])
    };

    // transform_tracks_header starts immediately after tracks_header (24 bytes).
    let tth_off = th_off + 24;
    if tth_off + 52 > bytes.len() {
        return Err(eof(tth_off + 52));
    }

    let num_segments = read_u32_le(bytes, tth_off)? as usize;
    if num_segments == 0 || num_segments > MAX_SEGMENTS {
        return Err(ParseError::InvalidData {
            offset: tth_off as u64,
            message: format!("implausible ACL segment count {num_segments}"),
        });
    }
    let num_anim_var_sub_tracks = read_u32_le(bytes, tth_off + 4)? as usize;
    let num_anim_rot = read_u32_le(bytes, tth_off + 8)? as usize;
    let num_anim_trans = read_u32_le(bytes, tth_off + 12)? as usize;
    let num_anim_scale = read_u32_le(bytes, tth_off + 16)? as usize;
    let _num_const_rot = read_u32_le(bytes, tth_off + 20)? as usize;
    let _num_const_trans = read_u32_le(bytes, tth_off + 24)? as usize;
    let _num_const_scale = read_u32_le(bytes, tth_off + 28)? as usize;
    let db_hdr_rel = read_u32_le(bytes, tth_off + 32)?;
    let seg_hdrs_rel = read_u32_le(bytes, tth_off + 36)? as usize;
    let sub_types_rel = read_u32_le(bytes, tth_off + 40)? as usize;
    let const_data_rel = read_u32_le(bytes, tth_off + 44)? as usize;
    let clip_range_rel = read_u32_le(bytes, tth_off + 48)? as usize;

    let db_clip_hdr_off = if has_database {
        if let Some(d) = db {
            if !d.clip_header_offsets.is_empty() && !d.has_clip(clip_hash) {
                return Err(bad_data(
                    tth_off,
                    format!("ACL clip hash 0x{clip_hash:08x} missing from database"),
                ));
            }
        }
        if db_hdr_rel == u32::MAX {
            return Err(bad_data(
                tth_off + 32,
                "invalid ACL tracks_database_header offset 0xFFFFFFFF",
            ));
        }
        if db_hdr_rel != 0 {
            let hdr_off = checked_add(tth_off, db_hdr_rel as usize, "tracks_database_header")?;
            Some(read_u32_le(bytes, hdr_off)?)
        } else {
            db.and_then(|d| d.clip_header_offsets.get(&clip_hash).copied())
        }
    } else {
        None
    };

    // 1. Decode packed_sub_track_types (MSB-first 2 bits per track, 16 per u32).
    let words_per_type = num_tracks.div_ceil(16);
    let num_type_groups = if has_scale { 3 } else { 2 };
    let total_type_words = words_per_type
        .checked_mul(num_type_groups)
        .ok_or_else(|| bad_data(tth_off + 40, "ACL sub-track word count overflow"))?;
    let sub_types_off = checked_add(tth_off, sub_types_rel, "sub_track_types")?;
    if sub_types_off + total_type_words * 4 > bytes.len() {
        return Err(eof(sub_types_off + total_type_words * 4));
    }

    let mut rot_types = Vec::with_capacity(num_tracks);
    let mut trans_types = Vec::with_capacity(num_tracks);
    let mut scale_types = Vec::with_capacity(if has_scale { num_tracks } else { 0 });
    for i in 0..num_tracks {
        rot_types.push(read_subtrack_type(bytes, sub_types_off, i)?);
        trans_types.push(read_subtrack_type(
            bytes,
            sub_types_off + words_per_type * 4,
            i,
        )?);
        if has_scale {
            scale_types.push(read_subtrack_type(
                bytes,
                sub_types_off + 2 * words_per_type * 4,
                i,
            )?);
        }
    }

    // 2. Decode constant_track_data (rotations, translations, then scales).
    let mut const_pos = checked_add(tth_off, const_data_rel, "constant_track_data")?;
    let mut const_rots = vec![[0.0f32, 0.0, 0.0, 1.0]; num_tracks];
    let mut const_trans = vec![[0.0f32; 3]; num_tracks];
    let mut const_scale = vec![default_scale; scale_types.len()];
    let const_rot_tracks: Vec<usize> = rot_types
        .iter()
        .enumerate()
        .filter_map(|(i, &ty)| (ty == SUBTRACK_CONSTANT).then_some(i))
        .collect();
    if rot_format == ROT_FMT_QUATF_FULL {
        for &track_idx in &const_rot_tracks {
            let q = [
                read_f32_le(bytes, const_pos)?,
                read_f32_le(bytes, const_pos + 4)?,
                read_f32_le(bytes, const_pos + 8)?,
                read_f32_le(bytes, const_pos + 12)?,
            ];
            const_pos += 16;
            const_rots[track_idx] = normalize_quat(q);
        }
    } else {
        for chunk in const_rot_tracks.chunks(4) {
            let g = chunk.len();
            let need = g * 12;
            if const_pos.checked_add(need).is_none_or(|e| e > bytes.len()) {
                return Err(eof(const_pos.saturating_add(need)));
            }
            for (lane, &track_idx) in chunk.iter().enumerate() {
                let x = read_f32_le(bytes, const_pos + lane * 4)?;
                let y = read_f32_le(bytes, const_pos + (g + lane) * 4)?;
                let z = read_f32_le(bytes, const_pos + (2 * g + lane) * 4)?;
                const_rots[track_idx] = quat_from_positive_w(x, y, z);
            }
            const_pos += need;
        }
    }
    for (types, values) in [
        (&trans_types, &mut const_trans),
        (&scale_types, &mut const_scale),
    ] {
        for (i, &ty) in types.iter().enumerate() {
            if ty == SUBTRACK_CONSTANT {
                values[i] = [
                    read_f32_le(bytes, const_pos)?,
                    read_f32_le(bytes, const_pos + 4)?,
                    read_f32_le(bytes, const_pos + 8)?,
                ];
                const_pos += 12;
            }
        }
    }

    // Validate sub-track counts BEFORE reserving/allocating clip_range or sample buffers.
    let anim_rot_tracks: Vec<usize> = rot_types
        .iter()
        .enumerate()
        .filter_map(|(i, &ty)| (ty == SUBTRACK_ANIMATED).then_some(i))
        .collect();
    let anim_trans_tracks: Vec<usize> = trans_types
        .iter()
        .enumerate()
        .filter_map(|(i, &ty)| (ty == SUBTRACK_ANIMATED).then_some(i))
        .collect();

    let anim_scale_tracks: Vec<usize> = scale_types
        .iter()
        .enumerate()
        .filter_map(|(i, &ty)| (ty == SUBTRACK_ANIMATED).then_some(i))
        .collect();
    if anim_scale_tracks.len() != num_anim_scale {
        return Err(bad_data(tth_off, "ACL animated scale count mismatch"));
    }
    if anim_rot_tracks.len() != num_anim_rot || anim_trans_tracks.len() != num_anim_trans {
        return Err(bad_data(
            tth_off,
            format!(
                "ACL animated sub-track count mismatch: rot {}/{} trans {}/{}",
                anim_rot_tracks.len(),
                num_anim_rot,
                anim_trans_tracks.len(),
                num_anim_trans
            ),
        ));
    }
    let var_rot_count = if rot_format == ROT_FMT_QUATF_DROP_W_VARIABLE {
        num_anim_rot
    } else {
        0
    };
    let var_trans_count = if trans_format == VEC_FMT_VARIABLE {
        num_anim_trans
    } else {
        0
    };
    let var_scale_count = if has_scale && scale_format == VEC_FMT_VARIABLE {
        num_anim_scale
    } else {
        0
    };
    let unpadded_var = var_rot_count + var_trans_count + var_scale_count;
    let padded_var = align_up(var_rot_count, 4) + var_trans_count + var_scale_count;
    let rot_fmt_slots = if num_anim_var_sub_tracks == padded_var {
        align_up(var_rot_count, 4)
    } else if num_anim_var_sub_tracks == unpadded_var {
        var_rot_count
    } else {
        return Err(bad_data(
            tth_off,
            format!(
                "ACL variable sub-track count {} does not match sum {} (or padded {})",
                num_anim_var_sub_tracks, unpadded_var, padded_var
            ),
        ));
    };

    // 3. Decode clip_range_data (rotations if variable in <=4-wide SOA groups, then variable translations and scales in AOS).
    let mut clip_pos = checked_add(tth_off, clip_range_rel, "clip_range_data")?;
    let mut clip_rot_ranges = Vec::new();
    if rot_format == ROT_FMT_QUATF_DROP_W_VARIABLE {
        let need = num_anim_rot
            .checked_mul(24)
            .ok_or_else(|| bad_data(clip_pos, "ACL rot clip range overflow"))?;
        if clip_pos.checked_add(need).is_none_or(|e| e > bytes.len()) {
            return Err(eof(clip_pos.saturating_add(need)));
        }
        clip_rot_ranges.reserve(num_anim_rot);
        let mut rem = num_anim_rot;
        while rem > 0 {
            let g = rem.min(4);
            for lane in 0..g {
                let min = [
                    read_f32_le(bytes, clip_pos + lane * 4)?,
                    read_f32_le(bytes, clip_pos + (g + lane) * 4)?,
                    read_f32_le(bytes, clip_pos + (2 * g + lane) * 4)?,
                ];
                let ext = [
                    read_f32_le(bytes, clip_pos + (3 * g + lane) * 4)?,
                    read_f32_le(bytes, clip_pos + (4 * g + lane) * 4)?,
                    read_f32_le(bytes, clip_pos + (5 * g + lane) * 4)?,
                ];
                clip_rot_ranges.push((min, ext));
            }
            clip_pos += g * 24;
            rem -= g;
        }
    }
    let mut read_vector_ranges = |count: usize| -> Result<Vec<_>> {
        let need = count
            .checked_mul(24)
            .ok_or_else(|| bad_data(clip_pos, "ACL vector clip range overflow"))?;
        if need != 0 && clip_pos.saturating_add(need) > bytes.len() {
            return Err(eof(clip_pos.saturating_add(need)));
        }
        let mut ranges = Vec::with_capacity(count);
        for _ in 0..count {
            ranges.push(read_range6(bytes, clip_pos)?);
            clip_pos += 24;
        }
        Ok(ranges)
    };
    let clip_trans_ranges = read_vector_ranges(var_trans_count)?;
    let clip_scale_ranges = read_vector_ranges(var_scale_count)?;

    // 4. Parse & validate segment_start_indices + segment_headers before sample allocations.
    let mut seg_starts = Vec::with_capacity(num_segments + 1);
    if num_segments > 1 {
        let starts_off = tth_off + 52;
        let need = (num_segments + 1) * 4;
        if starts_off + need > bytes.len() {
            return Err(eof(starts_off + need));
        }
        for s in 0..=num_segments {
            let raw = read_u32_le(bytes, starts_off + s * 4)?;
            let mapped = if s == num_segments && raw == u32::MAX {
                num_samples
            } else {
                if raw == u32::MAX {
                    return Err(bad_data(
                        starts_off + s * 4,
                        "invalid ACL segment_start_indices sentinel before end",
                    ));
                }
                raw as usize
            };
            seg_starts.push(mapped);
        }
        if seg_starts[0] != 0
            || seg_starts[num_segments] != num_samples
            || seg_starts.windows(2).any(|w| w[0] >= w[1])
        {
            return Err(bad_data(
                starts_off,
                "invalid ACL segment_start_indices sequence",
            ));
        }
    } else {
        seg_starts.push(0);
        seg_starts.push(num_samples);
    }

    if num_segments > 1
        && rot_format == ROT_FMT_QUATF_DROP_W_VARIABLE
        && rot_fmt_slots < align_up(var_rot_count, 4)
    {
        return Err(bad_data(
            tth_off,
            format!(
                "ACL multi-segment variable rotation slots {rot_fmt_slots} not 4-aligned for {var_rot_count} rotations"
            ),
        ));
    }

    let seg_hdr_stride = if is_stripped { 20 } else { 16 };
    let seg_hdrs_off = checked_add(tth_off, seg_hdrs_rel, "segment_headers")?;
    let seg_hdrs_end = seg_hdrs_off
        .checked_add(num_segments * seg_hdr_stride)
        .ok_or_else(|| bad_data(seg_hdrs_off, "ACL segment headers overflow"))?;
    if seg_hdrs_end > bytes.len() {
        return Err(eof(seg_hdrs_end));
    }

    struct SegHdr {
        pose_bits: usize,
        seg_data_off: usize,
        range_off: usize,
        anim_off: usize,
        tier0_mask: u32,
        tier1: Option<DbSegmentEntry>,
        tier2: Option<DbSegmentEntry>,
    }
    let mut segs = Vec::with_capacity(num_segments);
    for s in 0..num_segments {
        let base = seg_hdrs_off + s * seg_hdr_stride;
        let pose_bits = read_u32_le(bytes, base)? as usize;
        let seg_data_rel = read_u32_le(bytes, base + 12)? as usize;
        let seg_data_off = checked_add(tth_off, seg_data_rel, "segment_data")?;
        let local_frames = seg_starts[s + 1].saturating_sub(seg_starts[s]);
        if is_stripped && local_frames > 32 {
            return Err(bad_data(
                base,
                format!("stripped ACL segment {s} has {local_frames} frames (> 32)"),
            ));
        }
        let (tier0_mask, stored_tier0) = if is_stripped {
            let mask = read_u32_le(bytes, base + 16)?;
            (mask, mask.count_ones() as usize)
        } else {
            (u32::MAX, local_frames)
        };
        let need_anim_bits = stored_tier0
            .checked_mul(pose_bits)
            .ok_or_else(|| bad_data(base, "ACL segment bit size overflow"))?;
        let fmt_end_rel = checked_add(seg_data_rel, num_anim_var_sub_tracks, "segment_fmt_end")?;
        let range_rel = align_up(fmt_end_rel, 2);
        let seg_ranges_bytes = if num_segments > 1 {
            num_anim_var_sub_tracks
                .checked_mul(6)
                .ok_or_else(|| bad_data(seg_data_off, "ACL segment range overflow"))?
        } else {
            0
        };
        let range_end_rel = checked_add(range_rel, seg_ranges_bytes, "segment_range_end")?;
        let anim_rel = align_up(range_end_rel, 4);
        let range_off = checked_add(tth_off, range_rel, "segment_range_data")?;
        let anim_off = checked_add(tth_off, anim_rel, "animated_data")?;
        let need_bytes = checked_add(anim_off, need_anim_bits.div_ceil(8), "segment_data_end")?;
        if need_bytes > bytes.len() {
            return Err(eof(need_bytes));
        }

        let (tier1, tier2) = if has_database {
            let database = db.expect("checked db.is_some() for has_database");
            let seg_hdr_off = match db_clip_hdr_off {
                Some(c_off) => {
                    let off = u32::try_from(s)
                        .ok()
                        .and_then(|si| si.checked_mul(16))
                        .and_then(|o| o.checked_add(8))
                        .and_then(|o| c_off.checked_add(o))
                        .ok_or_else(|| {
                            bad_data(base, "ACL database segment_header_offset overflow")
                        })?;
                    Some(off)
                }
                None => None,
            };
            let t1 = database.lookup_tier(0, clip_hash, seg_hdr_off, s);
            let t2 = database.lookup_tier(1, clip_hash, seg_hdr_off, s);
            if let Some(e1) = t1 {
                let bits = (e1.sample_indices.count_ones() as usize)
                    .checked_mul(pose_bits)
                    .ok_or_else(|| bad_data(base, "ACL tier 1 bit size overflow"))?;
                let end = checked_add(
                    e1.samples_offset as usize,
                    bits.div_ceil(8),
                    "tier1_samples",
                )?;
                if end > database.medium_bulk.len() {
                    return Err(eof(end));
                }
            }
            if let Some(e2) = t2 {
                let bits = (e2.sample_indices.count_ones() as usize)
                    .checked_mul(pose_bits)
                    .ok_or_else(|| bad_data(base, "ACL tier 2 bit size overflow"))?;
                let end = checked_add(
                    e2.samples_offset as usize,
                    bits.div_ceil(8),
                    "tier2_samples",
                )?;
                if end > database.low_bulk.len() {
                    return Err(eof(end));
                }
            }
            (t1, t2)
        } else {
            (None, None)
        };

        segs.push(SegHdr {
            pose_bits,
            seg_data_off,
            range_off,
            anim_off,
            tier0_mask,
            tier1,
            tier2,
        });
    }

    // Pre-allocate decoded track outputs (None = default bone bind pose).
    let mut out_trans: Vec<Option<Vec<[f32; 3]>>> = (0..num_tracks)
        .map(|i| match trans_types[i] {
            SUBTRACK_CONSTANT => Some(vec![const_trans[i]; num_samples]),
            SUBTRACK_ANIMATED => Some(vec![[0.0; 3]; num_samples]),
            _ => None,
        })
        .collect();
    let mut out_rots: Vec<Option<Vec<[f32; 4]>>> = (0..num_tracks)
        .map(|i| match rot_types[i] {
            SUBTRACK_CONSTANT => Some(vec![const_rots[i]; num_samples]),
            SUBTRACK_ANIMATED => Some(vec![[0.0, 0.0, 0.0, 1.0]; num_samples]),
            _ => None,
        })
        .collect();

    let mut out_scales: Vec<Option<Vec<[f32; 3]>>> = scale_types
        .iter()
        .enumerate()
        .map(|(i, &ty)| match ty {
            SUBTRACK_ANIMATED => Some(vec![default_scale; num_samples]),
            // Explicit unit keys can override a non-unit bind scale after remapping.
            SUBTRACK_CONSTANT => Some(vec![const_scale[i]; num_samples]),
            _ => None,
        })
        .collect();

    // 5. Decompress each segment.
    for (seg_idx, seg) in segs.iter().enumerate() {
        let start = seg_starts[seg_idx].min(num_samples);
        let end = seg_starts[seg_idx + 1].min(num_samples);
        if start >= end {
            continue;
        }
        let local_frames = end - start;
        let seg_off = seg.seg_data_off;
        let fmt_bytes = num_anim_var_sub_tracks;
        let seg_ranges_bytes = if num_segments > 1 {
            num_anim_var_sub_tracks * 6
        } else {
            0
        };
        let fmt_slice = &bytes[seg_off..seg_off + fmt_bytes];
        let range_slice = if num_segments > 1 {
            &bytes[seg.range_off..seg.range_off + seg_ranges_bytes]
        } else {
            &[]
        };
        let anim_slice = &bytes[seg.anim_off..];

        let mut seg_rot_ranges = Vec::new();
        if num_segments > 1 && rot_format == ROT_FMT_QUATF_DROP_W_VARIABLE {
            seg_rot_ranges.reserve(var_rot_count);
            for r in 0..var_rot_count {
                seg_rot_ranges.push(read_seg_rot_range_soa(range_slice, r));
            }
        }
        // Variable vector slots follow padded rotations, translations before scales.
        let seg_vec_ranges: Vec<_> = if num_segments > 1 {
            (0..var_trans_count + var_scale_count)
                .map(|i| read_seg_range6(range_slice, (rot_fmt_slots + i) * 6))
                .collect()
        } else {
            Vec::new()
        };

        let mut decode_pose_into = |sample_slice: &[u8],
                                    sample_ordinal: usize,
                                    frame: usize|
         -> Result<()> {
            let mut bit = sample_ordinal * seg.pose_bits;

            // Rotations first.
            for (r_idx, &track_idx) in anim_rot_tracks.iter().enumerate() {
                let q = match rot_format {
                    ROT_FMT_QUATF_FULL => {
                        let x = f32::from_bits(read_bits_be(sample_slice, bit, 32)? as u32);
                        let y = f32::from_bits(read_bits_be(sample_slice, bit + 32, 32)? as u32);
                        let z = f32::from_bits(read_bits_be(sample_slice, bit + 64, 32)? as u32);
                        let w = f32::from_bits(read_bits_be(sample_slice, bit + 96, 32)? as u32);
                        bit += 128;
                        normalize_quat([x, y, z, w])
                    }
                    ROT_FMT_QUATF_DROP_W_FULL => {
                        let x = f32::from_bits(read_bits_be(sample_slice, bit, 32)? as u32);
                        let y = f32::from_bits(read_bits_be(sample_slice, bit + 32, 32)? as u32);
                        let z = f32::from_bits(read_bits_be(sample_slice, bit + 64, 32)? as u32);
                        bit += 96;
                        quat_from_positive_w(x, y, z)
                    }
                    ROT_FMT_QUATF_DROP_W_VARIABLE => {
                        let num_bits =
                            lookup_bit_rate_for_version(version, fmt_slice[r_idx], seg_off)?;
                        let (mut x, mut y, mut z) = if num_bits == 0 {
                            if num_segments > 1 {
                                unpack_rot_u48_soa_from_range(range_slice, r_idx)
                            } else {
                                (0.5, 0.5, 0.5)
                            }
                        } else if num_bits == 32 {
                            let x = f32::from_bits(read_bits_be(sample_slice, bit, 32)? as u32);
                            let y =
                                f32::from_bits(read_bits_be(sample_slice, bit + 32, 32)? as u32);
                            let z =
                                f32::from_bits(read_bits_be(sample_slice, bit + 64, 32)? as u32);
                            bit += 96;
                            (x, y, z)
                        } else {
                            let vx = read_bits_norm_be(sample_slice, bit, num_bits)?;
                            let vy = read_bits_norm_be(sample_slice, bit + num_bits, num_bits)?;
                            let vz = read_bits_norm_be(sample_slice, bit + num_bits * 2, num_bits)?;
                            bit += num_bits * 3;
                            (vx, vy, vz)
                        };
                        if num_bits != 32 {
                            if num_segments > 1 && num_bits != 0 {
                                let (min, ext) = seg_rot_ranges[r_idx];
                                x = min[0] + ext[0] * x;
                                y = min[1] + ext[1] * y;
                                z = min[2] + ext[2] * z;
                            }
                            let (cmin, cext) = clip_rot_ranges[r_idx];
                            x = cmin[0] + cext[0] * x;
                            y = cmin[1] + cext[1] * y;
                            z = cmin[2] + cext[2] * z;
                        }
                        quat_from_positive_w(x, y, z)
                    }
                    _ => unreachable!(),
                };
                if let Some(vec) = out_rots[track_idx].as_mut() {
                    vec[frame] = q;
                }
            }

            for (format, tracks, ranges, first_slot, output) in [
                (
                    trans_format,
                    &anim_trans_tracks,
                    &clip_trans_ranges,
                    0,
                    &mut out_trans,
                ),
                (
                    scale_format,
                    &anim_scale_tracks,
                    &clip_scale_ranges,
                    var_trans_count,
                    &mut out_scales,
                ),
            ] {
                for (idx, &track_idx) in tracks.iter().enumerate() {
                    let slot = first_slot + idx;
                    let v = match format {
                        VEC_FMT_FULL => {
                            let x = f32::from_bits(read_bits_be(sample_slice, bit, 32)? as u32);
                            let y =
                                f32::from_bits(read_bits_be(sample_slice, bit + 32, 32)? as u32);
                            let z =
                                f32::from_bits(read_bits_be(sample_slice, bit + 64, 32)? as u32);
                            bit += 96;
                            [x, y, z]
                        }
                        VEC_FMT_VARIABLE => {
                            let num_bits = lookup_bit_rate_for_version(
                                version,
                                fmt_slice[rot_fmt_slots + slot],
                                seg_off,
                            )?;
                            let (mut x, mut y, mut z) = if num_bits == 0 {
                                if num_segments > 1 {
                                    unpack_vec_u48_le_from_range(
                                        range_slice,
                                        (rot_fmt_slots + slot) * 6,
                                    )
                                } else {
                                    (0.5, 0.5, 0.5)
                                }
                            } else if num_bits == 32 {
                                let x = f32::from_bits(read_bits_be(sample_slice, bit, 32)? as u32);
                                let y = f32::from_bits(
                                    read_bits_be(sample_slice, bit + 32, 32)? as u32
                                );
                                let z = f32::from_bits(
                                    read_bits_be(sample_slice, bit + 64, 32)? as u32
                                );
                                bit += 96;
                                (x, y, z)
                            } else {
                                let vx = read_bits_norm_be(sample_slice, bit, num_bits)?;
                                let vy = read_bits_norm_be(sample_slice, bit + num_bits, num_bits)?;
                                let vz =
                                    read_bits_norm_be(sample_slice, bit + num_bits * 2, num_bits)?;
                                bit += num_bits * 3;
                                (vx, vy, vz)
                            };
                            if num_bits != 32 {
                                if num_segments > 1 && num_bits != 0 {
                                    let (min, ext) = seg_vec_ranges[slot];
                                    x = min[0] + ext[0] * x;
                                    y = min[1] + ext[1] * y;
                                    z = min[2] + ext[2] * z;
                                }
                                let (cmin, cext) = ranges[idx];
                                x = cmin[0] + cext[0] * x;
                                y = cmin[1] + cext[1] * y;
                                z = cmin[2] + cext[2] * z;
                            }
                            [x, y, z]
                        }
                        _ => unreachable!(),
                    };
                    if let Some(vec) = output[track_idx].as_mut() {
                        vec[frame] = v;
                    }
                }
            }
            if bit > (sample_ordinal + 1) * seg.pose_bits {
                return Err(bad_data(seg_off, "ACL channels exceed the pose stride"));
            }
            Ok(())
        };

        if !is_stripped {
            for frame in start..end {
                let local_f = frame - start;
                decode_pose_into(anim_slice, local_f, frame)?;
            }
        } else {
            let valid_bits = if local_frames == 32 {
                u32::MAX
            } else {
                !((u32::MAX) >> local_frames)
            };
            let t0_mask = seg.tier0_mask & valid_bits;
            let t1_mask = seg.tier1.map_or(0, |e| e.sample_indices) & valid_bits;
            let t2_mask = seg.tier2.map_or(0, |e| e.sample_indices) & valid_bits;
            let avail = t0_mask | t1_mask | t2_mask;

            // Pass 1: decode all stored poses from tier 1 (medium), tier 2 (low), or tier 0 (clip).
            for local_f in 0..local_frames {
                let bit_mask = 1u32 << (31 - local_f);
                let frame = start + local_f;
                if (t1_mask & bit_mask) != 0 {
                    let e1 = seg.tier1.unwrap();
                    let k = packed_sample_ordinal(seg.tier1.unwrap().sample_indices, local_f);
                    let t1_slice = &db.unwrap().medium_bulk[e1.samples_offset as usize..];
                    decode_pose_into(t1_slice, k, frame)?;
                } else if (t2_mask & bit_mask) != 0 {
                    let e2 = seg.tier2.unwrap();
                    let k = packed_sample_ordinal(seg.tier2.unwrap().sample_indices, local_f);
                    let t2_slice = &db.unwrap().low_bulk[e2.samples_offset as usize..];
                    decode_pose_into(t2_slice, k, frame)?;
                } else if (t0_mask & bit_mask) != 0 {
                    let k = packed_sample_ordinal(seg.tier0_mask, local_f);
                    decode_pose_into(anim_slice, k, frame)?;
                }
            }

            // Pass 2: temporally interpolate missing (stripped/unloaded) frames.
            for local_f in 0..local_frames {
                let bit_mask = 1u32 << (31 - local_f);
                if (avail & bit_mask) != 0 {
                    continue;
                }
                let cand0 = avail & (0xFFFF_FFFFu32 << (31 - local_f));
                let cand1 = avail & (0xFFFF_FFFFu32 >> local_f);
                if cand0 == 0 || cand1 == 0 {
                    return Err(bad_data(
                        seg_off,
                        format!(
                            "stripped ACL segment {seg_idx} missing bracketing keyframes at local frame {local_f}"
                        ),
                    ));
                }
                let prev = (31 - cand0.trailing_zeros()) as usize;
                let next = cand1.leading_zeros() as usize;
                if prev >= local_f || next <= local_f || next >= local_frames {
                    return Err(bad_data(
                        seg_off,
                        format!("invalid stripped ACL bracket ({prev}, {next}) for local frame {local_f}"),
                    ));
                }
                let alpha = (local_f - prev) as f32 / (next - prev) as f32;
                let f0 = start + prev;
                let f1 = start + next;
                let frame = start + local_f;

                for &track_idx in &anim_rot_tracks {
                    if let Some(vec) = out_rots[track_idx].as_mut() {
                        vec[frame] = nlerp_quat(vec[f0], vec[f1], alpha);
                    }
                }
                for (tracks, output) in [
                    (&anim_trans_tracks, &mut out_trans),
                    (&anim_scale_tracks, &mut out_scales),
                ] {
                    for &track_idx in tracks {
                        if let Some(vec) = output[track_idx].as_mut() {
                            vec[frame] = lerp_vec3(vec[f0], vec[f1], alpha);
                        }
                    }
                }
            }
        }
    }

    let is_additive_scale = default_scale[0] == 0.0;
    let mut scales = out_scales.into_iter();
    let tracks = out_trans
        .into_iter()
        .zip(out_rots)
        .map(|(trans, rot)| {
            let scale = scales
                .next()
                .flatten()
                .map(|mut keys| {
                    // Additive ACL clips store scale deltas relative to 0 (meaning 1 + delta);
                    // convert to absolute scale so downstream exporters never collapse bones to 0.
                    if is_additive_scale {
                        for s in &mut keys {
                            s[0] += 1.0;
                            s[1] += 1.0;
                            s[2] += 1.0;
                        }
                    }
                    keys
                })
                .unwrap_or_default();
            (trans, rot, scale)
        })
        .collect();
    Ok(RawAclClip {
        num_samples,
        sample_rate,
        tracks,
    })
}

fn read_subtrack_type(bytes: &[u8], base: usize, track_idx: usize) -> Result<u8> {
    let word = read_u32_le(bytes, base + (track_idx / 16) * 4)?;
    let shift = (15 - (track_idx % 16)) * 2;
    Ok(((word >> shift) & 0x3) as u8)
}

fn read_range6(bytes: &[u8], offset: usize) -> Result<([f32; 3], [f32; 3])> {
    Ok((
        [
            read_f32_le(bytes, offset)?,
            read_f32_le(bytes, offset + 4)?,
            read_f32_le(bytes, offset + 8)?,
        ],
        [
            read_f32_le(bytes, offset + 12)?,
            read_f32_le(bytes, offset + 16)?,
            read_f32_le(bytes, offset + 20)?,
        ],
    ))
}

fn read_seg_rot_range_soa(range: &[u8], r_idx: usize) -> ([f32; 3], [f32; 3]) {
    let grp = (r_idx / 4) * 24;
    let lane = r_idx % 4;
    let s = 1.0 / 255.0;
    (
        [
            range[grp + lane] as f32 * s,
            range[grp + 4 + lane] as f32 * s,
            range[grp + 8 + lane] as f32 * s,
        ],
        [
            range[grp + 12 + lane] as f32 * s,
            range[grp + 16 + lane] as f32 * s,
            range[grp + 20 + lane] as f32 * s,
        ],
    )
}

fn read_seg_range6(range: &[u8], off: usize) -> ([f32; 3], [f32; 3]) {
    let s = 1.0 / 255.0;
    (
        [
            range[off] as f32 * s,
            range[off + 1] as f32 * s,
            range[off + 2] as f32 * s,
        ],
        [
            range[off + 3] as f32 * s,
            range[off + 4] as f32 * s,
            range[off + 5] as f32 * s,
        ],
    )
}

fn unpack_rot_u48_soa_from_range(range: &[u8], r_idx: usize) -> (f32, f32, f32) {
    let grp = (r_idx / 4) * 24;
    let lane = r_idx % 4;
    let x = (((range[grp + lane] as u16) << 8) | (range[grp + 4 + lane] as u16)) as f32 / 65535.0;
    let y =
        (((range[grp + 8 + lane] as u16) << 8) | (range[grp + 12 + lane] as u16)) as f32 / 65535.0;
    let z =
        (((range[grp + 16 + lane] as u16) << 8) | (range[grp + 20 + lane] as u16)) as f32 / 65535.0;
    (x, y, z)
}

fn unpack_vec_u48_le_from_range(range: &[u8], off: usize) -> (f32, f32, f32) {
    let x = u16::from_le_bytes([range[off], range[off + 1]]) as f32 / 65535.0;
    let y = u16::from_le_bytes([range[off + 2], range[off + 3]]) as f32 / 65535.0;
    let z = u16::from_le_bytes([range[off + 4], range[off + 5]]) as f32 / 65535.0;
    (x, y, z)
}

fn lookup_bit_rate_for_version(version: u16, rate_val: u8, off: usize) -> Result<usize> {
    if version == 7 {
        K_BIT_RATE_NUM_BITS_V0
            .get(rate_val as usize)
            .copied()
            .map(|b| b as usize)
            .ok_or_else(|| bad_data(off, format!("invalid ACL v7 bit-rate index {rate_val}")))
    } else if version == 8 {
        K_BIT_RATE_NUM_BITS
            .get(rate_val as usize)
            .copied()
            .map(|b| b as usize)
            .ok_or_else(|| bad_data(off, format!("invalid ACL v8 bit-rate index {rate_val}")))
    } else {
        // v02_01_99_1+ (version >= 9): 5-bit direct bit count (0..=23), 31 -> 32-bit raw.
        match rate_val & 0x1F {
            b @ 0..=23 => Ok(b as usize),
            31 => Ok(32),
            other => Err(bad_data(
                off,
                format!("invalid ACL v{version} bit-rate {other}"),
            )),
        }
    }
}

/// Packed tier sample ordinal for `local_f` (`0..32`) in MSB-first `sample_indices`.
#[inline]
fn packed_sample_ordinal(sample_indices: u32, local_f: usize) -> usize {
    (!((0xFFFF_FFFFu32) >> local_f) & sample_indices).count_ones() as usize
}

/// Hemisphere-checked NLERP matching `nfrechette/acl` `quatf.h`.
#[inline]
fn nlerp_quat(q0: [f32; 4], mut q1: [f32; 4], alpha: f32) -> [f32; 4] {
    let dot = q0[0] * q1[0] + q0[1] * q1[1] + q0[2] * q1[2] + q0[3] * q1[3];
    if dot < 0.0 {
        q1 = [-q1[0], -q1[1], -q1[2], -q1[3]];
    }
    let inv = 1.0 - alpha;
    normalize_quat([
        inv * q0[0] + alpha * q1[0],
        inv * q0[1] + alpha * q1[1],
        inv * q0[2] + alpha * q1[2],
        inv * q0[3] + alpha * q1[3],
    ])
}

#[inline]
fn lerp_vec3(a: [f32; 3], b: [f32; 3], alpha: f32) -> [f32; 3] {
    [
        a[0] + (b[0] - a[0]) * alpha,
        a[1] + (b[1] - a[1]) * alpha,
        a[2] + (b[2] - a[2]) * alpha,
    ]
}

/// Read `num_bits` (0..=32) MSB-first from big-endian packed bitstream `data`.
fn read_bits_be(data: &[u8], bit_offset: usize, num_bits: usize) -> Result<u64> {
    if num_bits == 0 {
        return Ok(0);
    }
    let end_byte = (bit_offset + num_bits - 1) / 8;
    if end_byte >= data.len() {
        return Err(eof(end_byte + 1));
    }
    let mut acc = 0u64;
    for k in 0..num_bits {
        let pos = bit_offset + k;
        let b = (data[pos >> 3] >> (7 - (pos & 7))) & 1;
        acc = (acc << 1) | (b as u64);
    }
    Ok(acc)
}

fn read_bits_norm_be(data: &[u8], bit_offset: usize, num_bits: usize) -> Result<f32> {
    let raw = read_bits_be(data, bit_offset, num_bits)?;
    let denom = ((1u64 << num_bits) - 1) as f32;
    Ok(raw as f32 / denom)
}

fn normalize_quat(q: [f32; 4]) -> [f32; 4] {
    let len = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt();
    if len > 1e-8 {
        [q[0] / len, q[1] / len, q[2] / len, q[3] / len]
    } else {
        [0.0, 0.0, 0.0, 1.0]
    }
}

fn quat_from_positive_w(x: f32, y: f32, z: f32) -> [f32; 4] {
    let w_sq = (1.0 - (x * x + y * y + z * z)).max(0.0);
    normalize_quat([x, y, z, w_sq.sqrt()])
}

fn align_up(v: usize, align: usize) -> usize {
    (v + (align - 1)) & !(align - 1)
}

fn checked_add(a: usize, b: usize, label: &str) -> Result<usize> {
    a.checked_add(b)
        .ok_or_else(|| bad_data(a, format!("ACL {label} offset overflow")))
}

fn eof(needed: usize) -> ParseError {
    ParseError::UnexpectedEof {
        offset: needed as u64,
        needed,
        available: 0,
    }
}

fn bad_data(offset: usize, message: impl Into<String>) -> ParseError {
    ParseError::InvalidData {
        offset: offset as u64,
        message: message.into(),
    }
}

fn read_u16_le(bytes: &[u8], offset: usize) -> Result<u16> {
    let s = bytes.get(offset..offset + 2).ok_or(eof(offset + 2))?;
    Ok(u16::from_le_bytes(s.try_into().unwrap()))
}

fn read_u32_le(bytes: &[u8], offset: usize) -> Result<u32> {
    let s = bytes.get(offset..offset + 4).ok_or(eof(offset + 4))?;
    Ok(u32::from_le_bytes(s.try_into().unwrap()))
}

fn read_f32_le(bytes: &[u8], offset: usize) -> Result<f32> {
    let s = bytes.get(offset..offset + 4).ok_or(eof(offset + 4))?;
    Ok(f32::from_le_bytes(s.try_into().unwrap()))
}

#[cfg(test)]
mod tests {
    use super::*;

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

    struct SynthClip<'a> {
        version: u16,
        rot_fmt: u8,
        trans_fmt: u8,
        num_tracks: u32,
        num_samples: u32,
        sample_rate: f32,
        has_database: bool,
        rot_types: &'a [u8],
        trans_types: &'a [u8],
        const_data: Vec<u8>,
        clip_ranges: Vec<u8>,
        seg_starts: Vec<u32>,
        segments: Vec<SynthSegment>, // (pose_bits, fmts, ranges, anim)
    }

    type SynthSegment = (u32, Vec<u8>, Vec<u8>, Vec<u8>);

    fn build_synth_acl(c: SynthClip<'_>) -> Vec<u8> {
        build_synth_acl_with_scales(c, &[])
    }

    fn build_synth_acl_with_scales(c: SynthClip<'_>, scales: &[u8]) -> Vec<u8> {
        let num_anim_scale = scales.iter().filter(|&&t| t == SUBTRACK_ANIMATED).count() as u32;
        let num_const_scale = scales.iter().filter(|&&t| t == SUBTRACK_CONSTANT).count() as u32;
        let misc = if scales.is_empty() { 0 } else { 0b111 } // has scale, unit default, variable
            | ((c.trans_fmt as u32 & 1) << 3)
            | ((c.rot_fmt as u32 & 0xF) << 4)
            | ((c.has_database as u32) << 8);
        let num_anim_rot = c
            .rot_types
            .iter()
            .filter(|&&t| t == SUBTRACK_ANIMATED)
            .count() as u32;
        let num_anim_trans = c
            .trans_types
            .iter()
            .filter(|&&t| t == SUBTRACK_ANIMATED)
            .count() as u32;
        let num_const_rot = c
            .rot_types
            .iter()
            .filter(|&&t| t == SUBTRACK_CONSTANT)
            .count() as u32;
        let num_const_trans = c
            .trans_types
            .iter()
            .filter(|&&t| t == SUBTRACK_CONSTANT)
            .count() as u32;
        let var_rot = if c.rot_fmt == ROT_FMT_QUATF_DROP_W_VARIABLE {
            num_anim_rot
        } else {
            0
        };
        let var_trans = if c.trans_fmt == VEC_FMT_VARIABLE {
            num_anim_trans
        } else {
            0
        };
        let rot_slots = align_up(var_rot as usize, 4) as u32;
        let num_var = rot_slots + var_trans + num_anim_scale;
        let num_segments = c.segments.len() as u32;

        // Build body relative to transform_tracks_header (offset 52 onward).
        let mut body = Vec::new();
        if num_segments > 1 {
            for &s in &c.seg_starts {
                body.extend(s.to_le_bytes());
            }
        }
        let seg_hdrs_rel = 52 + body.len();
        let seg_hdrs_pos = body.len();
        body.resize(seg_hdrs_pos + (num_segments as usize) * 16, 0);

        let sub_types_rel = 52 + body.len();
        for w in encode_subtrack_words(c.rot_types) {
            body.extend(w.to_le_bytes());
        }
        for w in encode_subtrack_words(c.trans_types) {
            body.extend(w.to_le_bytes());
        }

        for w in encode_subtrack_words(scales) {
            body.extend(w.to_le_bytes());
        }
        let const_rel = 52 + body.len();
        body.extend(&c.const_data);

        let clip_rel = 52 + body.len();
        body.extend(&c.clip_ranges);
        while body.len() % 4 != 0 {
            body.push(0);
        }

        for (i, (pose_bits, fmts, ranges, anim)) in c.segments.iter().enumerate() {
            let seg_data_rel = (52 + body.len()) as u32;
            let hdr_off = seg_hdrs_pos + i * 16;
            body[hdr_off..hdr_off + 4].copy_from_slice(&pose_bits.to_le_bytes());
            body[hdr_off + 12..hdr_off + 16].copy_from_slice(&seg_data_rel.to_le_bytes());

            body.extend(fmts);
            while (52 + body.len()) % 2 != 0 {
                body.push(0);
            }
            body.extend(ranges);
            while (52 + body.len()) % 4 != 0 {
                body.push(0);
            }
            body.extend(anim);
        }

        let mut out = Vec::new();
        // raw_buffer_header (8B)
        let total_size = (8 + 24 + 52 + body.len()) as u32;
        out.extend(total_size.to_le_bytes());
        out.extend(0u32.to_le_bytes());
        // tracks_header (24B)
        out.extend(ACL_TAG.to_le_bytes());
        out.extend(c.version.to_le_bytes());
        out.push(0); // algorithm_type
        out.push(TRACK_TYPE_QVVF);
        out.extend(c.num_tracks.to_le_bytes());
        out.extend(c.num_samples.to_le_bytes());
        out.extend(c.sample_rate.to_le_bytes());
        out.extend(misc.to_le_bytes());
        // transform_tracks_header (52B)
        for v in [
            num_segments,
            num_var,
            num_anim_rot,
            num_anim_trans,
            num_anim_scale,
            num_const_rot,
            num_const_trans,
            num_const_scale,
            0u32, // database_header_offset
            seg_hdrs_rel as u32,
            sub_types_rel as u32,
            const_rel as u32,
            clip_rel as u32,
        ] {
            out.extend(v.to_le_bytes());
        }
        out.extend(body);
        out
    }

    #[test]
    fn decodes_default_constant_and_variable_scales() {
        let mut bytes = build_synth_acl_with_scales(
            SynthClip {
                version: 10,
                rot_fmt: ROT_FMT_QUATF_DROP_W_FULL,
                trans_fmt: VEC_FMT_VARIABLE,
                num_tracks: 3,
                num_samples: 2,
                sample_rate: 30.0,
                has_database: false,
                rot_types: &[SUBTRACK_DEFAULT; 3],
                trans_types: &[SUBTRACK_ANIMATED, SUBTRACK_DEFAULT, SUBTRACK_DEFAULT],
                const_data: [2.0f32, 3.0, 4.0]
                    .into_iter()
                    .flat_map(f32::to_le_bytes)
                    .collect(),
                clip_ranges: [
                    0.0f32, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 2.0, 3.0, 4.0,
                ]
                .into_iter()
                .flat_map(f32::to_le_bytes)
                .collect(),
                seg_starts: vec![0, 1, 2],
                segments: vec![
                    (
                        48,
                        vec![8, 8],
                        [0, 0, 0, 255, 255, 255].repeat(2),
                        vec![255, 0, 0, 0, 0, 0],
                    ),
                    (
                        48,
                        vec![8, 8],
                        vec![0, 0, 0, 255, 255, 255, 255, 0, 0, 0, 255, 255],
                        vec![0, 0, 0, 0, 255, 0],
                    ),
                ],
            },
            &[SUBTRACK_DEFAULT, SUBTRACK_CONSTANT, SUBTRACK_ANIMATED],
        );
        let decoded = decode_acl_tracks(&bytes, &[], 3).unwrap();
        assert!(decoded.tracks[0].scales.is_empty());
        assert_eq!(decoded.tracks[1].scales, [[2.0, 3.0, 4.0]; 2]);
        assert_eq!(decoded.tracks[2].scales, [[1.0; 3], [3.0, 4.0, 1.0]]);
        // The explicit constant must survive until the target bind scale is known.
        let mut unit = bytes.clone();
        let offset = 32 + read_u32_le(&unit, 32 + 44).unwrap() as usize;
        unit[offset..offset + 12].copy_from_slice(&1.0f32.to_le_bytes().repeat(3));
        let raw = decode_raw_acl_clip(&unit).unwrap();
        assert!(raw.tracks[0].2.is_empty());
        assert_eq!(raw.tracks[1].2, [[1.0; 3]; 2]);

        bytes[28] &= !2; // additive default (0 delta -> 1.0 absolute -> omitted as identity)
        let additive = decode_acl_tracks(&bytes, &[], 3).unwrap();
        assert!(additive.tracks[0].scales.is_empty());
        assert_eq!(additive.tracks[1].scales, [[3.0, 4.0, 5.0]; 2]);
    }

    #[test]
    fn decodes_default_and_constant_acl_tracks() {
        // Track 0: default rot + constant translation [10, 20, 30]
        // Track 1: constant drop_w rot (0, 0, sin(30deg)) + default translation
        let z_rot = 0.5f32;
        let mut const_data = Vec::new();
        for f in [0.0f32, 0.0, z_rot, 10.0, 20.0, 30.0] {
            const_data.extend(f.to_le_bytes());
        }
        let bytes = build_synth_acl(SynthClip {
            version: 10,
            rot_fmt: ROT_FMT_QUATF_DROP_W_FULL,
            trans_fmt: VEC_FMT_FULL,
            num_tracks: 2,
            num_samples: 3,
            sample_rate: 30.0,
            has_database: false,
            rot_types: &[SUBTRACK_DEFAULT, SUBTRACK_CONSTANT],
            trans_types: &[SUBTRACK_CONSTANT, SUBTRACK_DEFAULT],
            const_data,
            clip_ranges: Vec::new(),
            seg_starts: vec![0, 3],
            segments: vec![(0, vec![], vec![], vec![])],
        });

        let decoded = decode_acl_tracks(&bytes, &[0, 1], 2).unwrap();
        assert_eq!(decoded.num_frames, 3);
        assert_eq!(decoded.tracks.len(), 2);
        assert_eq!(decoded.tracks[0].translations[1], [10.0, 20.0, 30.0]);
        assert_eq!(decoded.tracks[0].rotations[1], [0.0, 0.0, 0.0, 1.0]);
        assert!((decoded.tracks[1].rotations[2][2] - 0.5).abs() < 1e-5);
        assert!((decoded.tracks[1].rotations[2][3] - (0.75f32).sqrt()).abs() < 1e-5);

        let partial = decode_acl_tracks(&bytes, &[2], 3).unwrap();
        assert_eq!(partial.tracks.len(), 1);
        assert_eq!(partial.tracks[0].bone, 2);
    }

    #[test]
    fn rejects_acl_pose_stride_smaller_than_translation() {
        let clip = |pose_bits| {
            build_synth_acl(SynthClip {
                version: 10,
                rot_fmt: ROT_FMT_QUATF_DROP_W_FULL,
                trans_fmt: VEC_FMT_FULL,
                num_tracks: 1,
                num_samples: 2,
                sample_rate: 30.0,
                has_database: false,
                rot_types: &[SUBTRACK_DEFAULT],
                trans_types: &[SUBTRACK_ANIMATED],
                const_data: vec![],
                clip_ranges: vec![],
                seg_starts: vec![0, 2],
                segments: vec![(
                    pose_bits,
                    vec![],
                    vec![],
                    [1.0f32, 2.0, 3.0, 4.0, 5.0, 6.0]
                        .into_iter()
                        .flat_map(f32::to_be_bytes)
                        .collect(),
                )],
            })
        };
        let decoded = decode_acl_tracks(&clip(96), &[], 1).unwrap();
        assert_eq!(decoded.tracks[0].translations[1], [4.0, 5.0, 6.0]);
        assert!(matches!(
            decode_acl_tracks(&clip(0), &[], 1),
            Err(ParseError::InvalidData { .. })
        ));
    }

    #[test]
    fn decodes_single_segment_variable_bit_packed_and_raw_32bit() {
        // Track 0: bit-packed 8-bit rot + raw 32-bit trans
        // Clip range for rot: min [0, 0, 0], extent [0.5, 0, 0]
        let mut clip_ranges = Vec::new();
        for f in [
            0.0f32, 0.0, 0.0, 0.5, 0.0, 0.0, 0.0, 0.0, 0.0, 100.0, 100.0, 100.0,
        ] {
            clip_ranges.extend(f.to_le_bytes());
        }
        let mut bw = BitWriterBe::new();
        // Frame 0: rot 8-bit (0,0,0), trans raw f32 (1,2,3)
        bw.push_bits(0, 8);
        bw.push_bits(0, 8);
        bw.push_bits(0, 8);
        bw.push_f32(1.0);
        bw.push_f32(2.0);
        bw.push_f32(3.0);
        // Frame 1: rot 8-bit (255,0,0) -> x=0.5, trans raw f32 (4,5,6)
        bw.push_bits(255, 8);
        bw.push_bits(0, 8);
        bw.push_bits(0, 8);
        bw.push_f32(4.0);
        bw.push_f32(5.0);
        bw.push_f32(6.0);

        let pose_bits = 3 * 8 + 3 * 32;
        // ACL v2.1+ (version 10): 4 padded rot slots + 1 trans slot; 31 = raw 32-bit!
        let bytes = build_synth_acl(SynthClip {
            version: 10,
            rot_fmt: ROT_FMT_QUATF_DROP_W_VARIABLE,
            trans_fmt: VEC_FMT_VARIABLE,
            num_tracks: 1,
            num_samples: 2,
            sample_rate: 20.0,
            has_database: false,
            rot_types: &[SUBTRACK_ANIMATED],
            trans_types: &[SUBTRACK_ANIMATED],
            const_data: vec![],
            clip_ranges,
            seg_starts: vec![0, 2],
            segments: vec![(pose_bits, vec![8, 0, 0, 0, 31], vec![], bw.finish())],
        });

        let decoded = decode_acl_tracks(&bytes, &[0], 1).unwrap();
        assert_eq!(decoded.tracks[0].translations[0], [1.0, 2.0, 3.0]);
        assert_eq!(decoded.tracks[0].translations[1], [4.0, 5.0, 6.0]);
        assert!((decoded.tracks[0].rotations[1][0] - 0.5).abs() < 1e-4);
    }

    #[test]
    fn decodes_multi_segment_with_zero_bitrate_and_v0_table() {
        // 2 segments, 2 frames total, 1 track animated rot + trans using ACL v2.0 (version=7)
        // Clip range: rot [0, 0, 0] + [1, 0, 0]; trans [10, 0, 0] + [90, 0, 0]
        let mut clip_ranges = Vec::new();
        for f in [
            0.0f32, 0.0, 0.0, 1.0, 0.0, 0.0, 10.0, 0.0, 0.0, 90.0, 0.0, 0.0,
        ] {
            clip_ranges.extend(f.to_le_bytes());
        }
        // Seg 0: bit_rate = 0 (constant in segment!) for rot & trans.
        // 4 padded rot slots (24B SOA) + 1 trans slot (6B AOS) = 30B.
        // rot u48 (0.5 -> 0x8000 stored at lane 0: byte[0]=0x80, byte[4]=0x00),
        // trans u48 LE (0xFFFF -> 1.0 -> 10 + 90 = 100.0)
        let mut s0_ranges = vec![0u8; 24];
        s0_ranges[0] = 0x80; // rot[0].x high byte
        s0_ranges[4] = 0x00; // rot[0].x low byte
        s0_ranges.extend(u16::MAX.to_le_bytes());
        s0_ranges.extend(0u16.to_le_bytes());
        s0_ranges.extend(0u16.to_le_bytes());

        // Seg 1: v2.0 index 6 = 8 bits for rot & trans, with 4-slot SOA rot range (24B) + trans range (6B)
        let mut bw1 = BitWriterBe::new();
        bw1.push_bits(0, 8);
        bw1.push_bits(0, 8);
        bw1.push_bits(0, 8);
        bw1.push_bits(255, 8);
        bw1.push_bits(0, 8);
        bw1.push_bits(0, 8);
        let mut s1_ranges = vec![0u8; 24];
        s1_ranges[12] = 255; // rot[0].ext.x
        s1_ranges[16] = 255; // rot[0].ext.y
        s1_ranges[20] = 255; // rot[0].ext.z
        s1_ranges.extend([0u8, 0, 0, 255, 255, 255]); // trans[0] min=0, ext=255

        let bytes = build_synth_acl(SynthClip {
            version: 7,
            rot_fmt: ROT_FMT_QUATF_DROP_W_VARIABLE,
            trans_fmt: VEC_FMT_VARIABLE,
            num_tracks: 1,
            num_samples: 2,
            sample_rate: 30.0,
            has_database: false,
            rot_types: &[SUBTRACK_ANIMATED],
            trans_types: &[SUBTRACK_ANIMATED],
            const_data: vec![],
            clip_ranges,
            seg_starts: vec![0, 1, 2],
            segments: vec![
                (0, vec![0, 0, 0, 0, 0], s0_ranges, vec![]),
                (48, vec![6, 0, 0, 0, 6], s1_ranges, bw1.finish()),
            ],
        });

        let decoded = decode_acl_tracks(&bytes, &[0], 1).unwrap();
        assert!((decoded.tracks[0].rotations[0][0] - (0x8000 as f32 / 65535.0)).abs() < 1e-4);
        assert!((decoded.tracks[0].translations[0][0] - 100.0).abs() < 1e-3);
        assert!((decoded.tracks[0].translations[1][0] - 100.0).abs() < 1e-3);
    }

    #[test]
    fn rejects_database_and_corrupt_acl_buffers() {
        let db = build_synth_acl(SynthClip {
            version: 10,
            rot_fmt: ROT_FMT_QUATF_FULL,
            trans_fmt: VEC_FMT_FULL,
            num_tracks: 1,
            num_samples: 1,
            sample_rate: 30.0,
            has_database: true,
            rot_types: &[SUBTRACK_DEFAULT],
            trans_types: &[SUBTRACK_DEFAULT],
            const_data: vec![],
            clip_ranges: vec![],
            seg_starts: vec![0, 1],
            segments: vec![(0, vec![], vec![], vec![])],
        });
        assert!(decode_acl_tracks(&db, &[0], 1)
            .unwrap_err()
            .to_string()
            .contains("AnimationDatabase"));
        assert!(decode_acl_tracks(&[0u8; 40], &[0], 1).is_err());

        // Corrupt u32::MAX num_anim_rot / num_samples must error cleanly without OOM/panic.
        let mut oom = build_synth_acl(SynthClip {
            version: 10,
            rot_fmt: ROT_FMT_QUATF_DROP_W_VARIABLE,
            trans_fmt: VEC_FMT_VARIABLE,
            num_tracks: 1,
            num_samples: 1,
            sample_rate: 30.0,
            has_database: false,
            rot_types: &[SUBTRACK_DEFAULT],
            trans_types: &[SUBTRACK_DEFAULT],
            const_data: vec![],
            clip_ranges: vec![],
            seg_starts: vec![0, 1],
            segments: vec![(0, vec![], vec![], vec![])],
        });
        oom[32 + 8..32 + 12].copy_from_slice(&u32::MAX.to_le_bytes()); // num_anim_rot
        assert!(decode_acl_tracks(&oom, &[0], 1).is_err());
    }

    struct SynthAdvSegment {
        pose_bits: u32,
        sample_indices: u32,
        fmts: Vec<u8>,
        ranges: Vec<u8>,
        anim: Vec<u8>,
    }

    struct SynthAdvClip<'a> {
        version: u16,
        rot_fmt: u8,
        trans_fmt: u8,
        num_tracks: u32,
        num_samples: u32,
        sample_rate: f32,
        has_database: bool,
        has_stripped_keyframes: bool,
        pad_rot_fmts: bool,
        db_clip_header_offset: u32,
        rot_types: &'a [u8],
        trans_types: &'a [u8],
        const_data: Vec<u8>,
        clip_ranges: Vec<u8>,
        seg_starts: Vec<u32>,
        segments: Vec<SynthAdvSegment>,
    }

    fn build_synth_adv_acl(c: SynthAdvClip<'_>) -> Vec<u8> {
        let misc = ((c.trans_fmt as u32 & 1) << 3)
            | ((c.rot_fmt as u32 & 0xF) << 4)
            | ((c.has_database as u32) << 8)
            | ((c.has_stripped_keyframes as u32) << 10);
        let is_stripped = c.has_database || c.has_stripped_keyframes;
        let num_anim_rot = c
            .rot_types
            .iter()
            .filter(|&&t| t == SUBTRACK_ANIMATED)
            .count() as u32;
        let num_anim_trans = c
            .trans_types
            .iter()
            .filter(|&&t| t == SUBTRACK_ANIMATED)
            .count() as u32;
        let num_const_rot = c
            .rot_types
            .iter()
            .filter(|&&t| t == SUBTRACK_CONSTANT)
            .count() as u32;
        let num_const_trans = c
            .trans_types
            .iter()
            .filter(|&&t| t == SUBTRACK_CONSTANT)
            .count() as u32;
        let var_rot = if c.rot_fmt == ROT_FMT_QUATF_DROP_W_VARIABLE {
            num_anim_rot
        } else {
            0
        };
        let var_trans = if c.trans_fmt == VEC_FMT_VARIABLE {
            num_anim_trans
        } else {
            0
        };
        let rot_slots = if c.pad_rot_fmts {
            align_up(var_rot as usize, 4) as u32
        } else {
            var_rot
        };
        let num_var = rot_slots + var_trans;
        let num_segments = c.segments.len() as u32;
        let hdr_stride = if is_stripped { 20 } else { 16 };

        let mut body = Vec::new();
        if num_segments > 1 {
            for &s in &c.seg_starts {
                body.extend(s.to_le_bytes());
            }
        }
        let db_hdr_rel = if c.has_database {
            let rel = 52 + body.len();
            body.extend(c.db_clip_header_offset.to_le_bytes());
            rel as u32
        } else {
            0
        };
        let seg_hdrs_rel = 52 + body.len();
        let seg_hdrs_pos = body.len();
        body.resize(seg_hdrs_pos + (num_segments as usize) * hdr_stride, 0);

        let sub_types_rel = 52 + body.len();
        for w in encode_subtrack_words(c.rot_types) {
            body.extend(w.to_le_bytes());
        }
        for w in encode_subtrack_words(c.trans_types) {
            body.extend(w.to_le_bytes());
        }

        let const_rel = 52 + body.len();
        body.extend(&c.const_data);

        let clip_rel = 52 + body.len();
        body.extend(&c.clip_ranges);
        while body.len() % 4 != 0 {
            body.push(0);
        }

        for (i, seg) in c.segments.iter().enumerate() {
            let seg_data_rel = (52 + body.len()) as u32;
            let hdr_off = seg_hdrs_pos + i * hdr_stride;
            body[hdr_off..hdr_off + 4].copy_from_slice(&seg.pose_bits.to_le_bytes());
            body[hdr_off + 12..hdr_off + 16].copy_from_slice(&seg_data_rel.to_le_bytes());
            if is_stripped {
                body[hdr_off + 16..hdr_off + 20].copy_from_slice(&seg.sample_indices.to_le_bytes());
            }

            body.extend(&seg.fmts);
            while (52 + body.len()) % 2 != 0 {
                body.push(0);
            }
            body.extend(&seg.ranges);
            while (52 + body.len()) % 4 != 0 {
                body.push(0);
            }
            body.extend(&seg.anim);
        }

        let mut payload = Vec::new();
        payload.extend(ACL_TAG.to_le_bytes());
        payload.extend(c.version.to_le_bytes());
        payload.push(0);
        payload.push(TRACK_TYPE_QVVF);
        payload.extend(c.num_tracks.to_le_bytes());
        payload.extend(c.num_samples.to_le_bytes());
        payload.extend(c.sample_rate.to_le_bytes());
        payload.extend(misc.to_le_bytes());
        for v in [
            num_segments,
            num_var,
            num_anim_rot,
            num_anim_trans,
            0u32,
            num_const_rot,
            num_const_trans,
            0u32,
            db_hdr_rel,
            seg_hdrs_rel as u32,
            sub_types_rel as u32,
            const_rel as u32,
            clip_rel as u32,
        ] {
            payload.extend(v.to_le_bytes());
        }
        payload.extend(body);

        let total_size = (8 + payload.len()) as u32;
        let hash = fnv1a_32(&payload);
        let mut out = Vec::with_capacity(8 + payload.len());
        out.extend(total_size.to_le_bytes());
        out.extend(hash.to_le_bytes());
        out.extend(payload);
        out
    }

    struct SynthChunkSeg {
        clip_hash: u32,
        sample_indices: u32,
        clip_header_offset: u32,
        segment_header_offset: u32,
        sample_bytes: Vec<u8>,
    }

    fn build_tier_bulk(chunks: &[Vec<SynthChunkSeg>]) -> (Vec<(u32, u32)>, Vec<u8>) {
        let mut descs = Vec::with_capacity(chunks.len());
        let mut bulk = Vec::new();
        for (chunk_idx, segs) in chunks.iter().enumerate() {
            let chunk_off = bulk.len() as u32;
            let hdr_pos = bulk.len();
            bulk.extend((chunk_idx as u32).to_le_bytes());
            bulk.extend(0u32.to_le_bytes()); // chunk size placeholder
            bulk.extend((segs.len() as u32).to_le_bytes());
            let seg_hdrs_pos = bulk.len();
            bulk.resize(seg_hdrs_pos + segs.len() * 20, 0);
            for (s_i, seg) in segs.iter().enumerate() {
                let samples_off = bulk.len() as u32;
                bulk.extend(&seg.sample_bytes);
                let sh = seg_hdrs_pos + s_i * 20;
                bulk[sh..sh + 4].copy_from_slice(&seg.clip_hash.to_le_bytes());
                bulk[sh + 4..sh + 8].copy_from_slice(&seg.sample_indices.to_le_bytes());
                bulk[sh + 8..sh + 12].copy_from_slice(&samples_off.to_le_bytes());
                bulk[sh + 12..sh + 16].copy_from_slice(&seg.clip_header_offset.to_le_bytes());
                bulk[sh + 16..sh + 20].copy_from_slice(&seg.segment_header_offset.to_le_bytes());
            }
            bulk.extend([0u8; 15]); // SIMD tail padding
            let chunk_size = (bulk.len() - hdr_pos) as u32;
            bulk[hdr_pos + 4..hdr_pos + 8].copy_from_slice(&chunk_size.to_le_bytes());
            descs.push((chunk_size, chunk_off));
        }
        (descs, bulk)
    }

    fn build_synth_db(
        inline: bool,
        clips: &[(u32, u32)],
        medium_chunks: &[Vec<SynthChunkSeg>],
        low_chunks: &[Vec<SynthChunkSeg>],
    ) -> (Vec<u8>, Vec<u8>) {
        let (m_descs, m_bulk) = build_tier_bulk(medium_chunks);
        let (l_descs, l_bulk) = build_tier_bulk(low_chunks);

        let mut db_body = vec![0u8; 56]; // database_header placeholder
        for &(sz, off) in &m_descs {
            db_body.extend(sz.to_le_bytes());
            db_body.extend(off.to_le_bytes());
        }
        for &(sz, off) in &l_descs {
            db_body.extend(sz.to_le_bytes());
            db_body.extend(off.to_le_bytes());
        }
        let clip_meta_off = db_body.len() as u32;
        for &(h, cho) in clips {
            db_body.extend(h.to_le_bytes());
            db_body.extend(cho.to_le_bytes());
        }
        let mut bulk_off = [u32::MAX, u32::MAX];
        let mut ext_bulk = Vec::new();
        if inline {
            if !m_bulk.is_empty() {
                bulk_off[0] = db_body.len() as u32;
                db_body.extend(&m_bulk);
            }
            if !l_bulk.is_empty() {
                bulk_off[1] = db_body.len() as u32;
                db_body.extend(&l_bulk);
            }
        } else {
            ext_bulk.extend(&m_bulk);
            ext_bulk.extend(&l_bulk);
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
        out.extend(total_size.to_le_bytes());
        out.extend(db_hash.to_le_bytes());
        out.extend(db_body);
        (out, ext_bulk)
    }

    #[test]
    fn decodes_stripped_keyframes_multi_segment_sentinel_and_nlerp_hemisphere() {
        // 5 frames across 2 segments ([0..3), [3..5)) with 0xFFFFFFFF sentinel at seg_starts[2].
        // Version 10 clip with QUATF_FULL / VEC_FMT_FULL and stripped keyframes across 2 segments.
        // Segment 0 (3 frames): tier 0 keeps frames 0 & 2 (mask = 0b101 << 29 = 0xA000_0000), frame 1 stripped.
        //   Frame 0: rot = (0, 0, 0, 1), trans = [0, 0, 0]
        //   Frame 2: rot = (0, 0, sin(60deg), cos(60deg)) = (0, 0, 0.8660254, 0.5) stored as (-0, -0, -0.8660254, -0.5)
        //            in FULL quatf format to exercise NLERP hemisphere flip! trans = [10, 20, 30]
        // Segment 1 (2 frames): tier 0 keeps frames 0 & 1 (mask = 0xC000_0000).
        let mut bw0 = BitWriterBe::new();
        // Stored sample 0 (local_f = 0)
        for f in [0.0f32, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0] {
            bw0.push_f32(f);
        }
        // Stored sample 1 (local_f = 2) -> negated hemisphere!
        for f in [0.0f32, 0.0, -0.8660254, -0.5, 10.0, 20.0, 30.0] {
            bw0.push_f32(f);
        }

        let mut bw1 = BitWriterBe::new();
        for f in [0.0f32, 0.0, 0.0, 1.0, 10.0, 20.0, 30.0] {
            bw1.push_f32(f);
        }
        for f in [0.0f32, 0.0, 0.0, 1.0, 20.0, 40.0, 60.0] {
            bw1.push_f32(f);
        }

        let pose_bits = 7 * 32;
        let clip = build_synth_adv_acl(SynthAdvClip {
            version: 10,
            rot_fmt: ROT_FMT_QUATF_FULL,
            trans_fmt: VEC_FMT_FULL,
            num_tracks: 1,
            num_samples: 5,
            sample_rate: 30.0,
            has_database: false,
            has_stripped_keyframes: true,
            pad_rot_fmts: false,
            db_clip_header_offset: 0,
            rot_types: &[SUBTRACK_ANIMATED],
            trans_types: &[SUBTRACK_ANIMATED],
            const_data: vec![],
            clip_ranges: vec![],
            seg_starts: vec![0, 3, u32::MAX],
            segments: vec![
                SynthAdvSegment {
                    pose_bits,
                    sample_indices: 0xA000_0000, // frames 0 and 2
                    fmts: vec![],
                    ranges: vec![],
                    anim: bw0.finish(),
                },
                SynthAdvSegment {
                    pose_bits,
                    sample_indices: 0xC000_0000, // frames 0 and 1
                    fmts: vec![],
                    ranges: vec![],
                    anim: bw1.finish(),
                },
            ],
        });

        let decoded = decode_acl_tracks(&clip, &[0], 1).unwrap();
        assert_eq!(decoded.num_frames, 5);
        let tr = &decoded.tracks[0];
        // Frame 1 is halfway between [0,0,0] and [10,20,30] -> [5, 10, 15]
        assert!((tr.translations[1][0] - 5.0).abs() < 1e-4);
        assert!((tr.translations[1][1] - 10.0).abs() < 1e-4);
        assert!((tr.translations[1][2] - 15.0).abs() < 1e-4);
        // Frame 1 rotation: NLERP between (0,0,0,1) and flipped (0,0,0.8660254,0.5) -> (0,0,0.5,0.8660254)
        assert!((tr.rotations[1][2].abs() - 0.5).abs() < 1e-3);
        assert!((tr.rotations[1][3].abs() - 0.8660254).abs() < 1e-3);
        // Segment 1 frames 3 and 4
        assert_eq!(tr.translations[3], [10.0, 20.0, 30.0]);
        assert_eq!(tr.translations[4], [20.0, 40.0, 60.0]);
    }

    #[test]
    fn decodes_v9_padded_rotation_format_and_raw_sentinel_31() {
        // Version 9 (v02_01_99_1): 1 animated rot + 1 animated trans with variable formats.
        // Real ACL pads rotation format_per_track_data to 4 bytes (num_anim_var_sub_tracks = 4 + 1 = 5),
        // and uses 31 for 32-bit raw!
        let mut clip_ranges = Vec::new();
        for f in [
            0.0f32, 0.0, 0.0, 0.5, 0.0, 0.0, 0.0, 0.0, 0.0, 10.0, 10.0, 10.0,
        ] {
            clip_ranges.extend(f.to_le_bytes());
        }
        let mut bw = BitWriterBe::new();
        // Frame 0: rot raw 32-bit (0.25, 0, 0), trans 8-bit (0, 0, 0)
        bw.push_f32(0.25);
        bw.push_f32(0.0);
        bw.push_f32(0.0);
        bw.push_bits(0, 8);
        bw.push_bits(0, 8);
        bw.push_bits(0, 8);
        // Frame 1: rot raw 32-bit (0.5, 0, 0), trans 8-bit (255, 0, 0) -> x=10
        bw.push_f32(0.5);
        bw.push_f32(0.0);
        bw.push_f32(0.0);
        bw.push_bits(255, 8);
        bw.push_bits(0, 8);
        bw.push_bits(0, 8);

        let pose_bits = 3 * 32 + 3 * 8;
        let clip = build_synth_adv_acl(SynthAdvClip {
            version: 9,
            rot_fmt: ROT_FMT_QUATF_DROP_W_VARIABLE,
            trans_fmt: VEC_FMT_VARIABLE,
            num_tracks: 1,
            num_samples: 2,
            sample_rate: 30.0,
            has_database: false,
            has_stripped_keyframes: false,
            pad_rot_fmts: true,
            db_clip_header_offset: 0,
            rot_types: &[SUBTRACK_ANIMATED],
            trans_types: &[SUBTRACK_ANIMATED],
            const_data: vec![],
            clip_ranges,
            seg_starts: vec![0, 2],
            segments: vec![SynthAdvSegment {
                pose_bits,
                sample_indices: 0,
                fmts: vec![31, 0, 0, 0, 8], // 4 padded rot slots + 1 trans slot
                ranges: vec![],
                anim: bw.finish(),
            }],
        });

        let decoded = decode_acl_tracks(&clip, &[0], 1).unwrap();
        assert!((decoded.tracks[0].rotations[0][0] - 0.25).abs() < 1e-4);
        assert!((decoded.tracks[0].rotations[1][0] - 0.5).abs() < 1e-4);
        assert!((decoded.tracks[0].translations[1][0] - 10.0).abs() < 1e-4);
    }

    #[test]
    fn decodes_database_split_tier_merge_and_stripped_lowest_tier() {
        // 5 frames in 1 segment:
        //   Tier 0 (clip):   frames 0 and 4 (0x8800_0000) -> trans [0,0,0], [40,0,0]
        //   Tier 1 (medium): frame 2        (0x2000_0000) -> trans [200,0,0] (distinct non-linear value!)
        //   Tier 2 (low):    frame 1        (0x4000_0000) -> trans [100,0,0]
        //   Frame 3 is stripped from all tiers -> interpolated halfway between frame 2 (200) and frame 4 (40) = 120!
        let mut t0 = BitWriterBe::new();
        for f in [0.0f32, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0] {
            t0.push_f32(f);
        }
        for f in [0.0f32, 0.0, 0.0, 1.0, 40.0, 0.0, 0.0] {
            t0.push_f32(f);
        }
        let pose_bits = 7 * 32;
        let clip = build_synth_adv_acl(SynthAdvClip {
            version: 10,
            rot_fmt: ROT_FMT_QUATF_FULL,
            trans_fmt: VEC_FMT_FULL,
            num_tracks: 1,
            num_samples: 5,
            sample_rate: 30.0,
            has_database: true,
            has_stripped_keyframes: false,
            pad_rot_fmts: false,
            db_clip_header_offset: 0,
            rot_types: &[SUBTRACK_ANIMATED],
            trans_types: &[SUBTRACK_ANIMATED],
            const_data: vec![],
            clip_ranges: vec![],
            seg_starts: vec![0, 5],
            segments: vec![SynthAdvSegment {
                pose_bits,
                sample_indices: 0x8800_0000,
                fmts: vec![],
                ranges: vec![],
                anim: t0.finish(),
            }],
        });
        let clip_hash = read_u32_le(&clip, 4).unwrap();

        let mut t1 = BitWriterBe::new();
        for f in [0.0f32, 0.0, 0.0, 1.0, 200.0, 0.0, 0.0] {
            t1.push_f32(f);
        }
        let mut t2 = BitWriterBe::new();
        for f in [0.0f32, 0.0, 0.0, 1.0, 100.0, 0.0, 0.0] {
            t2.push_f32(f);
        }

        let med_seg = SynthChunkSeg {
            clip_hash,
            sample_indices: 0x2000_0000,
            clip_header_offset: 0,
            segment_header_offset: 8,
            sample_bytes: t1.finish(),
        };
        let low_seg = SynthChunkSeg {
            clip_hash,
            sample_indices: 0x4000_0000,
            clip_header_offset: 0,
            segment_header_offset: 8,
            sample_bytes: t2.finish(),
        };

        // 1) External bulk (CookedBulkData) with both medium + low tiers.
        let (db_bytes, ext_bulk) =
            build_synth_db(false, &[(clip_hash, 0)], &[vec![med_seg]], &[vec![low_seg]]);
        let db = parse_acl_database_with_bulk(&db_bytes, Some(&ext_bulk)).unwrap();
        let decoded = decode_acl_tracks_with_db(&clip, &[0], 1, Some(&db)).unwrap();
        let tx: Vec<f32> = decoded.tracks[0]
            .translations
            .iter()
            .map(|v| v[0])
            .collect();
        assert_eq!(tx, vec![0.0, 100.0, 200.0, 120.0, 40.0]);

        // 2) Inline bulk with lowest tier stripped (medium only: frames 0, 2, 4 stored; 1 & 3 interpolated!).
        let med_seg2 = SynthChunkSeg {
            clip_hash,
            sample_indices: 0x2000_0000,
            clip_header_offset: 0,
            segment_header_offset: 8,
            sample_bytes: {
                let mut b = BitWriterBe::new();
                for f in [0.0f32, 0.0, 0.0, 1.0, 200.0, 0.0, 0.0] {
                    b.push_f32(f);
                }
                b.finish()
            },
        };
        let (inline_db_bytes, _) = build_synth_db(true, &[(clip_hash, 0)], &[vec![med_seg2]], &[]);
        let inline_db = parse_acl_database(&inline_db_bytes).unwrap();
        let decoded_no_low = decode_acl_tracks_with_db(&clip, &[0], 1, Some(&inline_db)).unwrap();
        let tx2: Vec<f32> = decoded_no_low.tracks[0]
            .translations
            .iter()
            .map(|v| v[0])
            .collect();
        assert_eq!(tx2, vec![0.0, 100.0, 200.0, 120.0, 40.0]);
    }

    #[test]
    fn rejects_corrupt_stripped_masks_and_database_oom() {
        // Zero sample_indices on stripped clip -> InvalidData (no underflow/panic)
        let bad_mask = build_synth_adv_acl(SynthAdvClip {
            version: 10,
            rot_fmt: ROT_FMT_QUATF_FULL,
            trans_fmt: VEC_FMT_FULL,
            num_tracks: 1,
            num_samples: 3,
            sample_rate: 30.0,
            has_database: false,
            has_stripped_keyframes: true,
            pad_rot_fmts: false,
            db_clip_header_offset: 0,
            rot_types: &[SUBTRACK_ANIMATED],
            trans_types: &[SUBTRACK_ANIMATED],
            const_data: vec![],
            clip_ranges: vec![],
            seg_starts: vec![0, 3],
            segments: vec![SynthAdvSegment {
                pose_bits: 7 * 32,
                sample_indices: 0,
                fmts: vec![],
                ranges: vec![],
                anim: vec![],
            }],
        });
        assert!(matches!(
            decode_acl_tracks(&bad_mask, &[0], 1),
            Err(ParseError::InvalidData { .. })
        ));

        // Segment > 32 frames on stripped clip -> InvalidData
        let mut bw = BitWriterBe::new();
        for f in [0.0f32, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0] {
            bw.push_f32(f);
        }
        let seg_gt_32 = build_synth_adv_acl(SynthAdvClip {
            version: 10,
            rot_fmt: ROT_FMT_QUATF_FULL,
            trans_fmt: VEC_FMT_FULL,
            num_tracks: 1,
            num_samples: 33,
            sample_rate: 30.0,
            has_database: false,
            has_stripped_keyframes: true,
            pad_rot_fmts: false,
            db_clip_header_offset: 0,
            rot_types: &[SUBTRACK_ANIMATED],
            trans_types: &[SUBTRACK_ANIMATED],
            const_data: vec![],
            clip_ranges: vec![],
            seg_starts: vec![0, 33],
            segments: vec![SynthAdvSegment {
                pose_bits: 7 * 32,
                sample_indices: 0x8000_0000,
                fmts: vec![],
                ranges: vec![],
                anim: bw.finish(),
            }],
        });
        assert!(matches!(
            decode_acl_tracks(&seg_gt_32, &[0], 1),
            Err(ParseError::InvalidData { .. })
        ));

        // Corrupt database header with u32::MAX num_chunks -> InvalidData without OOM
        let (mut bad_db, _) = build_synth_db(true, &[], &[], &[]);
        bad_db[8 + 8..8 + 12].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(parse_acl_database(&bad_db).is_err());

        // seg_starts ending < num_samples (truncation gap) -> InvalidData
        let bad_seg_end = build_synth_adv_acl(SynthAdvClip {
            version: 10,
            rot_fmt: ROT_FMT_QUATF_FULL,
            trans_fmt: VEC_FMT_FULL,
            num_tracks: 1,
            num_samples: 6,
            sample_rate: 30.0,
            has_database: false,
            has_stripped_keyframes: false,
            pad_rot_fmts: false,
            db_clip_header_offset: 0,
            rot_types: &[SUBTRACK_DEFAULT],
            trans_types: &[SUBTRACK_DEFAULT],
            const_data: vec![],
            clip_ranges: vec![],
            seg_starts: vec![0, 3, 5],
            segments: vec![
                SynthAdvSegment {
                    pose_bits: 0,
                    sample_indices: 0,
                    fmts: vec![],
                    ranges: vec![],
                    anim: vec![],
                },
                SynthAdvSegment {
                    pose_bits: 0,
                    sample_indices: 0,
                    fmts: vec![],
                    ranges: vec![],
                    anim: vec![],
                },
            ],
        });
        assert!(matches!(
            decode_acl_tracks(&bad_seg_end, &[0], 1),
            Err(ParseError::InvalidData { .. })
        ));

        // Empty segment (seg_starts[1] == seg_starts[2]) -> InvalidData
        let empty_seg = build_synth_adv_acl(SynthAdvClip {
            version: 10,
            rot_fmt: ROT_FMT_QUATF_FULL,
            trans_fmt: VEC_FMT_FULL,
            num_tracks: 1,
            num_samples: 4,
            sample_rate: 30.0,
            has_database: false,
            has_stripped_keyframes: false,
            pad_rot_fmts: false,
            db_clip_header_offset: 0,
            rot_types: &[SUBTRACK_DEFAULT],
            trans_types: &[SUBTRACK_DEFAULT],
            const_data: vec![],
            clip_ranges: vec![],
            seg_starts: vec![0, 2, 2, 4],
            segments: vec![
                SynthAdvSegment {
                    pose_bits: 0,
                    sample_indices: 0,
                    fmts: vec![],
                    ranges: vec![],
                    anim: vec![],
                },
                SynthAdvSegment {
                    pose_bits: 0,
                    sample_indices: 0,
                    fmts: vec![],
                    ranges: vec![],
                    anim: vec![],
                },
                SynthAdvSegment {
                    pose_bits: 0,
                    sample_indices: 0,
                    fmts: vec![],
                    ranges: vec![],
                    anim: vec![],
                },
            ],
        });
        assert!(matches!(
            decode_acl_tracks(&empty_seg, &[0], 1),
            Err(ParseError::InvalidData { .. })
        ));
    }

    #[test]
    fn decodes_32_frame_stripped_segment_without_shift_overflow() {
        let mut bw = BitWriterBe::new();
        for f in [0.0f32, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0] {
            bw.push_f32(f);
        }
        for f in [0.0f32, 0.0, 0.0, 1.0, 31.0, 62.0, 93.0] {
            bw.push_f32(f);
        }
        let clip = build_synth_adv_acl(SynthAdvClip {
            version: 10,
            rot_fmt: ROT_FMT_QUATF_FULL,
            trans_fmt: VEC_FMT_FULL,
            num_tracks: 1,
            num_samples: 32,
            sample_rate: 30.0,
            has_database: false,
            has_stripped_keyframes: true,
            pad_rot_fmts: false,
            db_clip_header_offset: 0,
            rot_types: &[SUBTRACK_ANIMATED],
            trans_types: &[SUBTRACK_ANIMATED],
            const_data: vec![],
            clip_ranges: vec![],
            seg_starts: vec![0, 32],
            segments: vec![SynthAdvSegment {
                pose_bits: 7 * 32,
                sample_indices: 0x8000_0001, // frames 0 and 31
                fmts: vec![],
                ranges: vec![],
                anim: bw.finish(),
            }],
        });
        let decoded = decode_acl_tracks(&clip, &[0], 1).unwrap();
        assert_eq!(decoded.num_frames, 32);
        assert!((decoded.tracks[0].translations[15][0] - 15.0).abs() < 1e-4);
        assert!((decoded.tracks[0].translations[31][2] - 93.0).abs() < 1e-4);
    }
}
