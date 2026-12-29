// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Cooked UE4/UE5 `UAnimSequence` reader and keyframe decompressor
//! (UEViewer `UnAnim4.cpp`, `UnMeshTypes.h`):
//! supports UE4.0–4.11 property-backed streams, UE4.12–4.22 (`SerializeCompressedData`
//! including `TransferPerTrackData` byte-swap fix), UE4.23–4.24 (`SerializeCompressedData2`),
//! UE4.25–4.27+ (`SerializeCompressedData3`), and raw `FRawAnimSequenceTrack` fallback.

use super::acl::{
    acl_clip_needs_database, decode_raw_acl_clip_with_db, read_acl_database_export, AclDatabase,
};
use super::anim_curves::{decode_compressed_curves, extract_raw_curves, extract_tracks};
use super::material::resolve_object_package_path;
use super::props::{
    read_smart_name, skip_class_serialization_control, skip_object_guid, Ctx, Prop, Props,
};
use super::static_mesh::{bulk_array, count, read_count};
use crate::archive::LoadedPackage;
use crate::assets::common::export_class_name;
use crate::binary::BinaryReader;
use crate::error::{ParseError, Result};
use crate::ir::animation::IrFloatCurve;
use crate::ir::{IrAnimSequence, IrBoneTrack, IrSkeleton};
use crate::package::primitives::read_fstring_fixed;
use crate::package::ue_version::ue;
use crate::package::{ExportEntry, ObjectRef, Package};
use std::collections::HashMap;
use std::sync::Arc;

const VER_UE4_ANIM_SUPPORT_NONUNIFORM_SCALE: i32 = 335;
const VER_UE4_SKELETON_GUID_SERIALIZATION: i32 = 338;
const VER_UE4_SKELETON_ADD_SMARTNAMES: i32 = 388;
const VER_UE4_ANIMATION_ADD_TRACKCURVES: i32 = 417;
/// UE5.5 `EUnrealEngineObjectUE5Version::ASSETREGISTRY_PACKAGEBUILDDEPENDENCIES` (1013).
/// `FACLCompressedAnimData::SerializeCompressedData` added `bCompressionFailed` in UE5.5.
const VER_UE5_ASSETREGISTRY_PACKAGEBUILDDEPENDENCIES: i32 = 1013;

/// Maximum per-track key count we will allocate from a binary header before
/// treating the stream as corrupt.
const MAX_KEYS_PER_TRACK: usize = 1_000_000;

/// Animation compression codec (`AnimationCompressionFormat`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum Acf {
    None = 0,
    Float96NoW = 1,
    Fixed48NoW = 2,
    IntervalFixed32NoW = 3,
    Fixed32NoW = 4,
    Float32NoW = 5,
    Identity = 6,
}

impl Acf {
    fn from_u8(v: u8, offset: u64) -> Result<Self> {
        match v {
            0 => Ok(Acf::None),
            1 => Ok(Acf::Float96NoW),
            2 => Ok(Acf::Fixed48NoW),
            3 => Ok(Acf::IntervalFixed32NoW),
            4 => Ok(Acf::Fixed32NoW),
            5 => Ok(Acf::Float32NoW),
            6 => Ok(Acf::Identity),
            other => Err(ParseError::Unsupported(format!(
                "unsupported UE4 animation compression format {other} at offset {offset}"
            ))),
        }
    }

    fn from_prop(p: &Prop) -> Option<Self> {
        if let Some(i) = p.as_i64() {
            return u8::try_from(i).ok().and_then(|v| Self::from_u8(v, 0).ok());
        }
        let s = p.as_str()?.rsplit("::").next()?.trim();
        match s {
            "ACF_None" => Some(Acf::None),
            "ACF_Float96NoW" => Some(Acf::Float96NoW),
            "ACF_Fixed48NoW" => Some(Acf::Fixed48NoW),
            "ACF_IntervalFixed32NoW" => Some(Acf::IntervalFixed32NoW),
            "ACF_Fixed32NoW" => Some(Acf::Fixed32NoW),
            "ACF_Float32NoW" => Some(Acf::Float32NoW),
            "ACF_Identity" => Some(Acf::Identity),
            _ => None,
        }
    }
}

/// Keyframe storage layout (`AnimationKeyFormat`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KeyFormat {
    ConstantKeyLerp,
    VariableKeyLerp,
    PerTrackCompression,
}

impl KeyFormat {
    fn offsets_per_track(self) -> usize {
        if self == Self::PerTrackCompression {
            2
        } else {
            4
        }
    }

    fn from_u8(v: u8, offset: u64) -> Result<Self> {
        match v {
            0 => Ok(KeyFormat::ConstantKeyLerp),
            1 => Ok(KeyFormat::VariableKeyLerp),
            2 => Ok(KeyFormat::PerTrackCompression),
            other => Err(ParseError::Unsupported(format!(
                "unsupported UE4 animation key format {other} at offset {offset}"
            ))),
        }
    }

    fn from_prop(p: &Prop) -> Option<Self> {
        if let Some(i) = p.as_i64() {
            return u8::try_from(i).ok().and_then(|v| Self::from_u8(v, 0).ok());
        }
        let s = p.as_str()?.rsplit("::").next()?.trim();
        match s {
            "AKF_ConstantKeyLerp" => Some(KeyFormat::ConstantKeyLerp),
            "AKF_VariableKeyLerp" => Some(KeyFormat::VariableKeyLerp),
            "AKF_PerTrackCompression" => Some(KeyFormat::PerTrackCompression),
            _ => None,
        }
    }
}

#[derive(Default)]
struct RawTrack {
    pos: Vec<[f32; 3]>,
    rot: Vec<[f32; 4]>,
    scale: Vec<[f32; 3]>,
}

struct CompressedAnimData {
    curves: Vec<IrFloatCurve>,
    key_format: KeyFormat,
    trans_format: Acf,
    rot_format: Acf,
    scale_fmt: Acf,
    scale_offsets: Vec<i32>,
    scale_strip_size: i32,
    track_offsets: Vec<i32>,
    track_to_skeleton: Vec<i32>,
    byte_stream: Vec<u8>,
    bone_codec: String,
    acl_codec: bool,
    acl_bytes: Option<Vec<u8>>,
    acl_sequence_hash: Option<u32>,
    acl_is_database: bool,
    compression_failed: bool,
    compressed_num_frames: Option<i32>,
    use_raw_only: bool,
}

fn export_reader<'a>(export: &ExportEntry, data: &'a [u8]) -> Result<(BinaryReader<'a>, &'a [u8])> {
    let off = usize::try_from(export.serial_offset).map_err(|_| ParseError::InvalidData {
        offset: 0,
        message: format!(
            "AnimSequence {}: negative serial offset",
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
            message: format!("AnimSequence {} offset exceeds buffer", export.object_name),
        });
    }
    let slice = &data[..end];
    let mut r = BinaryReader::new(slice);
    r.seek(off as u64);
    Ok((r, slice))
}

/// Returns the package path (e.g. `/Game/.../MySkeleton`) referenced by an
/// `AnimSequence`'s `Skeleton` property, if present.
pub fn anim_skeleton_path(
    pkg: &Package,
    export: &ExportEntry,
    data: &[u8],
) -> Result<Option<String>> {
    let ctx = Ctx::new(pkg)?;
    let (mut r, _) = export_reader(export, data)?;
    skip_class_serialization_control(&mut r, &ctx)?;
    let props = ctx.read_object_props(&mut r, "AnimSequence")?;
    let Some(obj) = props.get("Skeleton").and_then(Prop::as_object) else {
        return Ok(None);
    };
    Ok(resolve_object_package_path(pkg, ObjectRef::from_raw(obj)).map(|(path, _)| path))
}

/// The package path of the `Skeleton` a `SkeletalMesh` export uses.
pub fn mesh_skeleton_path(
    pkg: &Package,
    export: &ExportEntry,
    data: &[u8],
) -> Result<Option<String>> {
    let ctx = Ctx::new(pkg)?;
    let (mut r, _) = export_reader(export, data)?;
    skip_class_serialization_control(&mut r, &ctx)?;
    let props = ctx.read_object_props(&mut r, "SkeletalMesh")?;
    let Some(obj) = props.get("Skeleton").and_then(Prop::as_object) else {
        return Ok(None);
    };
    Ok(resolve_object_package_path(pkg, ObjectRef::from_raw(obj)).map(|(path, _)| path))
}

/// How much of each file [`find_anim_packages`] reads: the name table of an
/// animation package sits well inside it.
const ANIM_PROBE_BYTES: u64 = 256 * 1024;
/// Files [`find_anim_packages`] looks at before giving up on a huge project.
const ANIM_PROBE_FILES: usize = 20_000;

/// `.uasset` files under a loose `Content` folder that hold an `AnimSequence`
/// for the skeleton at `skeleton_path` (`/Game/...`), sorted by path.
///
/// Only the start of each file is read: the name table there must name both
/// the `AnimSequence` class and the skeleton's package. A caller still has to
/// open a hit to be sure.
pub fn find_anim_packages(
    content_root: &std::path::Path,
    skeleton_path: &str,
) -> Vec<std::path::PathBuf> {
    use std::io::Read;
    let has = |hay: &[u8], needle: &[u8]| {
        hay.windows(needle.len() + 1)
            .any(|w| w[needle.len()] == 0 && w[..needle.len()].eq_ignore_ascii_case(needle))
    };
    // A name with other than ASCII characters is stored as UTF-16.
    let wide: Vec<_> = skeleton_path
        .encode_utf16()
        .chain([0])
        .map(u16::to_le_bytes)
        .collect();
    let has_wide = |hay: &[u8]| {
        hay.windows(wide.len() * 2).any(|w| {
            w.as_chunks::<2>().0.iter().zip(&wide).all(|(pair, unit)| {
                pair == unit || (unit[1] == 0 && pair.eq_ignore_ascii_case(unit))
            })
        })
    };
    let mut hits = Vec::new();
    let mut dirs = vec![content_root.to_path_buf()];
    let mut seen = 0usize;
    while let Some(dir) = dirs.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                dirs.push(path);
                continue;
            }
            if !path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("uasset"))
            {
                continue;
            }
            seen += 1;
            if seen > ANIM_PROBE_FILES {
                hits.sort();
                return hits;
            }
            let mut head = Vec::new();
            let read = std::fs::File::open(&path)
                .and_then(|f| f.take(ANIM_PROBE_BYTES).read_to_end(&mut head));
            if read.is_ok()
                && has(&head, b"AnimSequence")
                && (has(&head, skeleton_path.as_bytes())
                    || (!skeleton_path.is_ascii() && has_wide(&head)))
            {
                hits.push(path);
            }
        }
    }
    hits.sort();
    hits
}

/// Reads and decompresses a cooked or raw UE4/UE5 `AnimSequence` into [`IrAnimSequence`],
/// remapping bone tracks onto `target_skeleton`.
pub fn read_anim_sequence(
    pkg: &Package,
    export: &ExportEntry,
    data: &[u8],
    target_skeleton: &IrSkeleton,
    source_skeleton: Option<&IrSkeleton>,
) -> Result<IrAnimSequence> {
    read_anim_sequence_with_db(
        pkg,
        export,
        data,
        target_skeleton,
        source_skeleton,
        |path| {
            Err(ParseError::Unsupported(format!(
                "ACL animations streamed from an AnimationDatabase require a companion database asset ({path})"
            )))
        },
    )
}

/// Reads and decompresses a cooked or raw UE4/UE5 `AnimSequence` into [`IrAnimSequence`],
/// resolving `BoneCompressionSettings` -> `UAnimBoneCompressionCodec_ACLDatabase` ->
/// `UAnimationCompressionLibraryDatabase` via `load_pkg` when `has_database` is set.
pub fn read_anim_sequence_with_db<F>(
    pkg: &Package,
    export: &ExportEntry,
    data: &[u8],
    target_skeleton: &IrSkeleton,
    source_skeleton: Option<&IrSkeleton>,
    load_pkg: F,
) -> Result<IrAnimSequence>
where
    F: FnMut(&str) -> Result<LoadedPackage>,
{
    let mut db_cache = HashMap::new();
    read_anim_sequence_with_db_cache(
        pkg,
        export,
        data,
        target_skeleton,
        source_skeleton,
        load_pkg,
        &mut db_cache,
    )
}

/// Like [`read_anim_sequence_with_db`], reusing parsed [`AclDatabase`] instances
/// across multiple animations via `db_cache` (keyed by package + object path).
pub fn read_anim_sequence_with_db_cache<F>(
    pkg: &Package,
    export: &ExportEntry,
    data: &[u8],
    target_skeleton: &IrSkeleton,
    source_skeleton: Option<&IrSkeleton>,
    mut load_pkg: F,
    db_cache: &mut HashMap<String, Arc<AclDatabase>>,
) -> Result<IrAnimSequence>
where
    F: FnMut(&str) -> Result<LoadedPackage>,
{
    let ctx = Ctx::new(pkg)?;
    let (mut r, _) = export_reader(export, data)?;
    skip_class_serialization_control(&mut r, &ctx)?;
    let props = ctx.read_object_props(&mut r, "AnimSequence")?;
    if let Some(kind) = props.get("AdditiveAnimType") {
        let name = kind.as_str().and_then(|s| s.rsplit("::").next());
        if matches!(kind.as_i64(), Some(1 | 2))
            || matches!(
                name,
                Some("AAT_LocalSpaceBase" | "AAT_RotationOffsetMeshSpace")
            )
        {
            return Err(ParseError::Unsupported(format!(
                "additive AnimSequence {} needs a base pose before export",
                export.object_name
            )));
        }
    }
    skip_object_guid(&mut r)?;
    if ctx.ue4 >= VER_UE4_SKELETON_GUID_SERIALIZATION {
        r.skip(16)?; // UAnimationAsset::SkeletonGuid
    }

    let seq_length = props
        .get("SequenceLength")
        .and_then(Prop::as_f64)
        .map(|v| v as f32)
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or(1.0);
    let prop_num_frames = props
        .get("NumFrames")
        .and_then(Prop::as_i64)
        .map(|v| v as i32)
        .unwrap_or(0);

    let fw_ver = framework_ver(&ctx);
    // UAnimSequenceBase::PostSerialize: pre-4.13 curve UIDs after Super::Serialize.
    if fw_ver < 7 && ctx.ue4 >= VER_UE4_SKELETON_ADD_SMARTNAMES {
        if let Some(curves) = props
            .get("RawCurveData")
            .and_then(Prop::as_struct)
            .and_then(|c| c.get("FloatCurves"))
            .map(Prop::as_array)
        {
            r.skip(curves.len() * 2)?;
        }
    }

    // FStripDataFlags
    let strip_global = r.read_u8()?;
    let _strip_class = r.read_u8()?;
    let raw_tracks = if (strip_global & 1) == 0 {
        let raw = read_raw_tracks(&mut r, &ctx)?;
        if ctx.ue4 >= VER_UE4_ANIMATION_ADD_TRACKCURVES {
            let _ = read_raw_tracks(&mut r, &ctx)?; // SourceRawAnimationData
        }
        raw
    } else {
        Vec::new()
    };

    // A file cut off here must still report the truncation below.
    let cut_short = export.serial_offset.saturating_add(export.serial_size) > data.len() as i64;
    let mut compressed = if fw_ver < 5 {
        Some(read_pre412_compressed(&mut r, &props)?)
    } else if r.remaining() == 0
        && !cut_short
        && raw_tracks.is_empty()
        && (props.get("DataModelInterface").is_some() || props.get("DataModel").is_some())
    {
        return Err(ParseError::Unsupported(format!(
            "uncooked UE5 AnimSequence {} stores keyframes in AnimationSequencerDataModel/DataModel rather than cooked compressed tracks",
            export.object_name
        )));
    } else {
        let b_serialize_compressed = r.read_bool32()?;
        if b_serialize_compressed {
            let mut c = read_compressed(&mut r, &ctx, prop_num_frames, seq_length, |bone_codec| {
                inspect_settings_acl_hint(pkg, data, &props, bone_codec, &mut load_pkg)
            })?;
            if r.remaining() >= 4 {
                c.use_raw_only |= r.read_bool32()?;
            }
            Some(c)
        } else {
            None
        }
    };

    let mut seq = IrAnimSequence::new(export.object_name.clone());
    if let Some(c) = &mut compressed {
        seq.curves = std::mem::take(&mut c.curves);
    }
    if seq.curves.is_empty() {
        seq.curves = extract_raw_curves(&props);
    }

    if let Some(c) = compressed.as_ref() {
        if c.compression_failed && c.acl_bytes.is_none() && raw_tracks.is_empty() {
            return Err(ParseError::InvalidData {
                offset: 0,
                message: format!(
                    "AnimSequence {} has bCompressionFailed set with no valid clip",
                    export.object_name
                ),
            });
        }
    }

    let compressed_tracks = compressed.as_ref().filter(|c| !c.use_raw_only);
    let clamped_compressed = compressed_tracks
        .and_then(|c| c.compressed_num_frames)
        .filter(|&n| n > 0)
        .map(|n| n.min(MAX_KEYS_PER_TRACK as i32));
    let num_frames = clamped_compressed
        .unwrap_or(prop_num_frames.min(MAX_KEYS_PER_TRACK as i32))
        .max(1);
    // In UE4, N frames span (N - 1) intervals over SequenceLength (RateScale is playback speed).
    let rate = (num_frames - 1).max(1) as f32 / seq_length;

    seq.rate = rate;
    seq.num_frames = num_frames;

    let bone_lookup = build_target_bone_lookup(target_skeleton);

    if let Some(c) = compressed_tracks {
        if c.compression_failed && c.acl_bytes.is_none() {
            if raw_tracks.is_empty() {
                return Err(ParseError::InvalidData {
                    offset: 0,
                    message: format!(
                        "AnimSequence {} has bCompressionFailed set with no valid clip",
                        export.object_name
                    ),
                });
            }
        } else if c.acl_bytes.is_some() || c.acl_is_database {
            let clip = if let Some(acl_bytes) = &c.acl_bytes {
                if acl_clip_needs_database(acl_bytes) {
                    let db = resolve_acl_database(
                        pkg,
                        data,
                        &props,
                        &c.bone_codec,
                        c.acl_sequence_hash,
                        &mut load_pkg,
                        db_cache,
                    )?;
                    decode_raw_acl_clip_with_db(acl_bytes, Some(db.as_ref()))?
                } else {
                    decode_raw_acl_clip_with_db(acl_bytes, None)?
                }
            } else {
                let db = resolve_acl_database(
                    pkg,
                    data,
                    &props,
                    &c.bone_codec,
                    c.acl_sequence_hash,
                    &mut load_pkg,
                    db_cache,
                )?;
                let seq_hash = c.acl_sequence_hash.ok_or_else(|| ParseError::InvalidData {
                    offset: 0,
                    message: format!(
                        "cooked ACLDatabase AnimSequence {} missing SequenceNameHash",
                        export.object_name
                    ),
                })?;
                let clip_bytes = db.clip_for_sequence_hash(seq_hash).ok_or_else(|| {
                    ParseError::InvalidData {
                        offset: 0,
                        message: format!(
                            "AnimSequence {} (SequenceNameHash 0x{seq_hash:08x}) missing from AnimationCompressionLibraryDatabase",
                            export.object_name
                        ),
                    }
                })?;
                decode_raw_acl_clip_with_db(clip_bytes, Some(db.as_ref()))?
            };

            let clip_frames = (clip.num_samples as i32).clamp(1, MAX_KEYS_PER_TRACK as i32);
            let effective_frames =
                clamped_compressed.unwrap_or(prop_num_frames.min(MAX_KEYS_PER_TRACK as i32));
            let clip_rate = if effective_frames > 0 {
                (effective_frames - 1).max(1) as f32 / seq_length
            } else {
                clip.sample_rate
            };
            let frames = if effective_frames > 0 {
                effective_frames
            } else {
                clip_frames
            };
            seq.rate = clip_rate;
            seq.num_frames = frames;
            let mut seen_bones = vec![false; target_skeleton.bone_count()];
            for (track_idx, (trans_opt, rot_opt, scales)) in clip.tracks.into_iter().enumerate() {
                let skel_bone = track_bone_index(&c.track_to_skeleton, track_idx);
                let Some(target_bone) = resolve_target_bone(
                    skel_bone,
                    source_skeleton,
                    &bone_lookup,
                    target_skeleton.bone_count(),
                ) else {
                    continue;
                };
                if seen_bones[target_bone] {
                    continue;
                }
                if let Some(track) = assemble_bone_track(
                    target_bone,
                    target_skeleton.bones[target_bone].bind_scale,
                    trans_opt.unwrap_or_default(),
                    Vec::new(),
                    rot_opt.unwrap_or_default(),
                    Vec::new(),
                    scales,
                    Vec::new(),
                    frames,
                    clip_rate,
                ) {
                    seen_bones[target_bone] = true;
                    seq.tracks.push(track);
                }
            }
            return Ok(seq);
        } else if c.acl_codec && raw_tracks.is_empty() {
            return Err(ParseError::InvalidData {
                offset: 0,
                message: format!(
                    "ACL AnimSequence {} has no compressed clip or database reference (BoneCodec={})",
                    export.object_name, c.bone_codec
                ),
            });
        }
        if !c.track_offsets.is_empty() && !c.byte_stream.is_empty() {
            decode_compressed_tracks(
                c,
                num_frames,
                rate,
                source_skeleton,
                &bone_lookup,
                target_skeleton,
                &mut seq,
            )?;
            return Ok(seq);
        }
    }

    if !raw_tracks.is_empty() {
        if prop_num_frames <= 0 {
            let keys = |t: &RawTrack| [t.pos.len(), t.rot.len(), t.scale.len()];
            let n = raw_tracks.iter().flat_map(keys).max().unwrap_or(1);
            seq.num_frames = n.clamp(1, MAX_KEYS_PER_TRACK) as i32;
            seq.rate = (seq.num_frames - 1).max(1) as f32 / seq_length;
        }
        let raw_bone_map = read_track_map_from_props(&props, "TrackToSkeletonMapTable");
        let map = match &compressed {
            Some(c) if raw_bone_map.is_empty() => &c.track_to_skeleton,
            _ => &raw_bone_map,
        };
        decode_raw_tracks(
            &raw_tracks,
            map,
            seq.num_frames,
            seq.rate,
            source_skeleton,
            &bone_lookup,
            target_skeleton,
            &mut seq,
        );
    }

    Ok(seq)
}

fn export_at<'a>(pkg: &'a Package, idx: usize, what: &str) -> Result<&'a ExportEntry> {
    pkg.exports.get(idx).ok_or_else(|| ParseError::InvalidData {
        offset: 0,
        message: format!(
            "{what} export index {idx} out of range ({})",
            pkg.exports.len()
        ),
    })
}

fn find_export_by_name_or_class(pkg: &Package, obj_name: &str, classes: &[&str]) -> Result<usize> {
    if !obj_name.is_empty() {
        if let Some(pos) = pkg.exports.iter().position(|e| {
            e.object_name.eq_ignore_ascii_case(obj_name)
                && (classes.is_empty()
                    || classes
                        .iter()
                        .any(|c| export_class_name(pkg, e).eq_ignore_ascii_case(c)))
        }) {
            return Ok(pos);
        }
        if let Some(pos) = pkg
            .exports
            .iter()
            .position(|e| e.object_name.eq_ignore_ascii_case(obj_name))
        {
            return Ok(pos);
        }
        return Err(ParseError::MissingExport {
            name: obj_name.to_string(),
        });
    }
    pkg.exports
        .iter()
        .position(|e| {
            classes
                .iter()
                .any(|c| export_class_name(pkg, e).eq_ignore_ascii_case(c))
        })
        .ok_or_else(|| ParseError::MissingExport {
            name: obj_name.to_string(),
        })
}

fn read_export_props(
    pkg: &Package,
    export: &ExportEntry,
    data: &[u8],
    class_hint: &str,
) -> Result<Props> {
    let ctx = Ctx::new(pkg)?;
    let (mut r, _) = export_reader(export, data)?;
    skip_class_serialization_control(&mut r, &ctx)?;
    ctx.read_object_props(&mut r, class_hint)
}

fn codec_handle_matches(bone_codec: &str, candidates: &[String]) -> bool {
    let bc = bone_codec.trim();
    if bc.is_empty() {
        return false;
    }
    candidates.iter().any(|cand| {
        let c = cand.trim();
        !c.is_empty()
            && (bc.eq_ignore_ascii_case(c)
                || bc
                    .split(['.', ':', '\''])
                    .any(|seg| seg.eq_ignore_ascii_case(c)))
    })
}

fn push_unique_name(names: &mut Vec<String>, name: &str) {
    if !name.is_empty() && !names.iter().any(|n| n.eq_ignore_ascii_case(name)) {
        names.push(name.to_string());
    }
}

#[derive(Clone, Copy, Default)]
struct SettingsCodecHint {
    is_acl: bool,
    is_database: bool,
}

fn inspect_codec_entry<F>(
    cur_pkg: &Package,
    cur_data: &[u8],
    codec_ref: ObjectRef,
    load_pkg: &mut F,
    obj_names: &mut Vec<String>,
    class_names: &mut Vec<String>,
    depth: usize,
) -> SettingsCodecHint
where
    F: FnMut(&str) -> Result<LoadedPackage>,
{
    if depth >= 8 {
        return SettingsCodecHint::default();
    }
    let owned_codec: Option<LoadedPackage>;
    let (c_pkg, c_data, c_exp_idx) = match codec_ref {
        ObjectRef::Export(ei) => (cur_pkg, cur_data, ei as usize),
        ObjectRef::Import(ii) => {
            let import_class = cur_pkg
                .imports
                .get(ii as usize)
                .map(|imp| imp.class_name.as_str())
                .unwrap_or("");
            let import_class_lower = import_class.to_ascii_lowercase();
            let import_hint = SettingsCodecHint {
                is_acl: import_class_lower.contains("acl")
                    || import_class_lower.contains("database"),
                is_database: import_class_lower.contains("acldatabase")
                    || import_class_lower.contains("database"),
            };
            push_unique_name(class_names, import_class);
            let Some((pkg_path, obj_name)) = resolve_object_package_path(cur_pkg, codec_ref) else {
                return import_hint;
            };
            push_unique_name(obj_names, &obj_name);
            let Ok(lp) = load_pkg(&pkg_path) else {
                return import_hint;
            };
            owned_codec = Some(lp);
            let lp_ref = owned_codec.as_ref().unwrap();
            let Ok(idx) = find_export_by_name_or_class(&lp_ref.package, &obj_name, &[]) else {
                return import_hint;
            };
            (&lp_ref.package, lp_ref.data.as_slice(), idx)
        }
        ObjectRef::Null => return SettingsCodecHint::default(),
    };
    let Ok(c_exp) = export_at(c_pkg, c_exp_idx, "BoneCompressionCodec") else {
        return SettingsCodecHint::default();
    };
    let class_name = export_class_name(c_pkg, c_exp);
    push_unique_name(obj_names, &c_exp.object_name);
    push_unique_name(class_names, &class_name);
    let class_lower = class_name.to_ascii_lowercase();
    let hint = if class_name.is_empty() {
        "AnimBoneCompressionCodec_ACLDatabase"
    } else {
        class_name.as_str()
    };
    let Ok(c_props) = read_export_props(c_pkg, c_exp, c_data, hint) else {
        return SettingsCodecHint {
            is_acl: class_lower.contains("acl") || class_lower.contains("database"),
            is_database: class_lower.contains("acldatabase") || class_lower.contains("database"),
        };
    };
    if c_props
        .get("DatabaseAsset")
        .and_then(Prop::as_object)
        .is_some_and(|v| v != 0)
    {
        return SettingsCodecHint {
            is_acl: true,
            is_database: true,
        };
    }
    if let Some(fb_raw) = c_props
        .get("SafetyFallbackCodec")
        .and_then(Prop::as_object)
        .filter(|&v| v != 0)
    {
        let fb = inspect_codec_entry(
            c_pkg,
            c_data,
            ObjectRef::from_raw(fb_raw),
            load_pkg,
            obj_names,
            class_names,
            depth + 1,
        );
        return SettingsCodecHint {
            is_acl: fb.is_acl || class_lower.contains("acl") || class_lower.contains("database"),
            is_database: fb.is_database
                || class_lower.contains("acldatabase")
                || class_lower.contains("database"),
        };
    }
    SettingsCodecHint {
        is_acl: class_lower.contains("acl") || class_lower.contains("database"),
        is_database: class_lower.contains("acldatabase") || class_lower.contains("database"),
    }
}

fn inspect_settings_acl_hint<F>(
    anim_pkg: &Package,
    anim_data: &[u8],
    anim_props: &Props,
    bone_codec: &str,
    load_pkg: &mut F,
) -> SettingsCodecHint
where
    F: FnMut(&str) -> Result<LoadedPackage>,
{
    let Some(settings_raw) = anim_props
        .get("BoneCompressionSettings")
        .and_then(Prop::as_object)
        .filter(|&v| v != 0)
    else {
        return SettingsCodecHint::default();
    };
    let owned_settings: Option<LoadedPackage>;
    let (s_pkg, s_data, s_exp_idx) = match ObjectRef::from_raw(settings_raw) {
        ObjectRef::Export(ei) => (anim_pkg, anim_data, ei as usize),
        obj @ ObjectRef::Import(_) => {
            let Some((pkg_path, obj_name)) = resolve_object_package_path(anim_pkg, obj) else {
                return SettingsCodecHint::default();
            };
            let Ok(lp) = load_pkg(&pkg_path) else {
                return SettingsCodecHint::default();
            };
            owned_settings = Some(lp);
            let lp_ref = owned_settings.as_ref().unwrap();
            let Ok(idx) = find_export_by_name_or_class(
                &lp_ref.package,
                &obj_name,
                &["AnimBoneCompressionSettings"],
            ) else {
                return SettingsCodecHint::default();
            };
            (&lp_ref.package, lp_ref.data.as_slice(), idx)
        }
        ObjectRef::Null => return SettingsCodecHint::default(),
    };
    let Ok(s_exp) = export_at(s_pkg, s_exp_idx, "BoneCompressionSettings") else {
        return SettingsCodecHint::default();
    };
    let Ok(s_props) = read_export_props(s_pkg, s_exp, s_data, "AnimBoneCompressionSettings") else {
        return SettingsCodecHint::default();
    };
    let codec_refs: Vec<i32> = s_props
        .get("Codecs")
        .map(Prop::as_array)
        .unwrap_or(&[])
        .iter()
        .filter_map(Prop::as_object)
        .filter(|&v| v != 0)
        .collect();

    let mut fallback = SettingsCodecHint::default();
    for codec_raw in codec_refs {
        let mut obj_names = Vec::new();
        let mut class_names = Vec::new();
        let hint = inspect_codec_entry(
            s_pkg,
            s_data,
            ObjectRef::from_raw(codec_raw),
            load_pkg,
            &mut obj_names,
            &mut class_names,
            0,
        );
        if codec_handle_matches(bone_codec, &obj_names)
            || codec_handle_matches(bone_codec, &class_names)
        {
            return hint;
        }
        fallback.is_acl |= hint.is_acl;
        fallback.is_database |= hint.is_database;
    }
    fallback
}

struct ResolvedCodecDb {
    obj_names: Vec<String>,
    class_names: Vec<String>,
    db: Arc<AclDatabase>,
}

struct FailedCodecDb {
    obj_names: Vec<String>,
    class_names: Vec<String>,
    err: ParseError,
}

fn resolve_acl_database<F>(
    anim_pkg: &Package,
    anim_data: &[u8],
    anim_props: &Props,
    bone_codec: &str,
    acl_sequence_hash: Option<u32>,
    load_pkg: &mut F,
    db_cache: &mut HashMap<String, Arc<AclDatabase>>,
) -> Result<Arc<AclDatabase>>
where
    F: FnMut(&str) -> Result<LoadedPackage>,
{
    let Some(settings_raw) = anim_props
        .get("BoneCompressionSettings")
        .and_then(Prop::as_object)
        .filter(|&v| v != 0)
    else {
        return Err(ParseError::Unsupported(
            "ACL animations streamed from an AnimationDatabase require BoneCompressionSettings"
                .into(),
        ));
    };

    let owned_settings: Option<LoadedPackage>;
    let (s_pkg, s_data, s_ubulk, s_exp_idx) = match ObjectRef::from_raw(settings_raw) {
        ObjectRef::Export(ei) => (anim_pkg, anim_data, None, ei as usize),
        obj @ ObjectRef::Import(_) => {
            let (pkg_path, obj_name) =
                resolve_object_package_path(anim_pkg, obj).ok_or_else(|| {
                    ParseError::Unsupported(
                        "cannot resolve BoneCompressionSettings import path".into(),
                    )
                })?;
            let lp = load_pkg(&pkg_path)?;
            owned_settings = Some(lp);
            let lp_ref = owned_settings.as_ref().unwrap();
            let idx = find_export_by_name_or_class(
                &lp_ref.package,
                &obj_name,
                &["AnimBoneCompressionSettings"],
            )?;
            (
                &lp_ref.package,
                lp_ref.data.as_slice(),
                lp_ref.bulk.as_deref(),
                idx,
            )
        }
        ObjectRef::Null => {
            return Err(ParseError::InvalidData {
                offset: 0,
                message: "null BoneCompressionSettings reference".into(),
            })
        }
    };

    let s_exp = export_at(s_pkg, s_exp_idx, "BoneCompressionSettings")?;
    let s_props = read_export_props(s_pkg, s_exp, s_data, "AnimBoneCompressionSettings")?;
    let codec_refs: Vec<i32> = s_props
        .get("Codecs")
        .map(Prop::as_array)
        .unwrap_or(&[])
        .iter()
        .filter_map(Prop::as_object)
        .filter(|&v| v != 0)
        .collect();

    let mut candidates = Vec::new();
    let mut failed_codecs: Vec<FailedCodecDb> = Vec::new();
    for codec_raw in codec_refs {
        let mut obj_names = Vec::new();
        let mut class_names = Vec::new();
        match resolve_codec_database(
            s_pkg,
            s_data,
            s_ubulk,
            ObjectRef::from_raw(codec_raw),
            load_pkg,
            db_cache,
            &mut obj_names,
            &mut class_names,
            0,
        ) {
            Ok(Some(db)) => candidates.push(ResolvedCodecDb {
                obj_names,
                class_names,
                db,
            }),
            Ok(None) => {}
            Err(err) => failed_codecs.push(FailedCodecDb {
                obj_names,
                class_names,
                err,
            }),
        }
    }

    if let Some(best) = candidates
        .iter()
        .find(|c| codec_handle_matches(bone_codec, &c.obj_names))
    {
        return Ok(Arc::clone(&best.db));
    }

    if let Some(pos) = failed_codecs
        .iter()
        .position(|f| codec_handle_matches(bone_codec, &f.obj_names))
    {
        return Err(failed_codecs.swap_remove(pos).err);
    }

    if let Some(best) = acl_sequence_hash
        .and_then(|seq_hash| {
            candidates
                .iter()
                .find(|c| c.db.clip_for_sequence_hash(seq_hash).is_some())
        })
        .or_else(|| {
            candidates
                .iter()
                .find(|c| codec_handle_matches(bone_codec, &c.class_names))
        })
    {
        return Ok(Arc::clone(&best.db));
    }

    if let Some(pos) = failed_codecs
        .iter()
        .position(|f| codec_handle_matches(bone_codec, &f.class_names))
    {
        return Err(failed_codecs.swap_remove(pos).err);
    }

    if let Some(best) = candidates.first() {
        return Ok(Arc::clone(&best.db));
    }

    Err(failed_codecs.pop().map(|f| f.err).unwrap_or_else(|| {
        ParseError::Unsupported(
            "BoneCompressionSettings has no ACLDatabase codec with a DatabaseAsset".into(),
        )
    }))
}

#[allow(clippy::too_many_arguments)]
fn resolve_codec_database<F>(
    cur_pkg: &Package,
    cur_data: &[u8],
    cur_ubulk: Option<&[u8]>,
    codec_ref: ObjectRef,
    load_pkg: &mut F,
    db_cache: &mut HashMap<String, Arc<AclDatabase>>,
    obj_names: &mut Vec<String>,
    class_names: &mut Vec<String>,
    depth: usize,
) -> Result<Option<Arc<AclDatabase>>>
where
    F: FnMut(&str) -> Result<LoadedPackage>,
{
    if depth >= 8 {
        return Ok(None);
    }
    let owned_codec: Option<LoadedPackage>;
    let (c_pkg, c_data, c_ubulk, c_exp_idx) = match codec_ref {
        ObjectRef::Export(ei) => (cur_pkg, cur_data, cur_ubulk, ei as usize),
        ObjectRef::Import(ii) => {
            if let Some(imp) = cur_pkg.imports.get(ii as usize) {
                push_unique_name(class_names, &imp.class_name);
            }
            let (pkg_path, obj_name) =
                resolve_object_package_path(cur_pkg, codec_ref).ok_or_else(|| {
                    ParseError::Unsupported("cannot resolve ACL codec import path".into())
                })?;
            push_unique_name(obj_names, &obj_name);
            let lp = load_pkg(&pkg_path)?;
            owned_codec = Some(lp);
            let lp_ref = owned_codec.as_ref().unwrap();
            let idx = find_export_by_name_or_class(
                &lp_ref.package,
                &obj_name,
                &[
                    "AnimBoneCompressionCodec_ACLDatabase",
                    "AnimBoneCompressionCodec_ACL",
                ],
            )?;
            (
                &lp_ref.package,
                lp_ref.data.as_slice(),
                lp_ref.bulk.as_deref(),
                idx,
            )
        }
        ObjectRef::Null => return Ok(None),
    };

    let c_exp = export_at(c_pkg, c_exp_idx, "BoneCompressionCodec")?;
    let class_name = export_class_name(c_pkg, c_exp);
    push_unique_name(obj_names, &c_exp.object_name);
    push_unique_name(class_names, &class_name);
    let hint = if class_name.is_empty() {
        "AnimBoneCompressionCodec_ACLDatabase"
    } else {
        class_name.as_str()
    };
    let c_props = read_export_props(c_pkg, c_exp, c_data, hint)?;

    if let Some(db_raw) = c_props
        .get("DatabaseAsset")
        .and_then(Prop::as_object)
        .filter(|&v| v != 0)
    {
        return match ObjectRef::from_raw(db_raw) {
            ObjectRef::Export(ei) => {
                let db_exp = export_at(c_pkg, ei as usize, "DatabaseAsset")?;
                let db = read_acl_database_export(c_pkg, db_exp, c_data, c_ubulk)?;
                Ok(Some(Arc::new(db)))
            }
            obj @ ObjectRef::Import(_) => {
                let (db_pkg_path, db_obj_name) = resolve_object_package_path(c_pkg, obj)
                    .ok_or_else(|| {
                        ParseError::Unsupported("cannot resolve DatabaseAsset import path".into())
                    })?;
                let cache_key = format!(
                    "{}::{}",
                    db_pkg_path.to_ascii_lowercase(),
                    db_obj_name.to_ascii_lowercase()
                );
                if let Some(cached) = db_cache.get(&cache_key) {
                    return Ok(Some(Arc::clone(cached)));
                }
                let db_lp = load_pkg(&db_pkg_path)?;
                let idx = find_export_by_name_or_class(
                    &db_lp.package,
                    &db_obj_name,
                    &["AnimationCompressionLibraryDatabase"],
                )?;
                let db_exp = export_at(&db_lp.package, idx, "AnimationCompressionLibraryDatabase")?;
                let db = Arc::new(read_acl_database_export(
                    &db_lp.package,
                    db_exp,
                    &db_lp.data,
                    db_lp.bulk.as_deref(),
                )?);
                db_cache.insert(cache_key, Arc::clone(&db));
                Ok(Some(db))
            }
            ObjectRef::Null => Ok(None),
        };
    }

    if let Some(fb_raw) = c_props
        .get("SafetyFallbackCodec")
        .and_then(Prop::as_object)
        .filter(|&v| v != 0)
    {
        return resolve_codec_database(
            c_pkg,
            c_data,
            c_ubulk,
            ObjectRef::from_raw(fb_raw),
            load_pkg,
            db_cache,
            obj_names,
            class_names,
            depth + 1,
        );
    }

    Ok(None)
}

fn framework_ver(ctx: &Ctx) -> i32 {
    if let Some(cv) = ctx.custom_version(0xCFFC743F, 0x43B04480, 0x939114DF, 0x171D2073) {
        return cv;
    }
    let v = |a, b| ctx.at_least(a, b);
    if v(4, 25) {
        37
    } else if v(4, 24) {
        36
    } else if v(4, 22) {
        35
    } else if v(4, 20) {
        34
    } else if v(4, 19) {
        33
    } else if v(4, 18) {
        30
    } else if v(4, 17) {
        28
    } else if v(4, 16) {
        23
    } else if v(4, 15) {
        22
    } else if v(4, 14) {
        17
    } else if v(4, 13) {
        12
    } else if v(4, 12) {
        6
    } else {
        0
    }
}

fn read_curve_names(r: &mut BinaryReader, ctx: &Ctx) -> Result<Vec<(String, i32)>> {
    let n = read_count(r, 8)?;
    // Both modern FSmartName and plain FName store only a display name, no flags.
    (0..n).map(|_| Ok((read_smart_name(r, ctx)?, 0))).collect()
}

fn read_curve_stream(
    r: &mut BinaryReader,
    names: &[(String, i32)],
    duration: f32,
) -> Result<Vec<IrFloatCurve>> {
    let codec = read_fstring_fixed(r)?;
    let len = read_count(r, 1)?;
    Ok(decode_compressed_curves(
        &codec,
        names,
        r.read_bytes(len)?,
        duration,
    ))
}

fn read_raw_tracks(r: &mut BinaryReader, ctx: &Ctx) -> Result<Vec<RawTrack>> {
    let n = r.read_i32()?;
    let n = count(r, n, 16)?;
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        let pos = read_bulk_vec3(r)?;
        let rot = read_bulk_quat(r)?;
        let scale = if ctx.ue4 >= VER_UE4_ANIM_SUPPORT_NONUNIFORM_SCALE {
            read_bulk_vec3(r)?
        } else {
            Vec::new()
        };
        out.push(RawTrack { pos, rot, scale });
    }
    Ok(out)
}

fn read_bulk_vec3(r: &mut BinaryReader) -> Result<Vec<[f32; 3]>> {
    let (elem, n, bytes) = bulk_array(r)?;
    if n == 0 {
        return Ok(Vec::new());
    }
    let mut br = BinaryReader::new(bytes);
    match elem {
        12 => {
            let mut out = Vec::with_capacity(n);
            for _ in 0..n {
                out.push([br.read_f32()?, br.read_f32()?, br.read_f32()?]);
            }
            Ok(out)
        }
        24 => {
            let mut out = Vec::with_capacity(n);
            for _ in 0..n {
                out.push([
                    br.read_f64()? as f32,
                    br.read_f64()? as f32,
                    br.read_f64()? as f32,
                ]);
            }
            Ok(out)
        }
        other => Err(ParseError::InvalidData {
            offset: r.position(),
            message: format!("unexpected raw vector key element size {other}"),
        }),
    }
}

fn read_bulk_quat(r: &mut BinaryReader) -> Result<Vec<[f32; 4]>> {
    let (elem, n, bytes) = bulk_array(r)?;
    if n == 0 {
        return Ok(Vec::new());
    }
    let mut br = BinaryReader::new(bytes);
    match elem {
        16 => {
            let mut out = Vec::with_capacity(n);
            for _ in 0..n {
                out.push([
                    br.read_f32()?,
                    br.read_f32()?,
                    br.read_f32()?,
                    br.read_f32()?,
                ]);
            }
            Ok(out)
        }
        32 => {
            let mut out = Vec::with_capacity(n);
            for _ in 0..n {
                out.push([
                    br.read_f64()? as f32,
                    br.read_f64()? as f32,
                    br.read_f64()? as f32,
                    br.read_f64()? as f32,
                ]);
            }
            Ok(out)
        }
        other => Err(ParseError::InvalidData {
            offset: r.position(),
            message: format!("unexpected raw RotKeys element size {other}"),
        }),
    }
}

fn read_i32_array(r: &mut BinaryReader) -> Result<Vec<i32>> {
    let n = r.read_i32()?;
    let n = count(r, n, 4)?;
    (0..n).map(|_| r.read_i32()).collect()
}

fn read_track_map_from_props(props: &Props, name: &str) -> Vec<i32> {
    let Some(arr) = props.get(name).map(Prop::as_array) else {
        return Vec::new();
    };
    arr.iter()
        .map(|item| {
            item.as_struct()
                .and_then(|s| s.get("BoneTreeIndex"))
                .and_then(Prop::as_i64)
                .map(|v| v as i32)
                .unwrap_or(-1)
        })
        .collect()
}

fn read_pre412_compressed(r: &mut BinaryReader, props: &Props) -> Result<CompressedAnimData> {
    let key_format = props
        .get("KeyEncodingFormat")
        .and_then(KeyFormat::from_prop)
        .unwrap_or(KeyFormat::ConstantKeyLerp);
    let trans_format = props
        .get("TranslationCompressionFormat")
        .and_then(Acf::from_prop)
        .unwrap_or(Acf::None);
    let rot_format = props
        .get("RotationCompressionFormat")
        .and_then(Acf::from_prop)
        .unwrap_or(Acf::None);
    let scale_fmt = props
        .get("ScaleCompressionFormat")
        .and_then(Acf::from_prop)
        .unwrap_or(Acf::None);
    let track_offsets = props
        .get("CompressedTrackOffsets")
        .map(Prop::as_array)
        .unwrap_or(&[])
        .iter()
        .filter_map(Prop::as_i64)
        .map(|v| v as i32)
        .collect::<Vec<_>>();
    let (scale_offsets, scale_strip_size) = props
        .get("CompressedScaleOffsets")
        .and_then(Prop::as_struct)
        .map(|s| {
            let off: Vec<i32> = s
                .get("OffsetData")
                .map(Prop::as_array)
                .unwrap_or(&[])
                .iter()
                .filter_map(Prop::as_i64)
                .map(|v| v as i32)
                .collect();
            let strip = s.get("StripSize").and_then(Prop::as_i64).unwrap_or(1) as i32;
            (off, strip)
        })
        .unwrap_or_default();
    let track_to_skeleton = {
        let compressed_map = read_track_map_from_props(props, "CompressedTrackToSkeletonMapTable");
        if compressed_map.is_empty() {
            read_track_map_from_props(props, "TrackToSkeletonMapTable")
        } else {
            compressed_map
        }
    };
    let n = r.read_i32()?;
    let n = count(r, n, 1)?;
    let mut byte_stream = r.read_bytes(n)?.to_vec();
    if key_format == KeyFormat::PerTrackCompression && !scale_offsets.is_empty() {
        byte_stream = transfer_per_track_data(
            &byte_stream,
            &track_offsets,
            &scale_offsets,
            scale_strip_size,
            props.get("NumFrames").and_then(Prop::as_i64).unwrap_or(0) as i32,
        )?;
    }
    Ok(CompressedAnimData {
        curves: Vec::new(),
        key_format,
        trans_format,
        rot_format,
        scale_fmt,
        scale_offsets,
        scale_strip_size,
        track_offsets,
        track_to_skeleton,
        byte_stream,
        bone_codec: String::new(),
        acl_codec: false,
        acl_bytes: None,
        acl_sequence_hash: None,
        acl_is_database: false,
        compression_failed: false,
        compressed_num_frames: None,
        use_raw_only: false,
    })
}

fn read_compressed(
    r: &mut BinaryReader,
    ctx: &Ctx,
    frames: i32,
    duration: f32,
    inspect_settings: impl FnMut(&str) -> SettingsCodecHint,
) -> Result<CompressedAnimData> {
    if !ctx.at_least(4, 23) {
        return read_compressed_v1(r, ctx, frames, duration);
    }
    let start = r.position();
    let result = if ctx.at_least(4, 25) {
        read_compressed_v3(r, ctx, duration, inspect_settings)
    } else {
        read_compressed_v2(r, ctx, duration)
    };
    // Only versioned UE4 files infer the newest minor from a shared number.
    // Unversioned packages already use the explicitly selected release.
    let minors: &[u8] = match (ctx.pkg.header.unversioned, ctx.ue5, ctx.ue4) {
        (false, 0, 517) => &[22, 21],
        (false, 0, 518) => &[24],
        _ => return result,
    };
    // A wrong layout can still parse if offsets look like a bone map.
    let validate = |data: CompressedAnimData| {
        let expected = data.track_to_skeleton.len() * data.key_format.offsets_per_track();
        if !data.track_offsets.is_empty() && data.track_offsets.len() != expected {
            return Err(ParseError::InvalidData {
                offset: start,
                message: "animation track offsets do not match the bone map".into(),
            });
        }
        Ok(data)
    };
    result.and_then(validate).or_else(|original| {
        let mut older = ctx.clone();
        for &minor in minors {
            older.ver = ue(4, minor);
            r.seek(start);
            let retry = if older.at_least(4, 23) {
                read_compressed_v2(r, &older, duration)
            } else {
                read_compressed_v1(r, &older, frames, duration)
            };
            if let Ok(data) = retry.and_then(validate) {
                return Ok(data);
            }
        }
        Err(original)
    })
}

/// UE4.12–4.22: `UAnimSequence4::SerializeCompressedData`.
fn read_compressed_v1(
    r: &mut BinaryReader,
    ctx: &Ctx,
    prop_num_frames: i32,
    duration: f32,
) -> Result<CompressedAnimData> {
    let kf_pos = r.position();
    let key_format = KeyFormat::from_u8(r.read_u8()?, kf_pos)?;
    let tf_pos = r.position();
    let trans_format = Acf::from_u8(r.read_u8()?, tf_pos)?;
    let rf_pos = r.position();
    let rot_format = Acf::from_u8(r.read_u8()?, rf_pos)?;
    let sf_pos = r.position();
    let scale_fmt = Acf::from_u8(r.read_u8()?, sf_pos)?;

    let track_offsets = read_i32_array(r)?;
    let scale_offsets = read_i32_array(r)?;
    let scale_strip_size = r.read_i32()?;

    if ctx.at_least(4, 21) {
        let seg_count = r.read_i32()?;
        let seg_count = count(r, seg_count, 15)?;
        r.skip(seg_count * 15)?; // FCompressedSegment: 3*i32 + 3*u8
    }

    let track_to_skeleton = read_i32_array(r)?;

    let mut curves = Vec::new();
    let curve_names = if !ctx.at_least(4, 22) {
        let tracks = ctx.read_object_props(r, "RawCurveTracks")?;
        if !ctx.at_least(4, 13) {
            if let Some(arr) = tracks.get("FloatCurves").map(Prop::as_array) {
                r.skip(arr.len() * 2)?;
            }
        }
        curves = extract_tracks(&tracks);
        Vec::new()
    } else {
        read_curve_names(r, ctx)?
    };

    if ctx.at_least(4, 17) {
        let _compressed_raw_data_size = r.read_i32()?;
    }
    let compressed_num_frames = if ctx.at_least(4, 22) {
        Some(r.read_i32()?)
    } else {
        None
    };

    let num_bytes = r.read_i32()?;
    let num_bytes = count(r, num_bytes, 1)?;
    let mut byte_stream = r.read_bytes(num_bytes)?.to_vec();

    if ctx.at_least(4, 22) {
        curves = read_curve_stream(r, &curve_names, duration)?;
    }

    if key_format == KeyFormat::PerTrackCompression && !scale_offsets.is_empty() {
        let frames_hint = compressed_num_frames
            .filter(|&n| n > 0)
            .unwrap_or(prop_num_frames);
        byte_stream = transfer_per_track_data(
            &byte_stream,
            &track_offsets,
            &scale_offsets,
            scale_strip_size,
            frames_hint,
        )?;
    }

    Ok(CompressedAnimData {
        curves,
        key_format,
        trans_format,
        rot_format,
        scale_fmt,
        scale_offsets,
        scale_strip_size,
        track_offsets,
        track_to_skeleton,
        byte_stream,
        bone_codec: String::new(),
        acl_codec: false,
        acl_bytes: None,
        acl_sequence_hash: None,
        acl_is_database: false,
        compression_failed: false,
        compressed_num_frames,
        use_raw_only: false,
    })
}

/// UE4.23–4.24: `UAnimSequence4::SerializeCompressedData2`.
fn read_compressed_v2(
    r: &mut BinaryReader,
    ctx: &Ctx,
    duration: f32,
) -> Result<CompressedAnimData> {
    let _raw_size = r.read_i32()?;
    let track_to_skeleton = read_i32_array(r)?;
    let curve_names = read_curve_names(r, ctx)?;

    let kf_pos = r.position();
    let key_format = KeyFormat::from_u8(r.read_u8()?, kf_pos)?;
    let tf_pos = r.position();
    let trans_format = Acf::from_u8(r.read_u8()?, tf_pos)?;
    let rf_pos = r.position();
    let rot_format = Acf::from_u8(r.read_u8()?, rf_pos)?;
    let sf_pos = r.position();
    let scale_fmt = Acf::from_u8(r.read_u8()?, sf_pos)?;

    let compressed_num_frames = r.read_i32()?;
    let track_offsets_num = r.read_i32()?;
    let scale_offsets_num = r.read_i32()?;
    let scale_strip_size = r.read_i32()?;
    let byte_stream_num = r.read_i32()?;

    let num_bytes = r.read_i32()?;
    let b_use_bulk = r.read_bool32()?;
    if b_use_bulk {
        return Err(ParseError::Unsupported(
            "UE4 streamed bulk animations (bUseBulkDataForLoad) are not supported yet".into(),
        ));
    }

    let view_pos = r.position();
    let serialized = r.read_bytes(count(r, num_bytes, 1)?)?;
    let (track_offsets, scale_offsets, byte_stream) = split_serialized_views(
        serialized,
        view_pos,
        track_offsets_num,
        scale_offsets_num,
        byte_stream_num,
    )?;

    let curves = read_curve_stream(r, &curve_names, duration)?;

    Ok(CompressedAnimData {
        curves,
        key_format,
        trans_format,
        rot_format,
        scale_fmt,
        scale_offsets,
        scale_strip_size,
        track_offsets,
        track_to_skeleton,
        byte_stream,
        bone_codec: String::new(),
        acl_codec: false,
        acl_bytes: None,
        acl_sequence_hash: None,
        acl_is_database: false,
        compression_failed: false,
        compressed_num_frames: Some(compressed_num_frames),
        use_raw_only: false,
    })
}

fn has_acl_tag(bytes: &[u8]) -> bool {
    const TAG: [u8; 4] = 0xAC11_AC11u32.to_le_bytes();
    [8usize, 0, 4, 12, 16]
        .into_iter()
        .any(|off| bytes.get(off..off + 4) == Some(&TAG))
}

fn is_ue55_or_later(ctx: &Ctx) -> bool {
    ctx.at_least(5, 5) || ctx.ue5 >= VER_UE5_ASSETREGISTRY_PACKAGEBUILDDEPENDENCIES
}

/// UE4.25–4.27+: `UAnimSequence4::SerializeCompressedData3`.
fn read_compressed_v3<F>(
    r: &mut BinaryReader,
    ctx: &Ctx,
    duration: f32,
    mut inspect_settings: F,
) -> Result<CompressedAnimData>
where
    F: FnMut(&str) -> SettingsCodecHint,
{
    let _raw_size = r.read_i32()?;
    let track_to_skeleton = read_i32_array(r)?;
    let curve_names = read_curve_names(r, ctx)?;

    let num_bytes = r.read_i32()?;
    let b_use_bulk = r.read_bool32()?;
    if b_use_bulk {
        return Err(ParseError::Unsupported(
            "UE4 streamed bulk animations (bUseBulkDataForLoad) are not supported yet".into(),
        ));
    }
    let view_pos = r.position();
    let serialized = r.read_bytes(count(r, num_bytes, 1)?)?;

    let bone_codec = read_fstring_fixed(r)?;
    let curves = read_curve_stream(r, &curve_names, duration)?;

    if bone_codec.is_empty() && !has_acl_tag(serialized) {
        return Ok(CompressedAnimData {
            curves,
            key_format: KeyFormat::ConstantKeyLerp,
            trans_format: Acf::None,
            rot_format: Acf::None,
            scale_fmt: Acf::Identity,
            scale_offsets: Vec::new(),
            scale_strip_size: 0,
            track_offsets: Vec::new(),
            track_to_skeleton,
            byte_stream: Vec::new(),
            bone_codec,
            acl_codec: false,
            acl_bytes: None,
            acl_sequence_hash: None,
            acl_is_database: false,
            compression_failed: false,
            compressed_num_frames: None,
            use_raw_only: true,
        });
    }
    let codec_lower = bone_codec.to_ascii_lowercase();
    let mut settings_hint = SettingsCodecHint::default();
    let mut is_acl =
        codec_lower.contains("acl") || codec_lower.contains("database") || has_acl_tag(serialized);
    if serialized.is_empty()
        && !bone_codec.is_empty()
        && (!is_acl || !(codec_lower.contains("acldatabase") || codec_lower.contains("database")))
    {
        settings_hint = inspect_settings(&bone_codec);
        is_acl |= settings_hint.is_acl;
    }
    if is_acl {
        let compressed_num_frames = if r.remaining() >= 4 {
            let n = r.read_i32()?;
            if n < 0 || n > MAX_KEYS_PER_TRACK as i32 {
                return Err(ParseError::InvalidData {
                    offset: r.position().saturating_sub(4),
                    message: format!("implausible ACL CompressedNumberOfFrames {n}"),
                });
            }
            Some(n)
        } else {
            None
        };
        let is_ue55 = is_ue55_or_later(ctx);
        let has_db_name = codec_lower.contains("acldatabase")
            || codec_lower.contains("database")
            || settings_hint.is_database
            || (!serialized.is_empty() && acl_clip_needs_database(serialized));
        let min_after_stats = if is_ue55 { 4 } else { 0 } + if has_db_name { 4 } else { 0 };
        if ctx.editor_data() && r.remaining() >= 16 + min_after_stats {
            r.skip(16)?; // FAnimationErrorStats (editor-only: !PKG_FilterEditorOnly)
        }
        let b_compression_failed = if is_ue55 && r.remaining() >= 4 {
            r.read_bool32()?
        } else {
            false
        };

        let mut acl_bytes = if serialized.is_empty() {
            None
        } else {
            Some(serialized.to_vec())
        };
        let mut acl_sequence_hash = None;
        let is_db_layout =
            has_db_name || (serialized.is_empty() && !b_compression_failed && r.remaining() >= 8);

        if !b_compression_failed && is_db_layout {
            if r.remaining() >= 4 {
                acl_sequence_hash = Some(r.read_u32()?);
            }
            if ctx.editor_data() && acl_bytes.is_none() && r.remaining() >= 4 {
                let clip_len = r.read_i32()?;
                if clip_len > 0 && (clip_len as usize) <= r.remaining() {
                    acl_bytes = Some(r.read_bytes(clip_len as usize)?.to_vec());
                }
            }
        }
        let acl_is_database = !b_compression_failed
            && (is_db_layout || acl_bytes.as_deref().is_some_and(acl_clip_needs_database));

        return Ok(CompressedAnimData {
            curves,
            key_format: KeyFormat::ConstantKeyLerp,
            trans_format: Acf::None,
            rot_format: Acf::None,
            scale_fmt: Acf::Identity,
            scale_offsets: Vec::new(),
            scale_strip_size: 0,
            track_offsets: Vec::new(),
            track_to_skeleton,
            byte_stream: Vec::new(),
            bone_codec,
            acl_codec: true,
            acl_bytes,
            acl_sequence_hash,
            acl_is_database,
            compression_failed: b_compression_failed,
            compressed_num_frames,
            use_raw_only: false,
        });
    }

    let compressed_num_frames = r.read_i32()?;
    let kf_pos = r.position();
    let key_format = KeyFormat::from_u8(r.read_u8()?, kf_pos)?;
    let tf_pos = r.position();
    let trans_format = Acf::from_u8(r.read_u8()?, tf_pos)?;
    let rf_pos = r.position();
    let rot_format = Acf::from_u8(r.read_u8()?, rf_pos)?;
    let sf_pos = r.position();
    let scale_fmt = Acf::from_u8(r.read_u8()?, sf_pos)?;

    let byte_stream_num = r.read_i32()?;
    let track_offsets_num = r.read_i32()?;
    let scale_offsets_num = r.read_i32()?;
    let scale_strip_size = r.read_i32()?;

    let (track_offsets, scale_offsets, byte_stream) = split_serialized_views(
        serialized,
        view_pos,
        track_offsets_num,
        scale_offsets_num,
        byte_stream_num,
    )?;

    Ok(CompressedAnimData {
        curves,
        key_format,
        trans_format,
        rot_format,
        scale_fmt,
        scale_offsets,
        scale_strip_size,
        track_offsets,
        track_to_skeleton,
        byte_stream,
        bone_codec: String::new(),
        acl_codec: false,
        acl_bytes: None,
        acl_sequence_hash: None,
        acl_is_database: false,
        compression_failed: false,
        compressed_num_frames: Some(compressed_num_frames),
        use_raw_only: false,
    })
}

fn split_serialized_views(
    serialized: &[u8],
    base_offset: u64,
    track_offsets_num: i32,
    scale_offsets_num: i32,
    byte_stream_num: i32,
) -> Result<(Vec<i32>, Vec<i32>, Vec<u8>)> {
    if track_offsets_num < 0 || scale_offsets_num < 0 || byte_stream_num < 0 {
        return Err(ParseError::InvalidData {
            offset: base_offset,
            message: format!(
                "negative animation view size: track={track_offsets_num} scale={scale_offsets_num} bytes={byte_stream_num}"
            ),
        });
    }
    let t_count = track_offsets_num as usize;
    let s_count = scale_offsets_num as usize;
    let b_count = byte_stream_num as usize;
    let t_bytes = t_count.checked_mul(4).ok_or(ParseError::InvalidData {
        offset: base_offset,
        message: "animation track offset view overflows".into(),
    })?;
    let s_bytes = s_count.checked_mul(4).ok_or(ParseError::InvalidData {
        offset: base_offset,
        message: "animation scale offset view overflows".into(),
    })?;
    let total = t_bytes
        .checked_add(s_bytes)
        .and_then(|v| v.checked_add(b_count))
        .ok_or(ParseError::InvalidData {
            offset: base_offset,
            message: "animation view total overflows".into(),
        })?;
    if total > serialized.len() {
        return Err(ParseError::InvalidData {
            offset: base_offset,
            message: format!(
                "animation views need {total} bytes but stream has {}",
                serialized.len()
            ),
        });
    }
    let track_offsets = serialized[..t_bytes]
        .as_chunks::<4>()
        .0
        .iter()
        .map(|&c| i32::from_le_bytes(c))
        .collect();
    let scale_offsets = serialized[t_bytes..t_bytes + s_bytes]
        .as_chunks::<4>()
        .0
        .iter()
        .map(|&c| i32::from_le_bytes(c))
        .collect();
    let byte_stream = serialized[t_bytes + s_bytes..t_bytes + s_bytes + b_count].to_vec();
    Ok((track_offsets, scale_offsets, byte_stream))
}

/// Workaround for pre-UE4.23 `AEFPerTrackCompressionCodec::ByteSwapOut` bug
/// (`UnAnim4.cpp:1524-1632`): Epic serialized tracks sequentially in `(trans, rot, scale)`
/// order while storing offsets pointing to `(scale, trans, rot)`.
fn transfer_per_track_data(
    src: &[u8],
    track_offsets: &[i32],
    scale_offsets: &[i32],
    scale_strip_size: i32,
    num_frames: i32,
) -> Result<Vec<u8>> {
    const NUM_COMPONENTS: [usize; 8] = [3, 1, 1, 2, 1, 2, 2, 3];
    let mut dst = vec![0u8; src.len()];
    let mut src_pos = 0usize;
    let num_tracks = track_offsets.len() / 2;
    let strip = scale_strip_size.max(1) as usize;

    let copy_bytes =
        |dst: &mut [u8], dst_pos: &mut usize, src_pos: &mut usize, len: usize| -> Result<()> {
            let s_end = src_pos.checked_add(len).ok_or(ParseError::InvalidData {
                offset: *src_pos as u64,
                message: "TransferPerTrackData source overflow".into(),
            })?;
            let d_end = dst_pos.checked_add(len).ok_or(ParseError::InvalidData {
                offset: *dst_pos as u64,
                message: "TransferPerTrackData dest overflow".into(),
            })?;
            if s_end > src.len() || d_end > dst.len() {
                return Err(ParseError::InvalidData {
                    offset: *src_pos as u64,
                    message: format!(
                        "TransferPerTrackData out of bounds: src={s_end}/{}, dst={d_end}/{}",
                        src.len(),
                        dst.len()
                    ),
                });
            }
            dst[*dst_pos..d_end].copy_from_slice(&src[*src_pos..s_end]);
            *src_pos = s_end;
            *dst_pos = d_end;
            Ok(())
        };

    for track_idx in 0..num_tracks {
        for kind in 0..3 {
            let off = match kind {
                0 => track_offsets[track_idx * 2],
                1 => track_offsets[track_idx * 2 + 1],
                _ => scale_offsets.get(track_idx * strip).copied().unwrap_or(-1),
            };
            if off < 0 {
                continue;
            }
            let mut dst_pos = off as usize;
            if src_pos + 4 > src.len() {
                return Err(ParseError::InvalidData {
                    offset: src_pos as u64,
                    message: "TransferPerTrackData truncated header".into(),
                });
            }
            let packed = u32::from_le_bytes(src[src_pos..src_pos + 4].try_into().unwrap());
            copy_bytes(&mut dst, &mut dst_pos, &mut src_pos, 4)?;

            let key_fmt = Acf::from_u8((packed >> 28) as u8, src_pos as u64)?;
            let comp_mask = ((packed >> 24) & 0xF) as usize;
            let num_keys = (packed & 0xFF_FFFF) as usize;
            let has_time_tracks = (comp_mask & 8) != 0;
            let num_comps = NUM_COMPONENTS[comp_mask & 7];

            if key_fmt == Acf::IntervalFixed32NoW {
                copy_bytes(&mut dst, &mut dst_pos, &mut src_pos, 4 * num_comps * 2)?;
            }
            let key_bytes = match key_fmt {
                Acf::None | Acf::Float96NoW => 4usize
                    .checked_mul(num_comps)
                    .and_then(|v| v.checked_mul(num_keys)),
                Acf::Fixed48NoW => 2usize
                    .checked_mul(num_comps)
                    .and_then(|v| v.checked_mul(num_keys)),
                Acf::IntervalFixed32NoW | Acf::Fixed32NoW | Acf::Float32NoW => {
                    4usize.checked_mul(num_keys)
                }
                Acf::Identity => Some(0),
            }
            .ok_or(ParseError::InvalidData {
                offset: src_pos as u64,
                message: "TransferPerTrackData key byte count overflows".into(),
            })?;
            copy_bytes(&mut dst, &mut dst_pos, &mut src_pos, key_bytes)?;

            if has_time_tracks && num_keys > 1 {
                let aligned = (dst_pos + 3) & !3;
                if aligned > dst_pos {
                    let pad = aligned - dst_pos;
                    copy_bytes(&mut dst, &mut dst_pos, &mut src_pos, pad)?;
                }
                let time_bytes = if num_frames < 256 { 1usize } else { 2usize } * num_keys;
                copy_bytes(&mut dst, &mut dst_pos, &mut src_pos, time_bytes)?;
            }

            let aligned = (dst_pos + 3) & !3;
            if aligned > dst_pos {
                let pad = aligned - dst_pos;
                copy_bytes(&mut dst, &mut dst_pos, &mut src_pos, pad)?;
            }
        }
    }

    Ok(dst)
}

fn build_target_bone_lookup(target: &IrSkeleton) -> HashMap<String, usize> {
    let mut map = HashMap::with_capacity(target.bone_count());
    for (idx, bone) in target.bones.iter().enumerate() {
        map.entry(bone.name.to_ascii_lowercase()).or_insert(idx);
    }
    map
}

pub(super) fn track_bone_index(map: &[i32], track: usize) -> i32 {
    if map.is_empty() {
        track as i32
    } else {
        map.get(track).copied().unwrap_or(-1)
    }
}

fn resolve_target_bone(
    bone_tree_idx: i32,
    source_skeleton: Option<&IrSkeleton>,
    target_lookup: &HashMap<String, usize>,
    target_bone_count: usize,
) -> Option<usize> {
    if bone_tree_idx < 0 {
        return None;
    }
    let idx = bone_tree_idx as usize;
    if let Some(src) = source_skeleton {
        return src
            .bones
            .get(idx)
            .and_then(|bone| target_lookup.get(&bone.name.to_ascii_lowercase()).copied());
    }
    (idx < target_bone_count).then_some(idx)
}

fn decode_compressed_tracks(
    c: &CompressedAnimData,
    num_frames: i32,
    rate: f32,
    source_skeleton: Option<&IrSkeleton>,
    target_lookup: &HashMap<String, usize>,
    target_skeleton: &IrSkeleton,
    seq: &mut IrAnimSequence,
) -> Result<()> {
    let num_tracks = c.track_offsets.len() / c.key_format.offsets_per_track();
    let mut r = BinaryReader::new(&c.byte_stream);
    let target_bone_count = target_skeleton.bone_count();
    let mut seen_bones = vec![false; target_bone_count];

    for track_idx in 0..num_tracks {
        let skel_bone = track_bone_index(&c.track_to_skeleton, track_idx);
        let Some(target_bone) =
            resolve_target_bone(skel_bone, source_skeleton, target_lookup, target_bone_count)
        else {
            continue;
        };
        if seen_bones[target_bone] {
            continue;
        }

        let (trans, trans_frames, rot, rot_frames) =
            if c.key_format == KeyFormat::PerTrackCompression {
                let t_off = c.track_offsets[track_idx * 2];
                let r_off = c.track_offsets[track_idx * 2 + 1];

                let (trans, t_frames) = if t_off >= 0 {
                    r.seek(t_off as u64);
                    read_per_track_vec(&mut r, num_frames, 0.0)?
                } else {
                    (Vec::new(), Vec::new())
                };
                let (rot, r_frames) = if r_off >= 0 {
                    r.seek(r_off as u64);
                    read_per_track_quat(&mut r, num_frames)?
                } else {
                    (Vec::new(), Vec::new())
                };
                (trans, t_frames, rot, r_frames)
            } else {
                let base = track_idx * 4;
                let t_off = c.track_offsets[base];
                let t_keys = c.track_offsets[base + 1];
                let r_off = c.track_offsets[base + 2];
                let r_keys = c.track_offsets[base + 3];
                let has_time = c.key_format == KeyFormat::VariableKeyLerp;

                let (trans, t_frames) = if t_keys > 0 && t_off >= 0 {
                    r.seek(t_off as u64);
                    read_uniform_vec(&mut r, c.trans_format, t_keys, num_frames, has_time, 0.0)?
                } else {
                    (Vec::new(), Vec::new())
                };
                let (rot, r_frames) = if r_keys > 0 && r_off >= 0 {
                    r.seek(r_off as u64);
                    read_uniform_quat(&mut r, c.rot_format, r_keys, num_frames, has_time)?
                } else {
                    (Vec::new(), Vec::new())
                };
                (trans, t_frames, rot, r_frames)
            };

        let strip = c.scale_strip_size.max(1) as usize;
        let offsets = c
            .scale_offsets
            .chunks(strip)
            .nth(track_idx)
            .unwrap_or_default();
        let (scales, scale_frames) = match *offsets {
            [off, ..] if off >= 0 && c.key_format == KeyFormat::PerTrackCompression => {
                r.seek(off as u64);
                read_per_track_vec(&mut r, num_frames, 1.0)?
            }
            [off, keys, ..] if off >= 0 && keys > 0 => {
                r.seek(off as u64);
                read_uniform_vec(
                    &mut r,
                    c.scale_fmt,
                    keys,
                    num_frames,
                    c.key_format == KeyFormat::VariableKeyLerp,
                    1.0,
                )?
            }
            _ => (Vec::new(), Vec::new()),
        };

        if let Some(track) = assemble_bone_track(
            target_bone,
            target_skeleton.bones[target_bone].bind_scale,
            trans,
            trans_frames,
            rot,
            rot_frames,
            scales,
            scale_frames,
            num_frames,
            rate,
        ) {
            seen_bones[target_bone] = true;
            seq.tracks.push(track);
        }
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn decode_raw_tracks(
    raw: &[RawTrack],
    track_to_skeleton: &[i32],
    num_frames: i32,
    rate: f32,
    source_skeleton: Option<&IrSkeleton>,
    target_lookup: &HashMap<String, usize>,
    target_skeleton: &IrSkeleton,
    seq: &mut IrAnimSequence,
) {
    let target_bone_count = target_skeleton.bone_count();
    let mut seen_bones = vec![false; target_bone_count];
    for (track_idx, rt) in raw.iter().enumerate() {
        let skel_bone = track_bone_index(track_to_skeleton, track_idx);
        let Some(target_bone) =
            resolve_target_bone(skel_bone, source_skeleton, target_lookup, target_bone_count)
        else {
            continue;
        };
        if seen_bones[target_bone] {
            continue;
        }
        if let Some(track) = assemble_bone_track(
            target_bone,
            target_skeleton.bones[target_bone].bind_scale,
            rt.pos.clone(),
            Vec::new(),
            rt.rot.clone(),
            Vec::new(),
            rt.scale.clone(),
            Vec::new(),
            num_frames,
            rate,
        ) {
            seen_bones[target_bone] = true;
            seq.tracks.push(track);
        }
    }
}

fn read_uniform_vec(
    r: &mut BinaryReader,
    fmt: Acf,
    keys: i32,
    num_frames: i32,
    has_time: bool,
    identity: f32,
) -> Result<(Vec<[f32; 3]>, Vec<f32>)> {
    let n = count_keys(r, keys)?;
    // Single keys are stored raw, except for implicit unit scale.
    let fmt = if n == 1 && (identity == 0.0 || fmt != Acf::Identity) {
        Acf::None
    } else {
        fmt
    };
    let mins_ranges = if fmt == Acf::IntervalFixed32NoW {
        Some(read_mins_ranges(r)?)
    } else {
        None
    };
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        let v = match fmt {
            Acf::None | Acf::Float96NoW => [r.read_f32()?, r.read_f32()?, r.read_f32()?],
            Acf::Fixed48NoW => {
                const SCALE: f32 = 128.0 / 32767.0;
                [
                    (r.read_u16()? as i32 as f32 - 32767.0) * SCALE,
                    (r.read_u16()? as i32 as f32 - 32767.0) * SCALE,
                    (r.read_u16()? as i32 as f32 - 32767.0) * SCALE,
                ]
            }
            Acf::IntervalFixed32NoW => {
                let (mins, ranges) = mins_ranges.unwrap();
                decode_vec_interval32(r.read_u32()?, mins, ranges)
            }
            Acf::Identity => [identity; 3],
            other => {
                return Err(ParseError::Unsupported(format!(
                    "unsupported vector compression format {other:?}"
                )));
            }
        };
        out.push(v);
    }
    align4(r)?;
    let times = if has_time {
        read_time_array(r, n, num_frames)?
    } else {
        Vec::new()
    };
    Ok((out, times))
}

fn read_uniform_quat(
    r: &mut BinaryReader,
    fmt: Acf,
    keys: i32,
    num_frames: i32,
    has_time: bool,
) -> Result<(Vec<[f32; 4]>, Vec<f32>)> {
    let n = count_keys(r, keys)?;
    let fmt = if n == 1 { Acf::Float96NoW } else { fmt };
    let mins_ranges = if n > 1 && fmt == Acf::IntervalFixed32NoW {
        Some(read_mins_ranges(r)?)
    } else {
        None
    };
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        let q = match fmt {
            Acf::None => [r.read_f32()?, r.read_f32()?, r.read_f32()?, r.read_f32()?],
            Acf::Float96NoW => {
                let (x, y, z) = (r.read_f32()?, r.read_f32()?, r.read_f32()?);
                [x, y, z, restore_w(x, y, z)]
            }
            Acf::Fixed48NoW => decode_quat_fixed48(r.read_u16()?, r.read_u16()?, r.read_u16()?),
            Acf::Fixed32NoW => decode_quat_fixed32(r.read_u32()?),
            Acf::IntervalFixed32NoW => {
                let (mins, ranges) = mins_ranges.unwrap();
                decode_quat_interval32(r.read_u32()?, mins, ranges)
            }
            Acf::Float32NoW => decode_quat_float32(r.read_u32()?),
            Acf::Identity => [0.0, 0.0, 0.0, 1.0],
        };
        out.push(q);
    }
    if has_time {
        align4(r)?;
        let times = read_time_array(r, n, num_frames)?;
        Ok((out, times))
    } else {
        Ok((out, Vec::new()))
    }
}

fn read_per_track_vec(
    r: &mut BinaryReader,
    num_frames: i32,
    identity: f32,
) -> Result<(Vec<[f32; 3]>, Vec<f32>)> {
    let pos = r.position();
    let packed = r.read_u32()?;
    let fmt = Acf::from_u8((packed >> 28) as u8, pos)?;
    let raw_mask = ((packed >> 24) & 0xF) as u8;
    let has_time = (raw_mask & 8) != 0;
    let mask = if raw_mask & 7 == 0 { 7 } else { raw_mask & 7 };
    let num_keys = (packed & 0xFF_FFFF) as usize;
    if num_keys > MAX_KEYS_PER_TRACK {
        return Err(ParseError::InvalidData {
            offset: pos,
            message: format!("implausible per-track vector key count {num_keys}"),
        });
    }

    let (mins, ranges) = if fmt == Acf::IntervalFixed32NoW {
        read_masked_mins_ranges(r, mask)?
    } else {
        ([0.0; 3], [0.0; 3])
    };

    let mut out = Vec::with_capacity(num_keys);
    for _ in 0..num_keys {
        let v = match fmt {
            Acf::None | Acf::Float96NoW => {
                if (mask & 7) != 0 {
                    let x = if mask & 1 != 0 { r.read_f32()? } else { 0.0 };
                    let y = if mask & 2 != 0 { r.read_f32()? } else { 0.0 };
                    let z = if mask & 4 != 0 { r.read_f32()? } else { 0.0 };
                    [x, y, z]
                } else {
                    [r.read_f32()?, r.read_f32()?, r.read_f32()?]
                }
            }
            Acf::IntervalFixed32NoW => decode_vec_interval32(r.read_u32()?, mins, ranges),
            Acf::Fixed48NoW => {
                let x = if mask & 1 != 0 {
                    decode_fixed48_per_track(r.read_u16()?)
                } else {
                    0.0
                };
                let y = if mask & 2 != 0 {
                    decode_fixed48_per_track(r.read_u16()?)
                } else {
                    0.0
                };
                let z = if mask & 4 != 0 {
                    decode_fixed48_per_track(r.read_u16()?)
                } else {
                    0.0
                };
                [x, y, z]
            }
            Acf::Identity => [identity; 3],
            other => {
                return Err(ParseError::Unsupported(format!(
                    "unsupported per-track vector compression {other:?}"
                )));
            }
        };
        out.push(v);
    }
    align4(r)?;
    let times = if has_time {
        read_time_array(r, num_keys, num_frames)?
    } else {
        Vec::new()
    };
    Ok((out, times))
}

fn read_per_track_quat(r: &mut BinaryReader, num_frames: i32) -> Result<(Vec<[f32; 4]>, Vec<f32>)> {
    let pos = r.position();
    let packed = r.read_u32()?;
    let fmt = Acf::from_u8((packed >> 28) as u8, pos)?;
    let raw_mask = ((packed >> 24) & 0xF) as u8;
    let has_time = (raw_mask & 8) != 0;
    let mask = if raw_mask & 7 == 0 { 7 } else { raw_mask & 7 };
    let num_keys = (packed & 0xFF_FFFF) as usize;
    if num_keys > MAX_KEYS_PER_TRACK {
        return Err(ParseError::InvalidData {
            offset: pos,
            message: format!("implausible per-track quat key count {num_keys}"),
        });
    }

    let (mins, ranges) = if fmt == Acf::IntervalFixed32NoW {
        read_masked_mins_ranges(r, mask)?
    } else {
        ([0.0; 3], [0.0; 3])
    };

    let mut out = Vec::with_capacity(num_keys);
    for _ in 0..num_keys {
        let q = match fmt {
            Acf::None | Acf::Float96NoW => {
                let (x, y, z) = (r.read_f32()?, r.read_f32()?, r.read_f32()?);
                [x, y, z, restore_w(x, y, z)]
            }
            Acf::Fixed48NoW => {
                let x = if mask & 1 != 0 { r.read_u16()? } else { 32767 };
                let y = if mask & 2 != 0 { r.read_u16()? } else { 32767 };
                let z = if mask & 4 != 0 { r.read_u16()? } else { 32767 };
                decode_quat_fixed48(x, y, z)
            }
            Acf::Fixed32NoW => decode_quat_fixed32(r.read_u32()?),
            Acf::IntervalFixed32NoW => decode_quat_interval32(r.read_u32()?, mins, ranges),
            Acf::Float32NoW => decode_quat_float32(r.read_u32()?),
            Acf::Identity => [0.0, 0.0, 0.0, 1.0],
        };
        out.push(q);
    }
    align4(r)?;
    let times = if has_time {
        read_time_array(r, num_keys, num_frames)?
    } else {
        Vec::new()
    };
    Ok((out, times))
}

fn count_keys(r: &BinaryReader, keys: i32) -> Result<usize> {
    if keys < 0 || keys as usize > MAX_KEYS_PER_TRACK {
        return Err(ParseError::InvalidData {
            offset: r.position(),
            message: format!("implausible animation key count {keys}"),
        });
    }
    Ok(keys as usize)
}

fn read_mins_ranges(r: &mut BinaryReader) -> Result<([f32; 3], [f32; 3])> {
    let mins = [r.read_f32()?, r.read_f32()?, r.read_f32()?];
    let ranges = [r.read_f32()?, r.read_f32()?, r.read_f32()?];
    Ok((mins, ranges))
}

fn read_masked_mins_ranges(r: &mut BinaryReader, mask: u8) -> Result<([f32; 3], [f32; 3])> {
    let mut mins = [0.0f32; 3];
    let mut ranges = [0.0f32; 3];
    if mask & 1 != 0 {
        mins[0] = r.read_f32()?;
        ranges[0] = r.read_f32()?;
    }
    if mask & 2 != 0 {
        mins[1] = r.read_f32()?;
        ranges[1] = r.read_f32()?;
    }
    if mask & 4 != 0 {
        mins[2] = r.read_f32()?;
        ranges[2] = r.read_f32()?;
    }
    Ok((mins, ranges))
}

fn align4(r: &mut BinaryReader) -> Result<()> {
    let pos = r.position();
    let aligned = (pos + 3) & !3;
    if aligned > pos {
        r.skip((aligned - pos) as usize)?;
    }
    Ok(())
}

fn read_time_array(r: &mut BinaryReader, num_keys: usize, num_frames: i32) -> Result<Vec<f32>> {
    let mut out = Vec::with_capacity(num_keys);
    if num_keys <= 1 {
        return Ok(out);
    }
    for _ in 0..num_keys {
        let offset = r.position();
        let frame = if num_frames < 256 {
            r.read_u8()? as f32
        } else {
            r.read_u16()? as f32
        };
        if num_frames > 1 && frame >= num_frames as f32 {
            return Err(ParseError::InvalidData {
                offset,
                message: format!("animation key frame {frame} outside {num_frames} frames"),
            });
        }
        out.push(frame);
    }
    align4(r)?;
    Ok(out)
}

#[inline]
fn restore_w(x: f32, y: f32, z: f32) -> f32 {
    let w_sq = 1.0 - (x * x + y * y + z * z);
    if w_sq > 0.0 {
        w_sq.sqrt()
    } else {
        0.0
    }
}

#[inline]
fn decode_fixed48_per_track(v: u16) -> f32 {
    // Log2 = 7: Offset = (1 << (15 - 7)) - 1 = 255, InvFactor = 1 / (255 >> 7) = 1.0.
    v as i32 as f32 - 255.0
}

#[inline]
fn decode_quat_fixed48(x: u16, y: u16, z: u16) -> [f32; 4] {
    let fx = (x as i32 - 32767) as f32 / 32767.0;
    let fy = (y as i32 - 32767) as f32 / 32767.0;
    let fz = (z as i32 - 32767) as f32 / 32767.0;
    [fx, fy, fz, restore_w(fx, fy, fz)]
}

#[inline]
/// `FQuatFixed32NoW`: C++ little-endian bitfields `unsigned Z:10, Y:11, X:11`.
fn decode_quat_fixed32(data: u32) -> [f32; 4] {
    let z = (data & 0x3FF) as f32 / 511.0 - 1.0;
    let y = ((data >> 10) & 0x7FF) as f32 / 1023.0 - 1.0;
    let x = ((data >> 21) & 0x7FF) as f32 / 1023.0 - 1.0;
    [x, y, z, restore_w(x, y, z)]
}

#[inline]
/// `FQuatIntervalFixed32NoW`: C++ little-endian bitfields `unsigned Z:10, Y:11, X:11`.
fn decode_quat_interval32(data: u32, mins: [f32; 3], ranges: [f32; 3]) -> [f32; 4] {
    let z = ((data & 0x3FF) as f32 / 511.0 - 1.0) * ranges[2] + mins[2];
    let y = (((data >> 10) & 0x7FF) as f32 / 1023.0 - 1.0) * ranges[1] + mins[1];
    let x = (((data >> 21) & 0x7FF) as f32 / 1023.0 - 1.0) * ranges[0] + mins[0];
    [x, y, z, restore_w(x, y, z)]
}

#[inline]
/// `FVectorIntervalFixed32`: C++ little-endian bitfields `unsigned X:10, Y:11, Z:11`.
fn decode_vec_interval32(data: u32, mins: [f32; 3], ranges: [f32; 3]) -> [f32; 3] {
    let x = ((data & 0x3FF) as f32 / 511.0 - 1.0) * ranges[0] + mins[0];
    let y = (((data >> 10) & 0x7FF) as f32 / 1023.0 - 1.0) * ranges[1] + mins[1];
    let z = (((data >> 21) & 0x7FF) as f32 / 1023.0 - 1.0) * ranges[2] + mins[2];
    [x, y, z]
}

#[inline]
fn decode_quat_float32(data: u32) -> [f32; 4] {
    let x = (data >> 21) as i32;
    let y = ((data >> 10) & 0x7FF) as i32;
    let z = (data & 0x3FF) as i32;
    let fx = f32::from_bits(
        (((((x >> 7) & 7) + 123) << 23) | (((x & 0x7F) | (32 * (x & -1024))) << 16)) as u32,
    );
    let fy = f32::from_bits(
        (((((y >> 7) & 7) + 123) << 23) | (((y & 0x7F) | (32 * (y & -1024))) << 16)) as u32,
    );
    let fz = f32::from_bits(
        (((((z >> 6) & 7) + 123) << 23) | (((z & 0x3F) | (32 * (z & -512))) << 17)) as u32,
    );
    [fx, fy, fz, restore_w(fx, fy, fz)]
}

fn normalize_quat(q: [f32; 4]) -> [f32; 4] {
    let n = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt();
    if n > 0.0 && n.is_finite() {
        q.map(|c| c / n)
    } else {
        [0.0, 0.0, 0.0, 1.0]
    }
}

fn keys_to_seconds(key_count: usize, frames: &[f32], num_frames: i32, rate: f32) -> Vec<f32> {
    let inv_rate = 1.0 / rate.max(0.001);
    if !frames.is_empty() && frames.len() == key_count {
        return frames.iter().map(|&f| f * inv_rate).collect();
    }
    if key_count <= 1 {
        return vec![0.0; key_count];
    }
    let last_frame = (num_frames - 1).max(1) as f32;
    let scale = if num_frames > 1 && key_count != num_frames as usize {
        last_frame / (key_count - 1) as f32
    } else {
        1.0
    };
    (0..key_count)
        .map(|k| k as f32 * scale * inv_rate)
        .collect()
}

fn sample_vec3(times: &[f32], values: &[[f32; 3]], t: f32) -> [f32; 3] {
    if values.len() == 1 || t <= times[0] {
        return values[0];
    }
    let last = values.len() - 1;
    if t >= times[last] {
        return values[last];
    }
    let idx = times.partition_point(|&x| x <= t);
    let i0 = idx.saturating_sub(1);
    let i1 = idx.min(last);
    let span = times[i1] - times[i0];
    if span <= 1e-6 {
        return values[i0];
    }
    let alpha = ((t - times[i0]) / span).clamp(0.0, 1.0);
    let (a, b) = (values[i0], values[i1]);
    [
        a[0] + (b[0] - a[0]) * alpha,
        a[1] + (b[1] - a[1]) * alpha,
        a[2] + (b[2] - a[2]) * alpha,
    ]
}

fn sample_quat(times: &[f32], values: &[[f32; 4]], t: f32) -> [f32; 4] {
    if values.len() == 1 || t <= times[0] {
        return normalize_quat(values[0]);
    }
    let last = values.len() - 1;
    if t >= times[last] {
        return normalize_quat(values[last]);
    }
    let idx = times.partition_point(|&x| x <= t);
    let i0 = idx.saturating_sub(1);
    let i1 = idx.min(last);
    let span = times[i1] - times[i0];
    if span <= 1e-6 {
        return normalize_quat(values[i0]);
    }
    let alpha = ((t - times[i0]) / span).clamp(0.0, 1.0);
    let a = normalize_quat(values[i0]);
    let mut b = normalize_quat(values[i1]);
    let mut dot = a[0] * b[0] + a[1] * b[1] + a[2] * b[2] + a[3] * b[3];
    if dot < 0.0 {
        b = [-b[0], -b[1], -b[2], -b[3]];
        dot = -dot;
    }
    if dot > 0.9995 {
        return normalize_quat([
            a[0] + (b[0] - a[0]) * alpha,
            a[1] + (b[1] - a[1]) * alpha,
            a[2] + (b[2] - a[2]) * alpha,
            a[3] + (b[3] - a[3]) * alpha,
        ]);
    }
    let theta = dot.clamp(-1.0, 1.0).acos();
    let sin_theta = theta.sin();
    let w0 = ((1.0 - alpha) * theta).sin() / sin_theta;
    let w1 = (alpha * theta).sin() / sin_theta;
    normalize_quat([
        a[0] * w0 + b[0] * w1,
        a[1] * w0 + b[1] * w1,
        a[2] * w0 + b[2] * w1,
        a[3] * w0 + b[3] * w1,
    ])
}

/// Merge all keyed channels onto one time grid. UE4/5 keys are already Standard IR.
#[allow(clippy::too_many_arguments)]
pub(crate) fn assemble_bone_track(
    bone: usize,
    bind_scale: [f32; 3],
    translations: Vec<[f32; 3]>,
    trans_frames: Vec<f32>,
    rotations: Vec<[f32; 4]>,
    rot_frames: Vec<f32>,
    scales: Vec<[f32; 3]>,
    scale_frames: Vec<f32>,
    num_frames: i32,
    rate: f32,
) -> Option<IrBoneTrack> {
    let t_secs = keys_to_seconds(translations.len(), &trans_frames, num_frames, rate);
    let r_secs = keys_to_seconds(rotations.len(), &rot_frames, num_frames, rate);
    let s_secs = keys_to_seconds(scales.len(), &scale_frames, num_frames, rate);
    let mut times = Vec::new();
    for grid in [&t_secs, &r_secs, &s_secs] {
        if grid != &times {
            times.extend_from_slice(grid);
        }
    }
    times.sort_by(f32::total_cmp);
    times.dedup_by(|a, b| (*a - *b).abs() <= 1e-5);
    if times.is_empty() {
        return None;
    }

    let sample_vectors = |grid: &[f32], values: Vec<[f32; 3]>| {
        if values.is_empty() || grid == times {
            values
        } else {
            times
                .iter()
                .map(|&t| sample_vec3(grid, &values, t))
                .collect()
        }
    };
    let translations = sample_vectors(&t_secs, translations);
    let rotations: Vec<_> = if rotations.is_empty() || r_secs == times {
        rotations.into_iter().map(normalize_quat).collect()
    } else {
        times
            .iter()
            .map(|&t| normalize_quat(sample_quat(&r_secs, &rotations, t)))
            .collect()
    };
    // An absent IR channel inherits the target bone's bind scale.
    let mut scales = sample_vectors(&s_secs, scales);
    if crate::ir::animation::is_identity_scale(bind_scale)
        && scales
            .iter()
            .copied()
            .all(crate::ir::animation::is_identity_scale)
    {
        scales = Vec::new();
    }
    if translations.is_empty() && rotations.is_empty() && scales.is_empty() {
        return None;
    }
    Some(IrBoneTrack {
        bone,
        times,
        rotations,
        translations,
        scales,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::IrBone;
    use crate::package::{
        EngineGeneration, ImportEntry, NameTableEntry, PackageHeader, PACKAGE_FILE_TAG,
    };

    fn test_skeleton(names: &[&str]) -> IrSkeleton {
        let mut s = IrSkeleton::new();
        for (i, &n) in names.iter().enumerate() {
            s.add_bone(IrBone::new(n, if i == 0 { -1 } else { 0 }));
        }
        s
    }

    fn dummy_anim_pkg(names: &[&str], file_ver: i32) -> Package {
        let entries = names
            .iter()
            .map(|&s| NameTableEntry {
                name: s.into(),
                ..Default::default()
            })
            .collect();
        Package {
            header: PackageHeader {
                tag: PACKAGE_FILE_TAG,
                generation: EngineGeneration::Ue4,
                version: file_ver,
                licensee_version: 0,
                legacy_file_version: -7,
                file_version_ue4: file_ver,
                file_version_ue5: 0,
                total_header_size: 0,
                custom_versions: Vec::new(),
                folder_name: String::new(),
                package_flags: 0,
                name_count: names.len() as i32,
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
            names: entries,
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
                    object_name: "AnimSequence".into(),
                },
            ],
            exports: vec![ExportEntry {
                class: ObjectRef::Import(1),
                super_field: ObjectRef::Null,
                archetype: ObjectRef::Null,
                outer: ObjectRef::Null,
                object_name: "TestAnim".into(),
                flags: 0,
                serial_size: 0,
                serial_offset: 0,
            }],
            reverse_bytes: false,
            source_dir: None,
        }
    }

    fn write_fname(buf: &mut Vec<u8>, idx: i32) {
        buf.extend_from_slice(&idx.to_le_bytes());
        buf.extend_from_slice(&0i32.to_le_bytes());
    }

    fn write_int_prop(buf: &mut Vec<u8>, name_idx: i32, type_idx: i32, val: i32) {
        write_fname(buf, name_idx);
        write_fname(buf, type_idx);
        buf.extend_from_slice(&4i32.to_le_bytes());
        buf.extend_from_slice(&0i32.to_le_bytes());
        buf.push(0); // property guid flag = 0 (UE4.12+)
        buf.extend_from_slice(&val.to_le_bytes());
    }

    fn write_float_prop(buf: &mut Vec<u8>, name_idx: i32, type_idx: i32, val: f32) {
        write_fname(buf, name_idx);
        write_fname(buf, type_idx);
        buf.extend_from_slice(&4i32.to_le_bytes());
        buf.extend_from_slice(&0i32.to_le_bytes());
        buf.push(0);
        buf.extend_from_slice(&val.to_le_bytes());
    }

    fn write_fstring(buf: &mut Vec<u8>, s: &str) {
        if s.is_empty() {
            buf.extend_from_slice(&0i32.to_le_bytes());
            return;
        }
        buf.extend_from_slice(&((s.len() + 1) as i32).to_le_bytes());
        buf.extend_from_slice(s.as_bytes());
        buf.push(0);
    }

    fn write_i32_array(buf: &mut Vec<u8>, items: &[i32]) {
        buf.extend_from_slice(&(items.len() as i32).to_le_bytes());
        for &v in items {
            buf.extend_from_slice(&v.to_le_bytes());
        }
    }

    fn pad4(buf: &mut Vec<u8>) {
        while !buf.len().is_multiple_of(4) {
            buf.push(0);
        }
    }

    fn pack_per_track_info(fmt: Acf, mask: u8, num_keys: u32, has_time: bool) -> u32 {
        let m = mask | if has_time { 8 } else { 0 };
        ((fmt as u32) << 28) | ((m as u32) << 24) | (num_keys & 0xFF_FFFF)
    }

    #[test]
    fn shared_517_retries_when_v2_offsets_do_not_match_the_map() {
        let mut names = ["Unused"; 17];
        names[16] = "None";
        let pkg = dummy_anim_pkg(&names, 517);
        let ctx = Ctx::new(&pkg).unwrap();
        let mut data = vec![0, 1, 1, 6];
        write_i32_array(&mut data, &[0, 1, -1, 0, 12, 1, -1, 0, 24, 1, -1, 0]);
        write_i32_array(&mut data, &[]); // scale offsets
        data.extend(1i32.to_le_bytes());
        write_i32_array(&mut data, &[]); // segments
        write_i32_array(&mut data, &[0, 1, 2]);
        write_fname(&mut data, 16); // also a plausible v2 buffer size
        data.extend(36i32.to_le_bytes());
        data.extend(36i32.to_le_bytes());
        for f in [1.0f32, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 1.0, 0.0] {
            data.extend(f.to_le_bytes());
        }
        data.extend([0; 4]); // bUseRawDataOnly
        let mut r = BinaryReader::new(&data);
        let c = read_compressed(&mut r, &ctx, 3, 1.0, |_| unreachable!()).unwrap();
        assert_eq!(c.track_to_skeleton, [0, 1, 2]);
        assert_eq!(r.remaining(), 4);
        let target = test_skeleton(&["Root", "Arm", "Hand"]);
        let mut seq = IrAnimSequence::new("Test");
        decode_compressed_tracks(&c, 3, 2.0, None, &HashMap::new(), &target, &mut seq).unwrap();
        assert_eq!(seq.tracks.len(), 3);
        assert_eq!(seq.tracks[2].translations, [[0.0, 1.0, 0.0]]);
    }

    #[test]
    fn shared_517_retries_both_v1_curve_layouts() {
        let pkg = dummy_anim_pkg(&["None"], 517);
        let ctx = Ctx::new(&pkg).unwrap();
        for minor in [21, 22] {
            let mut data = vec![0, 1, 1, 6];
            write_i32_array(&mut data, &[0, 1, -1, 0]);
            write_i32_array(&mut data, &[]); // scale offsets
            data.extend(1i32.to_le_bytes()); // strip size
            write_i32_array(&mut data, &[]); // segments
            write_i32_array(&mut data, &[2]); // bone map
            if minor == 21 {
                write_fname(&mut data, 0); // empty RawCurveTracks
            } else {
                write_i32_array(&mut data, &[]); // curve names
            }
            data.extend(12i32.to_le_bytes()); // raw size
            if minor == 22 {
                data.extend(3i32.to_le_bytes()); // compressed frame count
            }
            data.extend(12i32.to_le_bytes());
            data.extend([1.0f32, 2.0, 3.0].into_iter().flat_map(f32::to_le_bytes));
            if minor == 22 {
                data.extend([0; 8]); // empty curve codec and stream
            }
            data.extend([0; 4]); // bUseRawDataOnly
            let mut r = BinaryReader::new(&data);
            let c = read_compressed(&mut r, &ctx, 3, 1.0, |_| unreachable!()).unwrap();
            assert_eq!(c.track_to_skeleton, [2]);
            assert_eq!(c.compressed_num_frames, (minor == 22).then_some(3));
            assert_eq!(r.remaining(), 4);
        }
    }

    #[test]
    fn additive_sequences_require_a_base_pose() {
        let pkg = dummy_anim_pkg(
            &[
                "None",
                "AdditiveAnimType",
                "ByteProperty",
                "AAT_LocalSpaceBase",
                "EAdditiveAnimationType::AAT_RotationOffsetMeshSpace",
            ],
            522,
        );
        let target = test_skeleton(&["Root"]);
        for kind in [3, 4] {
            let mut data = Vec::new();
            write_fname(&mut data, 1);
            write_fname(&mut data, 2);
            data.extend(8i32.to_le_bytes());
            data.extend([0; 13]); // array index, enum name and property GUID flag
            write_fname(&mut data, kind);
            write_fname(&mut data, 0);
            assert!(
                matches!(read_anim_sequence(&pkg, &pkg.exports[0], &data, &target, None),
                Err(ParseError::Unsupported(msg)) if msg.contains("additive"))
            );
        }
    }

    #[test]
    fn short_bone_maps_skip_unmapped_raw_and_compressed_tracks() {
        let target = test_skeleton(&["Root", "Arm", "Hand"]);
        let lookup = build_target_bone_lookup(&target);
        let raw = [1.0, 2.0].map(|x| RawTrack {
            pos: vec![[x, 0.0, 0.0]],
            ..Default::default()
        });
        let mut c =
            read_pre412_compressed(&mut BinaryReader::new(&[0; 4]), &Props::default()).unwrap();
        c.track_offsets = vec![0, 1, -1, 0, 12, 1, -1, 0];
        for track in &raw {
            c.byte_stream
                .extend(track.pos[0].into_iter().flat_map(f32::to_le_bytes));
        }
        for (map, bones) in [(&[2][..], vec![2]), (&[][..], vec![0, 1])] {
            c.track_to_skeleton = map.to_vec();
            let mut compressed = IrAnimSequence::new("Compressed");
            let mut plain = IrAnimSequence::new("Raw");
            decode_compressed_tracks(&c, 1, 1.0, None, &lookup, &target, &mut compressed).unwrap();
            decode_raw_tracks(&raw, map, 1, 1.0, None, &lookup, &target, &mut plain);
            assert_eq!(compressed.tracks, plain.tracks);
            assert_eq!(
                plain.tracks.iter().map(|t| t.bone).collect::<Vec<_>>(),
                bones
            );
        }
    }

    #[test]
    fn decodes_constant_key_lerp_v1_with_skeleton_remap() {
        // Target mesh skeleton has bones ["Root", "Arm", "Barrel"],
        // source USkeleton has ["Root", "Barrel", "Arm"] (swapped order!).
        let target = test_skeleton(&["Root", "Arm", "Barrel"]);
        let source = test_skeleton(&["Root", "Barrel", "Arm"]);

        let pkg = dummy_anim_pkg(
            &[
                "None",
                "SequenceLength",
                "FloatProperty",
                "NumFrames",
                "IntProperty",
            ],
            513, // UE4.17 (reads CompressedRawDataSize)
        );
        let mut data = Vec::new();
        write_float_prop(&mut data, 1, 2, 1.0); // SequenceLength = 1.0s
        write_int_prop(&mut data, 3, 4, 2); // NumFrames = 2
        write_fname(&mut data, 0); // None
        data.extend_from_slice(&0i32.to_le_bytes()); // ObjectGuid absent
        data.extend_from_slice(&[0u8; 16]); // UAnimationAsset::SkeletonGuid
        data.extend_from_slice(&[1u8, 0u8]); // FStripDataFlags: editor stripped
        data.extend_from_slice(&1i32.to_le_bytes()); // bSerializeCompressedData = true

        // Format header: ConstantKeyLerp (0), Trans=Float96NoW (1), Rot=Fixed48NoW (2), Scale=Float96NoW (1)
        data.extend_from_slice(&[0u8, 1u8, 2u8, 1u8]);

        // Build byte stream for 1 track (source bone 2 = "Arm" -> target bone 1)
        let mut stream = Vec::new();
        let trans_off = stream.len() as i32;
        for v in [[1.0f32, 2.0, 3.0], [4.0, 5.0, 6.0]] {
            for f in v {
                stream.extend_from_slice(&f.to_le_bytes());
            }
        }
        pad4(&mut stream);
        let rot_off = stream.len() as i32;
        // Two Fixed48NoW quats: (0,0,0,1) -> 32767, and (0.5, 0, 0, ...) -> 49150
        for &u in &[32767u16, 32767, 32767, 49150, 32767, 32767] {
            stream.extend_from_slice(&u.to_le_bytes());
        }
        pad4(&mut stream);

        let scale_off = stream.len() as i32;
        for f in [1.0f32, 1.0, 1.0, 0.5, 1.0, 2.0] {
            stream.extend_from_slice(&f.to_le_bytes());
        }
        write_i32_array(&mut data, &[trans_off, 2, rot_off, 2]); // TrackOffsets
        write_i32_array(&mut data, &[scale_off, 2]); // ScaleOffsets
        data.extend_from_slice(&2i32.to_le_bytes()); // StripSize
        write_i32_array(&mut data, &[2]); // TrackToSkeletonMap: track 0 -> source bone 2 ("Arm")
        write_fname(&mut data, 0); // CompressedCurveData (empty RawCurveTracks props)
        data.extend_from_slice(&(stream.len() as i32).to_le_bytes()); // CompressedRawDataSize (>= 4.17)
        data.extend_from_slice(&(stream.len() as i32).to_le_bytes());
        data.extend_from_slice(&stream);
        data.extend_from_slice(&0i32.to_le_bytes()); // bUseRawDataOnly = false

        let seq = read_anim_sequence(&pkg, &pkg.exports[0], &data, &target, Some(&source)).unwrap();
        assert_eq!(seq.tracks.len(), 1);
        let tr = &seq.tracks[0];
        assert_eq!(tr.bone, 1); // remapped from source 2 ("Arm") -> target 1 ("Arm")
        assert_eq!(tr.translations, vec![[1.0, 2.0, 3.0], [4.0, 5.0, 6.0]]);
        assert_eq!(tr.scales, [[1.0; 3], [0.5, 1.0, 2.0]]);
        assert!((tr.times[0] - 0.0).abs() < 1e-5);
        assert!((tr.times[1] - 1.0).abs() < 1e-5);
        // Child keys retain their native positive X in Standard IR.
        assert!((tr.rotations[1][0] - 0.5).abs() < 1e-3);
        assert!(tr.rotations[1][3] > 0.8);
    }

    #[test]
    fn decodes_per_track_with_pre423_byte_swap_fix() {
        let target = test_skeleton(&["Root"]);
        let pkg = dummy_anim_pkg(
            &[
                "None",
                "SequenceLength",
                "FloatProperty",
                "NumFrames",
                "IntProperty",
            ],
            510, // UE4.15 (< 4.17 & < 4.23, triggers TransferPerTrackData)
        );
        let mut data = Vec::new();
        write_float_prop(&mut data, 1, 2, 1.0);
        write_int_prop(&mut data, 3, 4, 3);
        write_fname(&mut data, 0);
        data.extend_from_slice(&0i32.to_le_bytes());
        data.extend_from_slice(&[0u8; 16]); // UAnimationAsset::SkeletonGuid
        data.extend_from_slice(&[1u8, 0u8]);
        data.extend_from_slice(&1i32.to_le_bytes());
        data.extend_from_slice(&[2u8, 6u8, 6u8, 6u8]); // PerTrackCompression

        // Construct canonical dst segments first, then emit src bytes in (trans, rot, scale) order
        // while offsets point to (scale, trans, rot) — reproducing Epic's pre-4.23 bug!
        let mut scale_seg = Vec::new();
        scale_seg
            .extend_from_slice(&pack_per_track_info(Acf::Float96NoW, 7, 1, false).to_le_bytes());
        for value in [1.0f32, 2.0, 3.0] {
            scale_seg.extend_from_slice(&value.to_le_bytes());
        }
        pad4(&mut scale_seg);

        let mut trans_seg = Vec::new();
        // Trans: Float96NoW, X component only (mask=1), 2 keys + u8 time keys [0, 2]
        trans_seg
            .extend_from_slice(&pack_per_track_info(Acf::Float96NoW, 1, 2, true).to_le_bytes());
        trans_seg.extend_from_slice(&5.0f32.to_le_bytes());
        trans_seg.extend_from_slice(&15.0f32.to_le_bytes());
        pad4(&mut trans_seg);
        trans_seg.extend_from_slice(&[0u8, 2u8, 0u8, 0u8]); // padded TimeTrack

        let mut rot_seg = Vec::new();
        // Rot: Fixed32NoW, 1 key (or Fixed48NoW mask=4 -> Z component only)
        rot_seg.extend_from_slice(&pack_per_track_info(Acf::Fixed48NoW, 4, 1, false).to_le_bytes());
        rot_seg.extend_from_slice(&49150u16.to_le_bytes()); // z ~ +0.5
        pad4(&mut rot_seg);

        let scale_off = 0i32;
        let trans_off = scale_seg.len() as i32;
        let rot_off = (scale_seg.len() + trans_seg.len()) as i32;

        // Wire stream has Epic's swapped order: (trans, rot, scale)!
        let mut wire_stream = Vec::new();
        wire_stream.extend_from_slice(&trans_seg);
        wire_stream.extend_from_slice(&rot_seg);
        wire_stream.extend_from_slice(&scale_seg);

        write_i32_array(&mut data, &[trans_off, rot_off]);
        write_i32_array(&mut data, &[scale_off]);
        data.extend_from_slice(&1i32.to_le_bytes()); // StripSize = 1
        write_i32_array(&mut data, &[0]); // Bone 0 (Root)
        write_fname(&mut data, 0); // empty RawCurveTracks
        data.extend_from_slice(&(wire_stream.len() as i32).to_le_bytes());
        data.extend_from_slice(&wire_stream);
        data.extend_from_slice(&0i32.to_le_bytes()); // bUseRawDataOnly

        let seq = read_anim_sequence(&pkg, &pkg.exports[0], &data, &target, None).unwrap();
        assert_eq!(seq.tracks.len(), 1);
        let tr = &seq.tracks[0];
        assert_eq!(tr.translations, vec![[5.0, 0.0, 0.0], [15.0, 0.0, 0.0]]);
        assert_eq!(tr.scales, [[1.0, 2.0, 3.0]; 2]);
        assert_eq!(tr.rotations.len(), 2); // constant rotation repeated to match 2 pos times
                                           // Root bone (bone == 0) keeps unconjugated +Z
        assert!((tr.rotations[0][2] - 0.5).abs() < 1e-3);
        assert!((tr.times[0] - 0.0).abs() < 1e-5);
        assert!((tr.times[1] - 1.0).abs() < 1e-5);
    }

    #[test]
    fn decodes_v3_426_view_and_rejects_acl() {
        let target = test_skeleton(&["Root"]);
        let pkg = dummy_anim_pkg(
            &[
                "None",
                "SequenceLength",
                "FloatProperty",
                "NumFrames",
                "IntProperty",
                "Blink",
            ],
            522, // UE4.26
        );

        let mut serialized = Vec::new();
        // TrackOffsets: [trans_off=0, trans_keys=1, rot_off=12, rot_keys=1]
        let mut bytestream = Vec::new();
        for f in [1.0f32, 2.0, 3.0] {
            bytestream.extend_from_slice(&f.to_le_bytes());
        }
        for f in [0.0f32, 0.0, 0.0] {
            bytestream.extend_from_slice(&f.to_le_bytes());
        }
        let track_offsets = [0i32, 1, 12, 1];
        for &v in &track_offsets {
            serialized.extend_from_slice(&v.to_le_bytes());
        }
        serialized.extend_from_slice(&bytestream);

        let make_v3 = |codec: &str| {
            let mut data = Vec::new();
            write_float_prop(&mut data, 1, 2, 1.0);
            write_int_prop(&mut data, 3, 4, 1);
            write_fname(&mut data, 0);
            data.extend_from_slice(&0i32.to_le_bytes());
            data.extend_from_slice(&[0u8; 16]); // UAnimationAsset::SkeletonGuid
            data.extend_from_slice(&[1u8, 0u8]);
            data.extend_from_slice(&1i32.to_le_bytes()); // bSerializeCompressedData
            data.extend_from_slice(&24i32.to_le_bytes()); // CompressedRawDataSize
            write_i32_array(&mut data, &[0]); // TrackToSkeletonMap
            data.extend_from_slice(&1i32.to_le_bytes()); // CurveNames
            write_fname(&mut data, 5); // Blink
            data.extend_from_slice(&(serialized.len() as i32).to_le_bytes());
            data.extend_from_slice(&0i32.to_le_bytes()); // bUseBulkDataForLoad = false
            data.extend_from_slice(&serialized);
            write_fstring(&mut data, codec);
            write_fstring(&mut data, "AnimCurveCompressionCodec_UniformIndexable");
            data.extend_from_slice(&12i32.to_le_bytes()); // CompressedCurveByteStream
            data.extend_from_slice(&1i32.to_le_bytes());
            data.extend_from_slice(&30f32.to_le_bytes());
            data.extend_from_slice(&0.75f32.to_le_bytes());
            data.extend_from_slice(&1i32.to_le_bytes()); // CompressedNumFrames
            data.extend_from_slice(&[0u8, 1u8, 1u8, 6u8]);
            data.extend_from_slice(&(bytestream.len() as i32).to_le_bytes());
            data.extend_from_slice(&(track_offsets.len() as i32).to_le_bytes());
            data.extend_from_slice(&0i32.to_le_bytes());
            data.extend_from_slice(&0i32.to_le_bytes());
            data.extend_from_slice(&0i32.to_le_bytes());
            data
        };

        let ok_data = make_v3("UE4DefaultBoneCodec");
        let seq = read_anim_sequence(&pkg, &pkg.exports[0], &ok_data, &target, None).unwrap();
        assert_eq!(seq.curves.len(), 1);
        assert_eq!(seq.curves[0].name, "Blink");
        assert_eq!(seq.curves[0].keys[0].value, 0.75);
        assert_eq!(seq.tracks.len(), 1);
        assert_eq!(seq.tracks[0].translations, vec![[1.0, 2.0, 3.0]]);

        let acl_data = make_v3("ACLAnimCompress");
        let err = read_anim_sequence(&pkg, &pkg.exports[0], &acl_data, &target, None).unwrap_err();
        assert!(matches!(err, ParseError::Unsupported(_)));
    }

    #[test]
    fn merges_scale_times_and_omits_identity_scales() {
        let assemble = |end, bind| {
            assemble_bone_track(
                0,
                bind,
                vec![[0.0; 3], [6.0; 3]],
                vec![0.0, 3.0],
                vec![[0.0, 0.0, 0.0, 1.0]; 2],
                vec![0.0, 1.0],
                vec![[1.0; 3], end],
                vec![0.0, 2.0],
                4,
                1.0,
            )
            .unwrap()
        };
        let track = assemble([3.0; 3], [1.0; 3]);
        assert_eq!(track.times, [0.0, 1.0, 2.0, 3.0]);
        assert_eq!(track.translations[2], [4.0; 3]);
        assert_eq!(track.scales, [[1.0; 3], [2.0; 3], [3.0; 3], [3.0; 3]]);
        assert!(assemble([1.0; 3], [1.0; 3]).scales.is_empty());
        assert_eq!(assemble([1.0; 3], [2.0; 3]).scales, [[1.0; 3]; 4]);
    }

    #[test]
    fn merges_variable_time_grids_without_panicking_on_truncation() {
        let target = test_skeleton(&["Root", "Bone"]);
        let tr = assemble_bone_track(
            1,
            [1.0; 3],
            vec![[0.0, 0.0, 0.0], [10.0, 0.0, 0.0]],
            vec![0.0, 2.0],
            vec![[0.0, 0.0, 0.0, 1.0], [0.0, 0.0, 0.70710677, 0.70710677]],
            vec![0.0, 1.0],
            Vec::new(),
            Vec::new(),
            3,
            3.0,
        )
        .unwrap();
        assert_eq!(tr.times.len(), 3);
        assert_eq!(tr.translations.len(), 3);
        assert_eq!(tr.rotations.len(), 3);
        // At t = 1/3 (frame 1), midpoint between frame 0 (0) and frame 2 (10) is 5.0
        assert!((tr.translations[1][0] - 5.0).abs() < 1e-4);

        // Truncated streams must return Err, never panic.
        let pkg = dummy_anim_pkg(&["None"], 513);
        let sample = [0u8; 40];
        for len in 0..sample.len() {
            let _ = read_anim_sequence(&pkg, &pkg.exports[0], &sample[..len], &target, None);
        }
    }

    #[test]
    fn rejects_variable_keys_past_the_last_frame() {
        for (frames, times) in [(4, [0, 7, 0, 0]), (256, [0, 0, 0, 1])] {
            assert!(matches!(
                read_time_array(&mut BinaryReader::new(&times), 2, frames),
                Err(ParseError::InvalidData { .. })
            ));
        }
    }

    #[test]
    fn decodes_v2_variable_key_lerp_interval_and_fixed32_codecs() {
        let target = test_skeleton(&["Root", "Spine"]);
        let pkg = dummy_anim_pkg(
            &[
                "None",
                "SequenceLength",
                "FloatProperty",
                "NumFrames",
                "IntProperty",
            ],
            517, // UE4.23 (v2 SerializeCompressedData2)
        );

        let mut bytestream = Vec::new();
        // Trans: 2 keys of ACF_IntervalFixed32NoW + u8 time tracks [0, 3]
        let t_off = bytestream.len() as i32;
        for f in [10.0f32, 20.0, 30.0, 2.0, 4.0, 6.0] {
            bytestream.extend_from_slice(&f.to_le_bytes()); // mins + ranges
        }
        // key 0: midpoints (x=511, y=1023, z=1023) -> mins
        let k0 = 511u32 | (1023u32 << 10) | (1023u32 << 21);
        // key 1: (x=1022 -> +1, y=1023 -> 0, z=1023 -> 0) -> (mins.x + ranges.x, mins.y, mins.z)
        let k1 = 1022u32 | (1023u32 << 10) | (1023u32 << 21);
        bytestream.extend_from_slice(&k0.to_le_bytes());
        bytestream.extend_from_slice(&k1.to_le_bytes());
        pad4(&mut bytestream);
        bytestream.extend_from_slice(&[0u8, 3u8, 0u8, 0u8]); // u8 frame times

        // Rot: 2 keys of ACF_Fixed32NoW (Z:10, Y:11, X:11) + u8 time tracks [0, 3]
        let r_off = bytestream.len() as i32;
        let q_id = 511u32 | (1023u32 << 10) | (1023u32 << 21); // (0,0,0,1)
        let q_x = 511u32 | (1023u32 << 10) | (1535u32 << 21); // X ~ +0.5
        bytestream.extend_from_slice(&q_id.to_le_bytes());
        bytestream.extend_from_slice(&q_x.to_le_bytes());
        pad4(&mut bytestream);
        bytestream.extend_from_slice(&[0u8, 3u8, 0u8, 0u8]);

        let track_offsets = [t_off, 2, r_off, 2];
        let mut serialized = Vec::new();
        for &v in &track_offsets {
            serialized.extend_from_slice(&v.to_le_bytes());
        }
        serialized.extend_from_slice(&bytestream);

        let mut data = Vec::new();
        write_float_prop(&mut data, 1, 2, 1.0);
        write_int_prop(&mut data, 3, 4, 4);
        write_fname(&mut data, 0);
        data.extend_from_slice(&0i32.to_le_bytes()); // ObjectGuid
        data.extend_from_slice(&[0u8; 16]); // UAnimationAsset::SkeletonGuid
        data.extend_from_slice(&[1u8, 0u8]); // FStripDataFlags
        data.extend_from_slice(&1i32.to_le_bytes()); // bSerializeCompressedData
        let compressed_start = data.len() as u64;
        data.extend_from_slice(&64i32.to_le_bytes()); // CompressedRawDataSize
        write_i32_array(&mut data, &[1]); // TrackToSkeletonMap -> bone 1 ("Spine")
        data.extend_from_slice(&0i32.to_le_bytes()); // CurveNames
        data.extend_from_slice(&[1u8, 3u8, 4u8, 6u8]); // VariableKeyLerp, IntervalFixed32, Fixed32, Identity
        data.extend_from_slice(&4i32.to_le_bytes()); // CompressedNumFrames
        data.extend_from_slice(&(track_offsets.len() as i32).to_le_bytes());
        data.extend_from_slice(&0i32.to_le_bytes());
        data.extend_from_slice(&0i32.to_le_bytes());
        data.extend_from_slice(&(bytestream.len() as i32).to_le_bytes());
        data.extend_from_slice(&(serialized.len() as i32).to_le_bytes());
        data.extend_from_slice(&0i32.to_le_bytes()); // bUseBulkDataForLoad
        data.extend_from_slice(&serialized);
        write_fstring(&mut data, "");
        data.extend_from_slice(&0i32.to_le_bytes());
        data.extend_from_slice(&0i32.to_le_bytes()); // bUseRawDataOnly

        let seq = read_anim_sequence(&pkg, &pkg.exports[0], &data, &target, None).unwrap();
        assert_eq!(seq.tracks.len(), 1);
        let tr = &seq.tracks[0];
        assert_eq!(tr.bone, 1);
        assert!((tr.translations[0][0] - 10.0).abs() < 1e-3);
        assert!((tr.translations[1][0] - 12.0).abs() < 1e-3);
        // Bone 1 (child) retains X ~ +0.5.
        assert!((tr.rotations[1][0] - 0.5).abs() < 5e-3);
        let mut pkg = pkg;
        pkg.header.file_version_ue4 = 518; // 4.24 still uses v2
        let retry = read_anim_sequence(&pkg, &pkg.exports[0], &data, &target, None).unwrap();
        assert_eq!(retry.tracks, seq.tracks);
        pkg.header.unversioned = true;
        let mut ctx = Ctx::new(&pkg).unwrap();
        ctx.ver = ue(4, 25); // a forced release must never retry v2
        let mut r = BinaryReader::new(&data);
        r.seek(compressed_start);
        assert!(read_compressed(&mut r, &ctx, 4, 1.0, |_| unreachable!()).is_err());
        // Also exercise decode_quat_float32 on non-zero bits
        let qf = decode_quat_float32(q_id);
        assert!(qf[3].is_finite());
    }

    #[test]
    fn decodes_raw_uncooked_tracks_and_fixed48_translation() {
        let target = test_skeleton(&["Root"]);
        let pkg = dummy_anim_pkg(
            &[
                "None",
                "SequenceLength",
                "FloatProperty",
                "NumFrames",
                "IntProperty",
            ],
            513, // UE4.17
        );

        let mut data = Vec::new();
        write_float_prop(&mut data, 1, 2, 1.0);
        write_int_prop(&mut data, 3, 4, 2);
        write_fname(&mut data, 0);
        data.extend_from_slice(&0i32.to_le_bytes()); // ObjectGuid
        data.extend_from_slice(&[0u8; 16]); // SkeletonGuid
        data.extend_from_slice(&[0u8, 0u8]); // FStripDataFlags: editor data PRESENT

        // RawAnimationData: 1 track (BulkSerialize PosKeys, RotKeys, ScaleKeys)
        data.extend_from_slice(&1i32.to_le_bytes());
        data.extend_from_slice(&12i32.to_le_bytes()); // PosKeys elem size
        data.extend_from_slice(&2i32.to_le_bytes()); // PosKeys count
        for f in [0.0f32, 0.0, 0.0, 10.0, 20.0, 30.0] {
            data.extend_from_slice(&f.to_le_bytes());
        }
        data.extend_from_slice(&16i32.to_le_bytes()); // RotKeys elem size
        data.extend_from_slice(&1i32.to_le_bytes()); // RotKeys count
        for f in [0.0f32, 0.0, 0.0, 1.0] {
            data.extend_from_slice(&f.to_le_bytes());
        }
        data.extend_from_slice(&12i32.to_le_bytes()); // ScaleKeys elem size
        data.extend_from_slice(&2i32.to_le_bytes()); // ScaleKeys count
        for f in [1.0f32, 1.0, 1.0, 2.0, 0.5, 3.0] {
            data.extend_from_slice(&f.to_le_bytes());
        }
        data.extend_from_slice(&0i32.to_le_bytes()); // SourceRawAnimationData (0 tracks)
        data.extend_from_slice(&0i32.to_le_bytes()); // bSerializeCompressedData = false

        let seq = read_anim_sequence(&pkg, &pkg.exports[0], &data, &target, None).unwrap();
        assert_eq!(seq.tracks.len(), 1);
        assert_eq!(
            seq.tracks[0].translations,
            vec![[0.0, 0.0, 0.0], [10.0, 20.0, 30.0]]
        );
        assert!((seq.tracks[0].times[1] - 1.0).abs() < 1e-5);

        assert_eq!(seq.tracks[0].scales, vec![[1.0; 3], [2.0, 0.5, 3.0]]);

        // Verify both UEViewer-documented Fixed48NoW translation paths:
        // uniform FVectorFixed48 ((v-32767)*128/32767) and per-track DecodeFixed48_PerTrackComponent<7> (v-255).
        assert!((decode_fixed48_per_track(265) - 10.0).abs() < 1e-5);
        let mut br = BinaryReader::new(&[
            0xff, 0x7f, 0xff, 0x7f, 0xff, 0x7f, // key 0 = (0, 0, 0)
            0xff, 0x8f, 0xff, 0x7f, 0xff, 0x7f, // key 1 = (+4096 * 128/32767, 0, 0)
        ]);
        let (vecs, _) = read_uniform_vec(&mut br, Acf::Fixed48NoW, 2, 2, false, 0.0).unwrap();
        assert_eq!(vecs.len(), 2);
        assert!(vecs[0][0].abs() < 1e-5);
        assert!((vecs[1][0] - (4096.0 * 128.0 / 32767.0)).abs() < 1e-3);

        // Zero element size with huge count must return InvalidData, never attempt OOM allocation.
        let mut zero_elem = BinaryReader::new(&[0, 0, 0, 0, 0xff, 0xff, 0xff, 0x3f]);
        assert!(matches!(
            read_bulk_vec3(&mut zero_elem),
            Err(ParseError::InvalidData { .. })
        ));
    }

    fn build_minimal_acl_qvvf_clip(
        num_samples: u32,
        has_database: bool,
        has_stripped: bool,
        sample_indices: u32,
        samples: &[(f32, [f32; 3])],
    ) -> Vec<u8> {
        // 1 track, animated rot (QUATF_FULL) + animated trans (VEC_FULL), pose_bits = 7*32
        let pose_bits = 7 * 32u32;
        let misc = ((ROT_FMT_QUATF_FULL_VAL) << 4)
            | ((has_database as u32) << 8)
            | ((has_stripped as u32) << 10);
        const ROT_FMT_QUATF_FULL_VAL: u32 = 0;

        let mut anim_bytes = Vec::new();
        for &(qz, t) in samples {
            let qw = (1.0 - qz * qz).max(0.0).sqrt();
            for f in [0.0f32, 0.0, qz, qw, t[0], t[1], t[2]] {
                anim_bytes.extend_from_slice(&f.to_be_bytes());
            }
        }

        let is_stripped = has_database || has_stripped;
        let hdr_stride = if is_stripped { 20usize } else { 16 };
        let mut body = Vec::new();
        let db_hdr_rel = if has_database {
            let rel = 52 + body.len();
            body.extend_from_slice(&0u32.to_le_bytes()); // clip_header_offset = 0
            rel as u32
        } else {
            0u32
        };
        let seg_hdrs_rel = (52 + body.len()) as u32;
        let seg_hdr_pos = body.len();
        body.resize(seg_hdr_pos + hdr_stride, 0);
        let sub_types_rel = (52 + body.len()) as u32;
        // rot_type[0] = ANIMATED (2) at MSB 2 bits -> 0x8000_0000; same for trans_type[0]
        body.extend_from_slice(&0x8000_0000u32.to_le_bytes());
        body.extend_from_slice(&0x8000_0000u32.to_le_bytes());
        let const_rel = (52 + body.len()) as u32;
        let clip_rel = (52 + body.len()) as u32;
        let seg_data_rel = (52 + body.len()) as u32;
        body[seg_hdr_pos..seg_hdr_pos + 4].copy_from_slice(&pose_bits.to_le_bytes());
        body[seg_hdr_pos + 12..seg_hdr_pos + 16].copy_from_slice(&seg_data_rel.to_le_bytes());
        if is_stripped {
            body[seg_hdr_pos + 16..seg_hdr_pos + 20].copy_from_slice(&sample_indices.to_le_bytes());
        }
        body.extend_from_slice(&anim_bytes);

        let mut payload = Vec::new();
        payload.extend_from_slice(&0xAC11_AC11u32.to_le_bytes());
        payload.extend_from_slice(&10u16.to_le_bytes());
        payload.push(0);
        payload.push(12); // qvvf
        payload.extend_from_slice(&1u32.to_le_bytes()); // num_tracks
        payload.extend_from_slice(&num_samples.to_le_bytes());
        payload.extend_from_slice(&30.0f32.to_le_bytes());
        payload.extend_from_slice(&misc.to_le_bytes());
        for v in [
            1u32,
            0,
            1,
            1,
            0,
            0,
            0,
            0,
            db_hdr_rel,
            seg_hdrs_rel,
            sub_types_rel,
            const_rel,
            clip_rel,
        ] {
            payload.extend_from_slice(&v.to_le_bytes());
        }
        payload.extend_from_slice(&body);

        let mut hash = 2166136261u32;
        for &b in &payload {
            hash ^= b as u32;
            hash = hash.wrapping_mul(16777619);
        }
        let mut out = Vec::with_capacity(8 + payload.len());
        out.extend_from_slice(&((8 + payload.len()) as u32).to_le_bytes());
        out.extend_from_slice(&hash.to_le_bytes());
        out.extend_from_slice(&payload);
        out
    }

    fn write_ue54_scalar_prop(buf: &mut Vec<u8>, name_idx: i32, type_idx: i32, payload: &[u8]) {
        write_fname(buf, name_idx);
        write_fname(buf, type_idx);
        buf.extend_from_slice(&0i32.to_le_bytes()); // 0 inner type nodes
        buf.extend_from_slice(&(payload.len() as i32).to_le_bytes());
        buf.push(0); // flags = 0
        buf.extend_from_slice(payload);
    }

    fn write_ue54_array_prop(
        buf: &mut Vec<u8>,
        name_idx: i32,
        array_type_idx: i32,
        inner_type_idx: i32,
        payload: &[u8],
    ) {
        write_fname(buf, name_idx);
        write_fname(buf, array_type_idx);
        buf.extend_from_slice(&1i32.to_le_bytes()); // 1 inner type node
        write_fname(buf, inner_type_idx);
        buf.extend_from_slice(&0i32.to_le_bytes()); // 0 inner nodes under element
        buf.extend_from_slice(&(payload.len() as i32).to_le_bytes());
        buf.push(0); // flags = 0
        buf.extend_from_slice(payload);
    }

    fn raw_only_acl_data(positions: &[[f32; 3]]) -> (Package, Vec<u8>) {
        let mut pkg = dummy_anim_pkg(
            &[
                "None",
                "TrackToSkeletonMapTable",
                "ArrayProperty",
                "StructProperty",
                "BoneTreeIndex",
                "IntProperty",
            ],
            522,
        );
        pkg.header.file_version_ue5 = 1012;
        let mut map = 1i32.to_le_bytes().to_vec();
        write_ue54_scalar_prop(&mut map, 4, 5, &1i32.to_le_bytes());
        write_fname(&mut map, 0);
        let mut data = vec![0]; // serialization control
        write_ue54_array_prop(&mut data, 1, 2, 3, &map);
        write_fname(&mut data, 0);
        data.extend([0; 22]); // object GUID flag, skeleton GUID and strip flags
        data.extend(1i32.to_le_bytes()); // one raw track
        data.extend(12i32.to_le_bytes());
        data.extend((positions.len() as i32).to_le_bytes());
        for pos in positions {
            data.extend(pos.iter().copied().flat_map(f32::to_le_bytes));
        }
        for n in [16i32, 0, 12, 0] {
            data.extend(n.to_le_bytes()); // no rotations or scales
        }
        data.extend([0; 4]); // no source tracks
        data.extend(1i32.to_le_bytes()); // serialize compressed
        data.extend(12i32.to_le_bytes());
        write_i32_array(&mut data, &[0]); // compressed map points at the wrong bone
        data.extend([0; 4]); // curve names
        data.extend(4i32.to_le_bytes());
        data.extend([0; 8]); // inline, invalid ACL bytes
        write_fstring(&mut data, "ACL");
        data.extend([0; 8]); // empty curve codec and stream
        data.extend(9i32.to_le_bytes());
        data.extend(1i32.to_le_bytes()); // bUseRawDataOnly
        (pkg, data)
    }

    #[test]
    fn raw_only_ignores_acl_and_uses_raw_bone_map() {
        let (pkg, data) = raw_only_acl_data(&[[0.0; 3]]);
        let target = test_skeleton(&["Root", "Arm"]);
        let seq = read_anim_sequence(&pkg, &pkg.exports[0], &data, &target, None).unwrap();
        assert_eq!(seq.num_frames, 1);
        assert_eq!(seq.tracks[0].bone, 1);
    }

    #[test]
    fn raw_only_infers_frames_from_the_longest_channel() {
        let (pkg, data) = raw_only_acl_data(&[[0.0; 3], [1.0; 3], [2.0; 3]]);
        let target = test_skeleton(&["Root", "Arm"]);
        let seq = read_anim_sequence(&pkg, &pkg.exports[0], &data, &target, None).unwrap();
        assert_eq!(seq.num_frames, 3);
        assert_eq!(seq.rate, 2.0);
        assert_eq!(seq.tracks[0].times, [0.0, 0.5, 1.0]);
    }

    #[test]
    fn decodes_v3_acl_stripped_keyframes_and_ue54_serialization_control() {
        let target = test_skeleton(&["Root"]);
        let mut pkg = dummy_anim_pkg(
            &[
                "None",
                "SequenceLength",
                "FloatProperty",
                "NumFrames",
                "IntProperty",
            ],
            522,
        );
        pkg.header.file_version_ue5 = 1012; // UE5.4+
        pkg.header.version = 1012;

        // 3 frames: frames 0 & 2 stored (0xA000_0000), frame 1 stripped.
        let acl_clip = build_minimal_acl_qvvf_clip(
            3,
            false,
            true,
            0xA000_0000,
            &[(0.0, [0.0, 0.0, 0.0]), (0.0, [10.0, 20.0, 30.0])],
        );

        let mut data = Vec::new();
        data.push(0x02); // EClassSerializationControlExtension with Operation byte
        data.push(0x00); // EOverriddenPropertyOperation
        write_ue54_scalar_prop(&mut data, 1, 2, &1.0f32.to_le_bytes());
        write_ue54_scalar_prop(&mut data, 3, 4, &3i32.to_le_bytes());
        write_fname(&mut data, 0); // None
        data.extend_from_slice(&0i32.to_le_bytes()); // ObjectGuid
        data.extend_from_slice(&[0u8; 16]); // SkeletonGuid
        data.extend_from_slice(&[1u8, 0u8]); // FStripDataFlags
        data.extend_from_slice(&1i32.to_le_bytes()); // bSerializeCompressedData
        data.extend_from_slice(&32i32.to_le_bytes()); // CompressedRawDataSize
        write_i32_array(&mut data, &[0]); // TrackToSkeletonMap
        data.extend_from_slice(&0i32.to_le_bytes()); // CurveNames
        data.extend_from_slice(&(acl_clip.len() as i32).to_le_bytes());
        data.extend_from_slice(&0i32.to_le_bytes()); // bUseBulkDataForLoad
        data.extend_from_slice(&acl_clip);
        write_fstring(&mut data, "AnimBoneCompressionCodec_ACL");
        write_fstring(&mut data, "");
        data.extend_from_slice(&0i32.to_le_bytes()); // CompressedCurveByteStream
        data.extend_from_slice(&3i32.to_le_bytes()); // CompressedNumFrames
        data.extend_from_slice(&0i32.to_le_bytes()); // bUseRawDataOnly

        let seq = read_anim_sequence(&pkg, &pkg.exports[0], &data, &target, None).unwrap();
        assert_eq!(seq.tracks.len(), 1);
        assert_eq!(seq.tracks[0].translations.len(), 3);
        assert!((seq.tracks[0].translations[1][0] - 5.0).abs() < 1e-4);
        assert!((seq.tracks[0].translations[1][1] - 10.0).abs() < 1e-4);
        assert!((seq.tracks[0].translations[1][2] - 15.0).abs() < 1e-4);
    }

    #[test]
    fn decodes_v3_acl_database_cooked_0byte_ue55_via_safety_fallback() {
        let target = test_skeleton(&["Root"]);
        // Build a 3-frame clip split into tier 0 (frames 0 & 2) and medium tier 1 (frame 1 = [99, 0, 0]).
        let clip = build_minimal_acl_qvvf_clip(
            3,
            true,
            false,
            0xA000_0000,
            &[(0.0, [0.0, 0.0, 0.0]), (0.0, [10.0, 0.0, 0.0])],
        );
        let clip_hash = u32::from_le_bytes(clip[4..8].try_into().unwrap());
        let seq_name_hash = 0xDEAD_BEEFu32;

        // Build inline medium tier bulk chunk containing frame 1 = [99, 0, 0]
        let mut t1_sample = Vec::new();
        for f in [0.0f32, 0.0, 0.0, 1.0, 99.0, 0.0, 0.0] {
            t1_sample.extend_from_slice(&f.to_be_bytes());
        }
        let mut m_bulk = Vec::new();
        m_bulk.extend_from_slice(&0u32.to_le_bytes()); // chunk idx
        m_bulk.extend_from_slice(&0u32.to_le_bytes()); // size placeholder
        m_bulk.extend_from_slice(&1u32.to_le_bytes()); // num_segments
        let samples_off = (12 + 20) as u32;
        m_bulk.extend_from_slice(&clip_hash.to_le_bytes());
        m_bulk.extend_from_slice(&0x4000_0000u32.to_le_bytes()); // frame 1
        m_bulk.extend_from_slice(&samples_off.to_le_bytes());
        m_bulk.extend_from_slice(&0u32.to_le_bytes()); // clip_header_offset
        m_bulk.extend_from_slice(&8u32.to_le_bytes()); // segment_header_offset
        m_bulk.extend_from_slice(&t1_sample);
        m_bulk.extend_from_slice(&[0u8; 15]);
        let chunk_sz = m_bulk.len() as u32;
        m_bulk[4..8].copy_from_slice(&chunk_sz.to_le_bytes());

        // Build compressed_database (inline = false, bulk in CookedBulkData)
        let mut db_body = vec![0u8; 56];
        db_body.extend_from_slice(&chunk_sz.to_le_bytes()); // chunk desc size
        db_body.extend_from_slice(&0u32.to_le_bytes()); // chunk desc offset
        let clip_meta_off = db_body.len() as u32;
        db_body.extend_from_slice(&clip_hash.to_le_bytes());
        db_body.extend_from_slice(&0u32.to_le_bytes());
        db_body[0..4].copy_from_slice(&0xAC11_DB01u32.to_le_bytes());
        db_body[4..6].copy_from_slice(&10u16.to_le_bytes());
        db_body[6..8].copy_from_slice(&0u16.to_le_bytes()); // external bulk
        db_body[8..12].copy_from_slice(&1u32.to_le_bytes()); // 1 medium chunk
        db_body[16..20].copy_from_slice(&4096u32.to_le_bytes());
        db_body[20..24].copy_from_slice(&1u32.to_le_bytes()); // 1 clip
        db_body[24..28].copy_from_slice(&1u32.to_le_bytes()); // 1 segment
        db_body[28..32].copy_from_slice(&clip_meta_off.to_le_bytes());
        db_body[32..36].copy_from_slice(&(m_bulk.len() as u32).to_le_bytes());
        db_body[40..44].copy_from_slice(&u32::MAX.to_le_bytes());
        db_body[44..48].copy_from_slice(&u32::MAX.to_le_bytes());

        let mut split_db = Vec::new();
        split_db.extend_from_slice(&((8 + db_body.len()) as u32).to_le_bytes());
        split_db.extend_from_slice(&0u32.to_le_bytes());
        split_db.extend_from_slice(&db_body);

        // CookedCompressedBytes = [split_db (16B-aligned)][clip]
        let mut cooked_bytes = split_db;
        while cooked_bytes.len() % 16 != 0 {
            cooked_bytes.push(0);
        }
        let clip_off = cooked_bytes.len() as u64;
        cooked_bytes.extend_from_slice(&clip);
        let mapping = ((seq_name_hash as u64) << 32) | clip_off;

        // Build Database package (single export UAnimationCompressionLibraryDatabase) with .ubulk
        let mut db_pkg = dummy_anim_pkg(
            &[
                "None",
                "CookedCompressedBytes",
                "ArrayProperty",
                "ByteProperty",
                "CookedAnimSequenceMappings",
                "UInt64Property",
            ],
            522,
        );
        db_pkg.header.file_version_ue5 = 1013; // UE5.5
        db_pkg.header.version = 1013;
        db_pkg.header.package_flags = 0x8000_0000; // PKG_FILTER_EDITOR_ONLY
        db_pkg.exports[0].object_name = "TestAclDb".into();
        let mut db_data = Vec::new();
        db_data.push(0x00); // EClassSerializationControlExtension
        let mut ccb_payload = Vec::new();
        ccb_payload.extend_from_slice(&(cooked_bytes.len() as i32).to_le_bytes());
        ccb_payload.extend_from_slice(&cooked_bytes);
        write_ue54_array_prop(&mut db_data, 1, 2, 3, &ccb_payload);
        let mut map_payload = Vec::new();
        map_payload.extend_from_slice(&1i32.to_le_bytes());
        map_payload.extend_from_slice(&mapping.to_le_bytes());
        write_ue54_array_prop(&mut db_data, 4, 2, 5, &map_payload);
        write_fname(&mut db_data, 0); // None
        db_data.extend_from_slice(&0i32.to_le_bytes()); // ObjectGuid
        db_data.extend_from_slice(&1i32.to_le_bytes()); // bCooked = 1
                                                        // FByteBulkData with IN_SEPARATE_FILE (1<<8) in .ubulk
        db_data.extend_from_slice(&(1u32 << 8).to_le_bytes());
        db_data.extend_from_slice(&(m_bulk.len() as i32).to_le_bytes());
        db_data.extend_from_slice(&(m_bulk.len() as u32).to_le_bytes());
        db_data.extend_from_slice(&0i64.to_le_bytes());

        // Build AnimSequence package with embedded BoneCompressionSettings -> Codec_ACL -> SafetyFallbackCodec -> Codec_ACLDatabase -> Import(TestAclDb)
        let mut pkg = dummy_anim_pkg(
            &[
                "None",
                "SequenceLength",
                "FloatProperty",
                "NumFrames",
                "IntProperty",
                "BoneCompressionSettings",
                "ObjectProperty",
                "Codecs",
                "ArrayProperty",
                "SafetyFallbackCodec",
                "DatabaseAsset",
            ],
            522,
        );
        pkg.header.file_version_ue5 = 1013; // UE5.5
        pkg.header.version = 1013;
        pkg.header.package_flags = 0x8000_0000;
        // Imports: 0=/Script/Engine, 1=AnimSequence, 2=/Game/Anims/TestAclDb, 3=TestAclDb
        pkg.imports.push(ImportEntry {
            class_package: "CoreUObject".into(),
            class_name: "Package".into(),
            outer: ObjectRef::Null,
            object_name: "/Game/Anims/TestAclDb".into(),
        });
        pkg.imports.push(ImportEntry {
            class_package: "/Script/ACLPlugin".into(),
            class_name: "AnimationCompressionLibraryDatabase".into(),
            outer: ObjectRef::Import(2),
            object_name: "TestAclDb".into(),
        });
        // Exports: 0=TestAnim, 1=Settings, 2=CodecAcl, 3=CodecAclDb
        let mut anim_data = Vec::new();
        // Export 0: TestAnim
        anim_data.push(0x00);
        write_ue54_scalar_prop(&mut anim_data, 1, 2, &1.0f32.to_le_bytes());
        write_ue54_scalar_prop(&mut anim_data, 3, 4, &3i32.to_le_bytes());
        write_ue54_scalar_prop(&mut anim_data, 5, 6, &2i32.to_le_bytes()); // Export(1) -> 1-based = 2
        write_fname(&mut anim_data, 0);
        anim_data.extend_from_slice(&0i32.to_le_bytes());
        anim_data.extend_from_slice(&[0u8; 16]);
        anim_data.extend_from_slice(&[1u8, 0u8]); // strip flags
        anim_data.extend_from_slice(&1i32.to_le_bytes()); // bSerializeCompressedData
        anim_data.extend_from_slice(&32i32.to_le_bytes());
        write_i32_array(&mut anim_data, &[0]);
        anim_data.extend_from_slice(&0i32.to_le_bytes()); // curves
        anim_data.extend_from_slice(&0i32.to_le_bytes()); // COOKED 0-byte serializedByteStream!
        anim_data.extend_from_slice(&0i32.to_le_bytes()); // bUseBulkDataForLoad
        write_fstring(&mut anim_data, "AnimBoneCompressionCodec_ACLDatabase");
        write_fstring(&mut anim_data, "");
        anim_data.extend_from_slice(&0i32.to_le_bytes()); // curve bytes
        anim_data.extend_from_slice(&3i32.to_le_bytes()); // CompressedNumFrames
        anim_data.extend_from_slice(&0i32.to_le_bytes()); // UE5.5 bCompressionFailed = false
        anim_data.extend_from_slice(&seq_name_hash.to_le_bytes()); // SequenceNameHash
        anim_data.extend_from_slice(&0i32.to_le_bytes()); // bUseRawDataOnly
        pkg.exports[0].serial_offset = 0;
        pkg.exports[0].serial_size = anim_data.len() as i64;

        // Export 1: BoneCompressionSettings (Codecs = [Export(2) -> 3])
        let s_off = anim_data.len() as i64;
        anim_data.push(0x00);
        let mut codecs_arr = Vec::new();
        codecs_arr.extend_from_slice(&1i32.to_le_bytes());
        codecs_arr.extend_from_slice(&3i32.to_le_bytes()); // 1-based Export(2)
        write_ue54_array_prop(&mut anim_data, 7, 8, 6, &codecs_arr);
        write_fname(&mut anim_data, 0);
        pkg.exports.push(ExportEntry {
            class: ObjectRef::Null,
            super_field: ObjectRef::Null,
            archetype: ObjectRef::Null,
            outer: ObjectRef::Null,
            object_name: "AclSettings".into(),
            flags: 0,
            serial_size: anim_data.len() as i64 - s_off,
            serial_offset: s_off,
        });

        // Export 2: Codec_ACL (SafetyFallbackCodec = Export(3) -> 4)
        let c1_off = anim_data.len() as i64;
        anim_data.push(0x00);
        write_ue54_scalar_prop(&mut anim_data, 9, 6, &4i32.to_le_bytes());
        write_fname(&mut anim_data, 0);
        pkg.exports.push(ExportEntry {
            class: ObjectRef::Null,
            super_field: ObjectRef::Null,
            archetype: ObjectRef::Null,
            outer: ObjectRef::Null,
            object_name: "CodecAcl".into(),
            flags: 0,
            serial_size: anim_data.len() as i64 - c1_off,
            serial_offset: c1_off,
        });

        // Export 3: Codec_ACLDatabase (DatabaseAsset = Import(3) -> -4)
        let c2_off = anim_data.len() as i64;
        anim_data.push(0x00);
        write_ue54_scalar_prop(&mut anim_data, 10, 6, &(-4i32).to_le_bytes());
        write_fname(&mut anim_data, 0);
        pkg.exports.push(ExportEntry {
            class: ObjectRef::Null,
            super_field: ObjectRef::Null,
            archetype: ObjectRef::Null,
            outer: ObjectRef::Null,
            object_name: "CodecAclDb".into(),
            flags: 0,
            serial_size: anim_data.len() as i64 - c2_off,
            serial_offset: c2_off,
        });

        // Without DB fails with Unsupported
        assert!(matches!(
            read_anim_sequence(&pkg, &pkg.exports[0], &anim_data, &target, None),
            Err(ParseError::Unsupported(_))
        ));

        // With DB resolves SafetyFallbackCodec -> TestAclDb + .ubulk and decodes frame 1 = [99,0,0]!
        let seq =
            read_anim_sequence_with_db(&pkg, &pkg.exports[0], &anim_data, &target, None, |path| {
                assert_eq!(path, "/Game/Anims/TestAclDb");
                Ok(LoadedPackage {
                    path: path.to_string(),
                    package: db_pkg.clone(),
                    data: db_data.clone(),
                    bulk: Some(m_bulk.clone()),
                    optional: None,
                    legacy_offset_delta: 0,
                    zen: false,
                    slot_materials: Vec::new(),
                })
            })
            .unwrap();
        assert_eq!(seq.tracks.len(), 1);
        assert_eq!(seq.tracks[0].translations.len(), 3);
        assert_eq!(seq.tracks[0].translations[0], [0.0, 0.0, 0.0]);
        assert_eq!(seq.tracks[0].translations[1], [99.0, 0.0, 0.0]);
        assert_eq!(seq.tracks[0].translations[2], [10.0, 0.0, 0.0]);
    }

    #[test]
    fn uncooked_ue5_data_model_anim_returns_unsupported() {
        let mut pkg = dummy_anim_pkg(&["None", "DataModelInterface", "ObjectProperty"], 522);
        pkg.header.file_version_ue5 = 1017;
        pkg.header.version = 1017;
        let mut anim_data = Vec::new();
        anim_data.push(0x00); // UE5.4+ class serialization control byte
        write_ue54_scalar_prop(&mut anim_data, 1, 2, &1i32.to_le_bytes());
        write_fname(&mut anim_data, 0); // None terminator
        anim_data.extend_from_slice(&0i32.to_le_bytes()); // bHasGuid = false
        anim_data.extend_from_slice(&[0u8; 16]); // SkeletonGuid
        anim_data.extend_from_slice(&[1u8, 0u8]); // FStripDataFlags (editor stripped=1, no raw)
        pkg.exports[0].object_name = "UncookedDataModelAnim".into();
        pkg.exports[0].serial_size = anim_data.len() as i64;
        pkg.exports[0].serial_offset = 0;
        let target = test_skeleton(&["root"]);
        let err = read_anim_sequence(&pkg, &pkg.exports[0], &anim_data, &target, None).unwrap_err();
        assert!(
            matches!(err, ParseError::Unsupported(ref msg) if msg.contains("AnimationSequencerDataModel")),
            "expected Unsupported DataModel diagnostic, got {err:?}"
        );
    }

    #[test]
    fn unstripped_ue5_data_model_anim_returns_unsupported() {
        let mut pkg = dummy_anim_pkg(&["None", "DataModel", "ObjectProperty"], 522);
        pkg.header.file_version_ue5 = 1017;
        pkg.header.version = 1017;
        let mut anim_data = Vec::new();
        anim_data.push(0x00); // UE5.4+ class serialization control byte
        write_ue54_scalar_prop(&mut anim_data, 1, 2, &1i32.to_le_bytes());
        write_fname(&mut anim_data, 0); // None terminator
        anim_data.extend_from_slice(&0i32.to_le_bytes()); // bHasGuid = false
        anim_data.extend_from_slice(&[0u8; 16]); // SkeletonGuid
        anim_data.extend_from_slice(&[0u8, 0u8]); // FStripDataFlags (unstripped editor data)
        anim_data.extend_from_slice(&0i32.to_le_bytes()); // RawAnimationData count = 0
        anim_data.extend_from_slice(&0i32.to_le_bytes()); // SourceRawAnimationData count = 0
        pkg.exports[0].object_name = "EditorDataModelAnim".into();
        pkg.exports[0].serial_size = anim_data.len() as i64;
        pkg.exports[0].serial_offset = 0;
        let target = test_skeleton(&["root"]);
        let err = read_anim_sequence(&pkg, &pkg.exports[0], &anim_data, &target, None).unwrap_err();
        assert!(
            matches!(err, ParseError::Unsupported(ref msg) if msg.contains("AnimationSequencerDataModel")),
            "expected Unsupported DataModel diagnostic, got {err:?}"
        );
    }

    // Early UE5 packages use file version 522 with no UE5 object version.
    #[test]
    fn early_ue5_data_model_anim_without_ue5_version_returns_unsupported() {
        let pkg = dummy_anim_pkg(&["None", "DataModel", "ObjectProperty"], 522);
        let mut anim_data = Vec::new();
        write_int_prop(&mut anim_data, 1, 2, 1); // DataModel object reference
        write_fname(&mut anim_data, 0); // None terminator
        anim_data.extend_from_slice(&0i32.to_le_bytes()); // bHasGuid = false
        anim_data.extend_from_slice(&[0u8; 16]); // SkeletonGuid
        anim_data.extend_from_slice(&[1u8, 0u8]); // FStripDataFlags (editor stripped=1, no raw)

        // A split package joins header and exports into one buffer, so the
        // export does not start at offset zero.
        let mut data = vec![0u8; 64];
        data.extend_from_slice(&anim_data);
        let mut export = pkg.exports[0].clone();
        export.serial_offset = 64;
        export.serial_size = anim_data.len() as i64;
        let target = test_skeleton(&["root"]);
        let err = read_anim_sequence(&pkg, &export, &data, &target, None).unwrap_err();
        assert!(
            matches!(err, ParseError::Unsupported(ref msg) if msg.contains("AnimationSequencerDataModel")),
            "expected Unsupported DataModel diagnostic, got {err:?}"
        );

        // The same bytes from a file that lost its tail are still truncated.
        export.serial_size += 4;
        let err = read_anim_sequence(&pkg, &export, &data, &target, None).unwrap_err();
        assert!(
            matches!(err, ParseError::UnexpectedEof { .. }),
            "expected UnexpectedEof on a cut-off export, got {err:?}"
        );
    }

    #[test]
    fn truncated_ue5_data_model_tail_returns_unexpected_eof() {
        let mut pkg = dummy_anim_pkg(&["None", "DataModelInterface", "ObjectProperty"], 522);
        pkg.header.file_version_ue5 = 1017;
        pkg.header.version = 1017;
        let mut anim_data = Vec::new();
        anim_data.push(0x00); // UE5.4+ class serialization control byte
        write_ue54_scalar_prop(&mut anim_data, 1, 2, &1i32.to_le_bytes());
        write_fname(&mut anim_data, 0); // None terminator
        anim_data.extend_from_slice(&0i32.to_le_bytes()); // bHasGuid = false
        anim_data.extend_from_slice(&[0u8; 16]); // SkeletonGuid
        anim_data.extend_from_slice(&[1u8, 0u8]); // FStripDataFlags (editor stripped=1, no raw)
        anim_data.extend_from_slice(&[0u8, 0u8]); // truncated 2-byte bSerializeCompressedData tail
        pkg.exports[0].object_name = "TruncatedTailAnim".into();
        pkg.exports[0].serial_size = anim_data.len() as i64;
        pkg.exports[0].serial_offset = 0;
        let target = test_skeleton(&["root"]);
        let err = read_anim_sequence(&pkg, &pkg.exports[0], &anim_data, &target, None).unwrap_err();
        assert!(
            matches!(err, ParseError::UnexpectedEof { .. }),
            "expected UnexpectedEof on truncated tail, got {err:?}"
        );
    }
}

#[cfg(test)]
mod find_anim_tests {
    use super::find_anim_packages;

    #[test]
    fn finds_utf16_skeleton_paths() {
        use std::time::{SystemTime, UNIX_EPOCH};
        let id = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("unrealizer-wide-{}-{id}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let path = "/Game/勇者/Rig";
        for (file, name) in [
            ("Walk.uasset", path),
            ("Other.uasset", "/Game/勇者/Rig_Old"),
            ("Different.uasset", "/Game/\u{72c7}者/Rig"), // differs from 勇 by 0x2000
        ] {
            let mut bytes = b"AnimSequence\0".to_vec();
            let wide: Vec<_> = name.encode_utf16().chain([0]).collect();
            bytes.extend((-(wide.len() as i32)).to_le_bytes());
            bytes.extend(wide.into_iter().flat_map(u16::to_le_bytes));
            std::fs::write(dir.join(file), bytes).unwrap();
        }
        let hits = find_anim_packages(&dir, "/game/勇者/rig");
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(hits, [dir.join("Walk.uasset")]);
    }

    #[test]
    fn finds_only_animations_of_the_skeleton() {
        let dir =
            std::env::temp_dir().join(format!("unrealizer-anim-probe-{}", std::process::id()));
        let sub = dir.join("Content/Anims");
        std::fs::create_dir_all(&sub).unwrap();
        let file = |name: &str, names: &[&str]| {
            let mut bytes = vec![0u8; 64];
            for n in names {
                bytes.extend_from_slice(n.as_bytes());
                bytes.extend_from_slice(&[0, 1, 2, 3, 4]);
            }
            std::fs::write(sub.join(name), bytes).unwrap();
        };
        file("Walk.uasset", &["AnimSequence", "/Game/Hero/Hero_Skeleton"]);
        file(
            "Other.uasset",
            &["AnimSequence", "/Game/Hero/Hero_Skeleton_Old"],
        );
        file("Mesh.uasset", &["SkeletalMesh", "/Game/Hero/Hero_Skeleton"]);
        file("Walk.txt", &["AnimSequence", "/Game/Hero/Hero_Skeleton"]);
        let hits = find_anim_packages(&dir.join("Content"), "/game/hero/hero_skeleton");
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(hits, [sub.join("Walk.uasset")]);
    }
}
