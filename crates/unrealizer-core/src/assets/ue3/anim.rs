// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! UE3 `UAnimSet` + `UAnimSequence` deserialization and ACF decompression
//! (UEViewer `UnAnim3.cpp`, fixed-point math from `UnMeshTypes.h`).
//!
//! Both objects serialize their fields through the script property system.
//! `UAnimSequence` then appends its raw key data (`RawAnimData`) and the
//! compressed byte stream natively for package version >= 577.
//!
//! Supported formats:
//! - Raw (`ACF_None`) keyframes.
//! - Translation codecs: `ACF_None`, `ACF_Float96NoW`, `ACF_Fixed48NoW`,
//!   `ACF_IntervalFixed32NoW`, `ACF_Identity`.
//! - Rotation codecs: `ACF_None`, `ACF_Float96NoW`, `ACF_Fixed48NoW`,
//!   `ACF_IntervalFixed32NoW`, `ACF_Fixed32NoW`, `ACF_Float32NoW`,
//!   `ACF_Identity`.
//! - Key formats: `AKF_ConstantKeyLerp`, `AKF_VariableKeyLerp`.
//!
//! `AKF_PerTrackCompression` and licensee-specific codecs (Batman, Borderlands,
//! Mass Effect, ...) return `Unsupported`.

use std::collections::HashSet;

use crate::assets::common::{export_class_name, export_reader, PkgReader};
use crate::assets::ue45::anim::assemble_bone_track;
use crate::error::{ParseError, Result};
use crate::ir::{IrAnimSequence, IrBoneTrack, IrSkeleton};
use crate::package::{ExportEntry, Package};

use super::props;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Acf {
    None,
    Float96NoW,
    Fixed48NoW,
    IntervalFixed32NoW,
    Fixed32NoW,
    Float32NoW,
    Identity,
}

#[derive(Clone, Copy, PartialEq)]
enum Akf {
    ConstantKeyLerp,
    VariableKeyLerp,
}

fn acf_from(s: &str) -> Result<Acf> {
    match s {
        "ACF_None" | "0" => Ok(Acf::None),
        "ACF_Float96NoW" | "1" => Ok(Acf::Float96NoW),
        "ACF_Fixed48NoW" | "2" => Ok(Acf::Fixed48NoW),
        "ACF_IntervalFixed32NoW" | "3" => Ok(Acf::IntervalFixed32NoW),
        "ACF_Fixed32NoW" | "4" => Ok(Acf::Fixed32NoW),
        "ACF_Float32NoW" | "5" => Ok(Acf::Float32NoW),
        "ACF_Identity" | "6" => Ok(Acf::Identity),
        other => Err(ParseError::Unsupported(format!(
            "UE3 animation compression format {other} is not implemented yet"
        ))),
    }
}

fn akf_from(s: &str) -> Result<Akf> {
    match s {
        "AKF_ConstantKeyLerp" | "0" => Ok(Akf::ConstantKeyLerp),
        "AKF_VariableKeyLerp" | "1" => Ok(Akf::VariableKeyLerp),
        "AKF_PerTrackCompression" | "2" => Err(ParseError::Unsupported(
            "UE3 per-track animation compression is not implemented yet".to_string(),
        )),
        other => Err(ParseError::Unsupported(format!(
            "UE3 animation key format {other} is not implemented yet"
        ))),
    }
}

/// Raw `FRawAnimSequenceTrack` (native serialization for version >= 577).
struct RawTrack {
    pos: Vec<[f32; 3]>,
    rot: Vec<[f32; 4]>,
    /// Key frame indices; empty when the sequence is frame-based.
    times: Vec<f32>,
}

/// Read just an `AnimSet`'s `TrackBoneNames`.
pub(super) fn track_bone_names(
    pkg: &Package,
    animset_export: &ExportEntry,
    data: &[u8],
) -> Result<Vec<String>> {
    let mut r = export_reader(pkg, animset_export, data)?;
    props::skip_net_index(&mut r)?;
    while let Some(tag) = props::read_tag(&mut r, pkg)? {
        if tag.name.eq_ignore_ascii_case("TrackBoneNames") {
            return props::read_fname_array(&mut r, pkg, &tag);
        }
        props::skip_value(&mut r, &tag)?;
    }
    Ok(Vec::new())
}

/// Translation retargeting rules from a `UAnimSet` (UEViewer `UnAnim3.cpp`).
struct AnimSetTransPolicy {
    /// UE3 `UAnimSet` defaults `bAnimRotationOnly = true`.
    rotation_only: bool,
    use_translation: HashSet<String>,
    force_mesh_translation: HashSet<String>,
}

impl AnimSetTransPolicy {
    fn uses_mesh_bind(&self, bone_idx: usize, bone_name: &str) -> bool {
        let low = bone_name.to_ascii_lowercase();
        if self.force_mesh_translation.contains(&low) {
            return true;
        }
        if bone_idx == 0 {
            return false;
        }
        self.rotation_only && !self.use_translation.contains(&low)
    }
}

fn apply_trans_policy(
    seq: &mut IrAnimSequence,
    skeleton: &IrSkeleton,
    policy: &AnimSetTransPolicy,
) {
    for track in &mut seq.tracks {
        let Some(bone) = skeleton.bones.get(track.bone) else {
            continue;
        };
        if !policy.uses_mesh_bind(track.bone, &bone.name) {
            continue;
        }
        track.translations.fill(bone.bind_translation);
    }
}

/// Parse every `UAnimSequence` referenced by a `UAnimSet` export, mapped onto
/// the given skeleton by bone name.
pub(super) fn parse_animations(
    pkg: &Package,
    animset_export: &ExportEntry,
    data: &[u8],
    skeleton: &IrSkeleton,
) -> Result<Vec<IrAnimSequence>> {
    let mut r = export_reader(pkg, animset_export, data)?;
    props::skip_net_index(&mut r)?;

    let mut track_bone_names = Vec::new();
    let mut sequences = Vec::new();
    let mut policy = AnimSetTransPolicy {
        rotation_only: true,
        use_translation: HashSet::new(),
        force_mesh_translation: HashSet::new(),
    };
    while let Some(tag) = props::read_tag(&mut r, pkg)? {
        if tag.name.eq_ignore_ascii_case("TrackBoneNames") {
            track_bone_names = props::read_fname_array(&mut r, pkg, &tag)?;
        } else if tag.name.eq_ignore_ascii_case("Sequences") {
            sequences = props::read_obj_array(&mut r, &tag)?;
        } else if tag.name.eq_ignore_ascii_case("bAnimRotationOnly") {
            policy.rotation_only = props::read_bool_value(&tag)?;
        } else if tag.name.eq_ignore_ascii_case("UseTranslationBoneNames") {
            for b in props::read_fname_array(&mut r, pkg, &tag)? {
                policy.use_translation.insert(b.to_ascii_lowercase());
            }
        } else if tag
            .name
            .eq_ignore_ascii_case("ForceMeshTranslationBoneNames")
        {
            for b in props::read_fname_array(&mut r, pkg, &tag)? {
                policy.force_mesh_translation.insert(b.to_ascii_lowercase());
            }
        } else if tag.name.eq_ignore_ascii_case("PreviewSkelMeshName") {
            let _ = props::read_fname_value(&mut r, pkg, &tag)?;
        } else {
            props::skip_value(&mut r, &tag)?;
        }
    }

    let mut out = Vec::new();
    for seq_ref in sequences {
        if seq_ref <= 0 {
            continue;
        }
        let index = (seq_ref - 1) as usize;
        let Some(seq_export) = pkg.exports.get(index) else {
            continue;
        };
        if !export_class_name(pkg, seq_export).eq_ignore_ascii_case("AnimSequence") {
            continue;
        }
        match parse_sequence(pkg, seq_export, data, &track_bone_names, skeleton) {
            Ok(mut seq) => {
                apply_trans_policy(&mut seq, skeleton, &policy);
                out.push(seq);
            }
            Err(err) => tracing::warn!("Skipping UE3 sequence {}: {err}", seq_export.object_name),
        }
    }
    Ok(out)
}

fn parse_sequence(
    pkg: &Package,
    export: &ExportEntry,
    data: &[u8],
    track_bone_names: &[String],
    skeleton: &IrSkeleton,
) -> Result<IrAnimSequence> {
    let mut r = export_reader(pkg, export, data)?;
    props::skip_net_index(&mut r)?;
    let mut name = String::new();
    let mut sequence_length = 0.0f32;
    let mut num_frames = 0i32;
    let mut rate_scale = 1.0f32;
    let mut trans_format = Acf::None;
    let mut rot_format = Acf::None;
    let mut key_format = Akf::ConstantKeyLerp;
    let mut track_offsets = Vec::new();

    while let Some(tag) = props::read_tag(&mut r, pkg)? {
        if tag.name.eq_ignore_ascii_case("SequenceName") {
            name = props::read_fname_value(&mut r, pkg, &tag)?;
        } else if tag.name.eq_ignore_ascii_case("SequenceLength") {
            sequence_length = props::read_f32_value(&mut r, &tag)?;
        } else if tag.name.eq_ignore_ascii_case("NumFrames") {
            num_frames = props::read_i32_value(&mut r, &tag)?;
        } else if tag.name.eq_ignore_ascii_case("RateScale") {
            rate_scale = props::read_f32_value(&mut r, &tag)?;
        } else if tag
            .name
            .eq_ignore_ascii_case("TranslationCompressionFormat")
        {
            trans_format = acf_from(&props::read_enum_value(&mut r, pkg, &tag)?)?;
        } else if tag.name.eq_ignore_ascii_case("RotationCompressionFormat") {
            rot_format = acf_from(&props::read_enum_value(&mut r, pkg, &tag)?)?;
        } else if tag.name.eq_ignore_ascii_case("KeyEncodingFormat") {
            key_format = akf_from(&props::read_enum_value(&mut r, pkg, &tag)?)?;
        } else if tag.name.eq_ignore_ascii_case("CompressedTrackOffsets") {
            track_offsets = props::read_i32_array(&mut r, &tag)?;
        } else {
            props::skip_value(&mut r, &tag)?;
        }
    }

    if num_frames < 0 {
        return Err(ParseError::InvalidData {
            offset: r.pos(),
            message: format!("negative UE3 NumFrames ({num_frames})"),
        });
    }

    // Native tail: RawAnimData (TArray<FRawAnimSequenceTrack>, ArVer >= 577;
    // older packages keep it as a script property, skipped above) then the
    // compressed byte stream.
    // Early UE3 (v180..=194) has only `TLazyArray<FRawAnimSequenceTrack>`,
    // with KeyTimes in seconds.
    let early = pkg.header.is_early_ue3_proto();
    let mut raw_tracks = if early {
        let _seek_pos = r.read_i32()?;
        read_raw_tracks(&mut r)?
    } else if pkg.header.version >= 577 {
        read_raw_tracks(&mut r)?
    } else if track_offsets.is_empty() {
        return Err(ParseError::Unsupported(
            "UE3 animation without compressed tracks before version 577".into(),
        ));
    } else {
        Vec::new()
    };
    let byte_stream = if early {
        Vec::new()
    } else {
        props::read_u8_array(&mut r)?
    };

    // Playback rate in frames per second.
    let sample_rate = num_frames as f32 / sequence_length.max(0.001);
    let rate = sample_rate * rate_scale;
    if early {
        // Seconds -> frames, the unit `build_raw_tracks` expects.
        for t in raw_tracks.iter_mut().flat_map(|t| t.times.iter_mut()) {
            *t *= sample_rate;
        }
    }
    let mut seq = IrAnimSequence::new(name);
    seq.rate = rate;
    seq.num_frames = num_frames;

    if track_offsets.is_empty() {
        build_raw_tracks(&mut seq, &raw_tracks, track_bone_names, skeleton, rate);
    } else {
        build_compressed_tracks(
            &mut seq,
            pkg,
            &byte_stream,
            &track_offsets,
            track_bone_names,
            skeleton,
            trans_format,
            rot_format,
            key_format,
            num_frames,
            rate,
        )?;
    }

    Ok(seq)
}

// ---------------------------------------------------------------------------
// Raw keyframes
// ---------------------------------------------------------------------------

fn read_raw_tracks(r: &mut PkgReader<'_>) -> Result<Vec<RawTrack>> {
    let count = r.read_i32()?;
    let count = checked_count(count)?;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        let pos_count = checked_count(r.read_i32()?)?;
        let mut pos = Vec::with_capacity(pos_count);
        for _ in 0..pos_count {
            let v = r.read_fvector()?;
            pos.push([v.x, v.y, v.z]);
        }
        let rot_count = checked_count(r.read_i32()?)?;
        let mut rot = Vec::with_capacity(rot_count);
        for _ in 0..rot_count {
            let q = r.read_fquat()?;
            rot.push([q.x, q.y, q.z, q.w]);
        }
        let mut times = Vec::new();
        if r.version < 604 {
            let t_count = checked_count(r.read_i32()?)?;
            for _ in 0..t_count {
                times.push(r.read_f32()?);
            }
        }
        out.push(RawTrack { pos, rot, times });
    }
    Ok(out)
}

// Unlike UE3 bind poses, AnimSequence stores child keys conjugated.
fn standard_rotation(q: [f32; 4], is_child: bool) -> [f32; 4] {
    if is_child {
        [-q[0], -q[1], -q[2], q[3]]
    } else {
        q
    }
}

// A shorter raw channel spans the same interval as the longer channel.
fn expand_raw_keys<T: Copy>(
    keys: &[T],
    times: &[f32],
    interpolate: impl Fn(T, T, f32) -> T,
) -> Vec<T> {
    if keys.is_empty() || keys.len() == times.len() {
        return keys.to_vec();
    }
    if keys.len() == 1 {
        return vec![keys[0]; times.len()];
    }
    let last = keys.len() - 1;
    let span = times[times.len() - 1] - times[0];
    times
        .iter()
        .enumerate()
        .map(|(i, &time)| {
            let t = if span > 0.0 {
                ((time - times[0]) / span).clamp(0.0, 1.0)
            } else {
                i as f32 / (times.len() - 1) as f32
            };
            let pos = t * last as f32;
            let lo = (pos as usize).min(last - 1);
            interpolate(keys[lo], keys[lo + 1], pos - lo as f32)
        })
        .collect()
}

fn build_raw_tracks(
    seq: &mut IrAnimSequence,
    raw: &[RawTrack],
    track_bone_names: &[String],
    skeleton: &IrSkeleton,
    rate: f32,
) {
    for (j, bone_name) in track_bone_names.iter().enumerate() {
        let Some(track) = raw.get(j) else { continue };
        let Some(bone) = skeleton.bone_index(bone_name) else {
            continue;
        };
        let key_count = track.pos.len().max(track.rot.len());
        if key_count == 0 {
            continue;
        }
        let mut times = Vec::with_capacity(key_count);
        for k in 0..key_count {
            let frame = if !track.times.is_empty() {
                track.times[k.min(track.times.len() - 1)]
            } else {
                k as f32
            };
            times.push(frame / rate.max(0.001));
        }
        let translations = expand_raw_keys(&track.pos, &times, |a, b, t| {
            std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t)
        });
        let mut rotations = expand_raw_keys(&track.rot, &times, |a, b, t| {
            glam::Quat::from_array(a)
                .slerp(glam::Quat::from_array(b), t)
                .to_array()
        });
        for q in &mut rotations {
            *q = standard_rotation(*q, bone > 0);
        }
        seq.tracks.push(IrBoneTrack {
            bone,
            times,
            rotations,
            translations,
            scales: Vec::new(),
        });
    }
}

// ---------------------------------------------------------------------------
// Compressed keyframes
// ---------------------------------------------------------------------------

const MAX_ANIM_KEYS: i32 = 250_000;

fn trans_key_bytes(fmt: Acf) -> usize {
    match fmt {
        Acf::None | Acf::Float96NoW => 12,
        Acf::Fixed48NoW => 6,
        Acf::IntervalFixed32NoW => 4,
        _ => 0,
    }
}

fn rot_key_bytes(fmt: Acf) -> usize {
    match fmt {
        Acf::None => 16,
        Acf::Float96NoW => 12,
        Acf::Fixed48NoW => 6,
        Acf::Fixed32NoW | Acf::IntervalFixed32NoW | Acf::Float32NoW => 4,
        _ => 0,
    }
}

fn check_key_count(
    r: &PkgReader<'_>,
    keys: i32,
    num_frames: i32,
    key_bytes: usize,
    is_identity: bool,
) -> Result<()> {
    if !(0..=MAX_ANIM_KEYS).contains(&keys) {
        return Err(ParseError::InvalidData {
            offset: r.pos(),
            message: format!("implausible UE3 animation key count {keys}"),
        });
    }
    if is_identity && keys > num_frames.clamp(1, 16_384) {
        return Err(ParseError::InvalidData {
            offset: r.pos(),
            message: format!("implausible identity UE3 animation key count {keys}"),
        });
    }
    let need = (keys as u64).saturating_mul(key_bytes as u64);
    let avail = r.reader().remaining() as u64;
    if need > avail {
        return Err(ParseError::UnexpectedEof {
            offset: r.pos(),
            needed: need as usize,
            available: avail as usize,
        });
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn build_compressed_tracks(
    seq: &mut IrAnimSequence,
    pkg: &Package,
    byte_stream: &[u8],
    track_offsets: &[i32],
    track_bone_names: &[String],
    skeleton: &IrSkeleton,
    trans_format: Acf,
    rot_format: Acf,
    key_format: Akf,
    num_frames: i32,
    rate: f32,
) -> Result<()> {
    let offsets_per_bone = 4;
    if track_offsets.len() != track_bone_names.len() * offsets_per_bone {
        return Err(ParseError::InvalidData {
            offset: 0,
            message: format!(
                "CompressedTrackOffsets has {} entries, expected {} for {} bones",
                track_offsets.len(),
                track_bone_names.len() * offsets_per_bone,
                track_bone_names.len()
            ),
        });
    }

    let mut r = PkgReader::new(byte_stream, pkg);
    let has_time_tracks = key_format == Akf::VariableKeyLerp;

    for (j, bone_name) in track_bone_names.iter().enumerate() {
        let Some(bone) = skeleton.bone_index(bone_name) else {
            continue;
        };
        let base = j * offsets_per_bone;
        let trans_offset = track_offsets[base];
        let trans_keys = track_offsets[base + 1];
        let rot_offset = track_offsets[base + 2];
        let rot_keys = track_offsets[base + 3];

        let mut translations = Vec::new();
        let mut rotations = Vec::new();
        let mut trans_times = Vec::new();
        let mut rot_times = Vec::new();

        // Translation keys.
        if trans_keys < 0 || rot_keys < 0 {
            return Err(ParseError::InvalidData {
                offset: r.pos(),
                message: format!("negative UE3 animation key count ({trans_keys}, {rot_keys})"),
            });
        }
        if (trans_keys > 0 && trans_offset < 0 && trans_format != Acf::Identity)
            || (rot_keys > 0 && rot_offset < 0 && rot_format != Acf::Identity)
        {
            return Err(ParseError::InvalidData {
                offset: r.pos(),
                message: format!("negative UE3 animation offset for {bone_name}"),
            });
        }
        if trans_keys > 0 {
            r.seek(trans_offset.max(0) as u64)?;
            let mut fmt = trans_format;
            if trans_keys == 1 {
                fmt = Acf::None; // single key stored uncompressed
            }
            let mut mins_ranges = None;
            if fmt == Acf::IntervalFixed32NoW {
                mins_ranges = Some(read_mins_ranges(&mut r)?);
            }
            check_key_count(
                &r,
                trans_keys,
                num_frames,
                trans_key_bytes(fmt),
                fmt == Acf::Identity,
            )?;
            if fmt == Acf::Identity {
                translations.resize(trans_keys as usize, [0.0, 0.0, 0.0]);
            } else {
                for _ in 0..trans_keys {
                    translations.push(decode_vec(&mut r, fmt, mins_ranges)?);
                }
            }
            align4(&mut r)?;
            if has_time_tracks {
                trans_times = read_time_array(&mut r, trans_keys, num_frames)?;
            }
        }

        // Rotation keys.
        if rot_keys > 0 {
            r.seek(rot_offset.max(0) as u64)?;
            let mut fmt = rot_format;
            if rot_keys == 1 {
                fmt = Acf::Float96NoW; // single key stored uncompressed
            }
            let mut mins_ranges = None;
            // Before ArVer 761 every multi-key rotation track carries
            // Mins/Ranges; a single key never does (UEViewer UnAnim3.cpp).
            if rot_keys > 1 && (fmt == Acf::IntervalFixed32NoW || r.version < 761) {
                mins_ranges = Some(read_mins_ranges(&mut r)?);
            }
            check_key_count(
                &r,
                rot_keys,
                num_frames,
                rot_key_bytes(fmt),
                fmt == Acf::Identity,
            )?;
            if fmt == Acf::Identity {
                rotations.resize(rot_keys as usize, [0.0, 0.0, 0.0, 1.0]);
            } else {
                for _ in 0..rot_keys {
                    rotations.push(decode_quat(&mut r, fmt, mins_ranges)?);
                }
            }
            align4(&mut r)?;
            if has_time_tracks {
                rot_times = read_time_array(&mut r, rot_keys, num_frames)?;
            }
        }

        // Rotation and translation carry their own key counts and times:
        // explicit frames (VariableKeyLerp) or keys spread evenly over the
        // sequence (ConstantKeyLerp). IR tracks share one time array, so both
        // are resampled onto it by timestamp. This also normalizes rotations
        // (`*NoW` keys can land slightly off unit length).
        if let Some(mut track) = assemble_bone_track(
            bone,
            [1.0, 1.0, 1.0],
            translations,
            trans_times,
            rotations,
            rot_times,
            Vec::new(),
            Vec::new(),
            num_frames,
            rate,
        ) {
            for q in &mut track.rotations {
                *q = standard_rotation(*q, bone > 0);
            }
            seq.tracks.push(track);
        }
    }
    Ok(())
}

fn read_mins_ranges(r: &mut PkgReader<'_>) -> Result<([f32; 3], [f32; 3])> {
    let mins = r.read_fvector()?;
    let ranges = r.read_fvector()?;
    Ok(([mins.x, mins.y, mins.z], [ranges.x, ranges.y, ranges.z]))
}

/// `ReadTimeArray`: key times as byte (NumFrames < 256) or uint16 frames,
/// aligned to 4 bytes.
fn read_time_array(r: &mut PkgReader<'_>, num_keys: i32, num_frames: i32) -> Result<Vec<f32>> {
    if !(0..=MAX_ANIM_KEYS).contains(&num_keys) {
        return Err(ParseError::InvalidData {
            offset: r.pos(),
            message: format!("implausible UE3 animation time count {num_keys}"),
        });
    }
    if num_keys <= 1 {
        return Ok(Vec::new());
    }
    let elem_bytes = if num_frames < 256 { 1u64 } else { 2u64 };
    let need = (num_keys as u64).saturating_mul(elem_bytes);
    let avail = r.reader().remaining() as u64;
    if need > avail {
        return Err(ParseError::UnexpectedEof {
            offset: r.pos(),
            needed: need as usize,
            available: avail as usize,
        });
    }
    let mut out = Vec::with_capacity(num_keys as usize);
    for _ in 0..num_keys {
        let frame = if num_frames < 256 {
            r.read_u8()? as f32
        } else {
            r.read_u16()? as f32
        };
        out.push(frame);
    }
    align4(r)?;
    Ok(out)
}

fn align4(r: &mut PkgReader<'_>) -> Result<()> {
    let pos = r.pos();
    r.seek((pos + 3) & !3)
}

// ---------------------------------------------------------------------------
// Codec decode (UnMeshTypes.h)
// ---------------------------------------------------------------------------

/// Restore a quaternion W component from X/Y/Z (normalized quaternion).
fn restore_w(x: f32, y: f32, z: f32) -> f32 {
    let w_sq = 1.0 - (x * x + y * y + z * z);
    if w_sq > 0.0 {
        w_sq.sqrt()
    } else {
        0.0
    }
}

fn decode_vec(
    r: &mut PkgReader<'_>,
    fmt: Acf,
    mins_ranges: Option<([f32; 3], [f32; 3])>,
) -> Result<[f32; 3]> {
    match fmt {
        Acf::None | Acf::Float96NoW => {
            let v = r.read_fvector()?;
            Ok([v.x, v.y, v.z])
        }
        Acf::Fixed48NoW => {
            const SCALE: f32 = 128.0 / 32767.0;
            Ok([
                (r.read_u16()? as i32 as f32 - 32767.0) * SCALE,
                (r.read_u16()? as i32 as f32 - 32767.0) * SCALE,
                (r.read_u16()? as i32 as f32 - 32767.0) * SCALE,
            ])
        }
        Acf::IntervalFixed32NoW => {
            let (mins, ranges) = mins_ranges.ok_or_else(|| ParseError::InvalidData {
                offset: r.pos(),
                message: "IntervalFixed32NoW vector missing mins/ranges".to_string(),
            })?;
            let data = r.read_u32()?;
            let x = (data & 0x3FF) as f32; // 10 bits
            let y = ((data >> 10) & 0x7FF) as f32; // 11 bits
            let z = ((data >> 21) & 0x7FF) as f32; // 11 bits
            Ok([
                (x / 511.0 - 1.0) * ranges[0] + mins[0],
                (y / 1023.0 - 1.0) * ranges[1] + mins[1],
                (z / 1023.0 - 1.0) * ranges[2] + mins[2],
            ])
        }
        Acf::Identity => Ok([0.0, 0.0, 0.0]),
        other => Err(ParseError::Unsupported(format!(
            "{other:?} is not a valid UE3 translation compression format"
        ))),
    }
}

fn decode_quat(
    r: &mut PkgReader<'_>,
    fmt: Acf,
    mins_ranges: Option<([f32; 3], [f32; 3])>,
) -> Result<[f32; 4]> {
    match fmt {
        Acf::None => {
            let q = r.read_fquat()?;
            Ok([q.x, q.y, q.z, q.w])
        }
        Acf::Float96NoW => {
            let x = r.read_f32()?;
            let y = r.read_f32()?;
            let z = r.read_f32()?;
            Ok([x, y, z, restore_w(x, y, z)])
        }
        Acf::Fixed48NoW => {
            let x = (r.read_u16()? as i32 as f32 - 32767.0) / 32767.0;
            let y = (r.read_u16()? as i32 as f32 - 32767.0) / 32767.0;
            let z = (r.read_u16()? as i32 as f32 - 32767.0) / 32767.0;
            Ok([x, y, z, restore_w(x, y, z)])
        }
        // C++ little-endian bitfields `unsigned Z:10, Y:11, X:11`.
        Acf::Fixed32NoW => {
            let data = r.read_u32()?;
            let z = (data & 0x3FF) as f32; // 10 bits
            let y = ((data >> 10) & 0x7FF) as f32; // 11 bits
            let x = ((data >> 21) & 0x7FF) as f32; // 11 bits
            let x = x / 1023.0 - 1.0;
            let y = y / 1023.0 - 1.0;
            let z = z / 511.0 - 1.0;
            Ok([x, y, z, restore_w(x, y, z)])
        }
        Acf::IntervalFixed32NoW => {
            let (mins, ranges) = mins_ranges.ok_or_else(|| ParseError::InvalidData {
                offset: r.pos(),
                message: "IntervalFixed32NoW quaternion missing mins/ranges".to_string(),
            })?;
            let data = r.read_u32()?;
            let z = (data & 0x3FF) as f32; // 10 bits
            let y = ((data >> 10) & 0x7FF) as f32; // 11 bits
            let x = ((data >> 21) & 0x7FF) as f32; // 11 bits
            let x = (x / 1023.0 - 1.0) * ranges[0] + mins[0];
            let y = (y / 1023.0 - 1.0) * ranges[1] + mins[1];
            let z = (z / 511.0 - 1.0) * ranges[2] + mins[2];
            Ok([x, y, z, restore_w(x, y, z)])
        }
        Acf::Float32NoW => Ok(decode_quat_float32(r.read_u32()?)),
        Acf::Identity => Ok([0.0, 0.0, 0.0, 1.0]),
    }
}

/// `FQuatFloat32NoW`: an 11/11/10-bit float encoding (UnMeshTypes.h).
fn decode_quat_float32(data: u32) -> [f32; 4] {
    let x = (data >> 21) as i32; // 11 bits
    let y = ((data >> 10) & 0x7FF) as i32; // 11 bits
    let z = (data & 0x3FF) as i32; // 10 bits

    // 0xFFFFFC00 == -1024 and 0xFFFFFE00 == -512 as i32 (sign extension
    // masks from the reference C++ bit packing).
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

fn checked_count(count: i32) -> Result<usize> {
    if !(0..=100_000_000).contains(&count) {
        return Err(ParseError::InvalidData {
            offset: 0,
            message: format!("implausible UE3 array count {count}"),
        });
    }
    Ok(count as usize)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::package::{EngineGeneration, Package, PackageHeader, PACKAGE_FILE_TAG};

    fn test_package(version: i32) -> Package {
        Package {
            header: PackageHeader {
                tag: PACKAGE_FILE_TAG,
                generation: EngineGeneration::Ue3,
                version,
                licensee_version: 0,
                legacy_file_version: 0,
                file_version_ue4: 0,
                file_version_ue5: 0,
                total_header_size: 0,
                custom_versions: Vec::new(),
                folder_name: String::new(),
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
                unversioned: false,
                soft_object_path_count: 0,
            },
            names: Vec::new(),
            imports: Vec::new(),
            exports: Vec::new(),
            reverse_bytes: false,
            source_dir: None,
        }
    }

    /// One-bone `build_compressed_tracks` run at 10 fps over 11 frames.
    fn compressed_track(
        stream: &[u8],
        offsets: [i32; 4],
        key_format: Akf,
    ) -> crate::ir::IrBoneTrack {
        let mut skel = IrSkeleton::default();
        skel.add_bone(crate::ir::IrBone::new("Root", -1));
        let mut seq = IrAnimSequence::new("Test");
        build_compressed_tracks(
            &mut seq,
            &test_package(800),
            stream,
            &offsets,
            &["Root".to_string()],
            &skel,
            Acf::None,
            Acf::Float96NoW,
            key_format,
            11,
            10.0,
        )
        .unwrap();
        seq.tracks.remove(0)
    }

    fn push_vecs(stream: &mut Vec<u8>, vecs: &[[f32; 3]]) {
        for c in vecs.iter().flatten() {
            stream.extend_from_slice(&c.to_le_bytes());
        }
    }

    fn root_skeleton() -> IrSkeleton {
        let mut skel = IrSkeleton::default();
        skel.add_bone(crate::ir::IrBone::new("Root", -1));
        skel
    }

    fn animation_pkg(version: i32, names: &[&str]) -> Package {
        let mut pkg = test_package(version);
        pkg.names = names
            .iter()
            .map(|&name| crate::package::NameTableEntry {
                name: name.into(),
                ..Default::default()
            })
            .collect();
        pkg
    }

    fn words(values: &[i32]) -> Vec<u8> {
        values.iter().flat_map(|v| v.to_le_bytes()).collect()
    }

    fn add_export(pkg: &mut Package, data: &mut Vec<u8>, class: &str, name: &str, bytes: &[u8]) {
        use crate::package::{ImportEntry, ObjectRef};
        pkg.exports.push(ExportEntry {
            class: ObjectRef::Import(pkg.imports.len() as u32),
            super_field: ObjectRef::Null,
            archetype: ObjectRef::Null,
            outer: ObjectRef::Null,
            object_name: name.into(),
            flags: 0,
            serial_offset: data.len() as i64,
            serial_size: bytes.len() as i64,
        });
        pkg.imports.push(ImportEntry {
            class_package: "Core".into(),
            class_name: "Class".into(),
            outer: ObjectRef::Null,
            object_name: class.into(),
        });
        data.extend_from_slice(bytes);
    }

    #[test]
    fn character_reads_all_matching_sets_or_falls_back_to_first() {
        let mut pkg = animation_pkg(
            780,
            &[
                "None",
                "Root",
                "TrackBoneNames",
                "ArrayProperty",
                "Sequences",
                "SequenceName",
                "NameProperty",
                "Idle",
                "Run",
                "Other",
            ],
        );
        let mut data = Vec::new();
        let mut mesh = vec![0; 68]; // NetIndex, None, bounds, no materials, origin, rotation
        mesh.extend(words(&[1, 1, 0, 0])); // one Root bone
        mesh.extend(words(&[
            0,
            0,
            0,
            1f32.to_bits() as i32,
            0,
            0,
            0,
            0,
            -1,
            0,
            1,
            0,
        ]));
        add_export(&mut pkg, &mut data, "SkeletalMesh", "Duo", &mesh);
        for (name, index) in [("Idle", 7), ("Run", 8)] {
            let mut bytes = words(&[0, 5, 0, 6, 0, 8, 0, index, 0, 0, 0]);
            bytes.extend(words(&[1, 1, 0, 0, 0, 0, 0])); // one position, no rotations or compressed data
            add_export(&mut pkg, &mut data, "AnimSequence", name, &bytes);
        }
        let mut add_set = |bone, sequence| {
            let mut bytes = words(&[0, 2, 0, 3, 0, 12, 0, 1, bone, 0]);
            bytes.extend(words(&[4, 0, 3, 0, 8, 0, 1, sequence, 0, 0]));
            add_export(&mut pkg, &mut data, "AnimSet", "Set", &bytes);
        };
        add_set(9, 2); // first set does not fit
        add_set(1, 2);
        add_set(1, 3);
        let read = |pkg: &Package| {
            super::super::read_character(pkg, &data)
                .unwrap()
                .animations
                .into_iter()
                .map(|s| s.name)
                .collect::<Vec<_>>()
        };
        assert_eq!(read(&pkg), ["Idle", "Run"]);
        pkg.exports.truncate(5);
        assert_eq!(read(&pkg), ["Idle"]);
        pkg.exports.truncate(4);
        assert_eq!(read(&pkg), ["Idle"]);
    }

    #[test]
    fn warns_about_bad_sequence_and_keeps_the_next() {
        use std::sync::{Arc, Mutex};
        use tracing::{span, Event, Metadata, Subscriber};
        struct Warnings(Arc<Mutex<String>>);
        impl Subscriber for Warnings {
            fn enabled(&self, meta: &Metadata<'_>) -> bool {
                *meta.level() == tracing::Level::WARN
            }
            fn new_span(&self, _: &span::Attributes<'_>) -> span::Id {
                span::Id::from_u64(1)
            }
            fn record(&self, _: &span::Id, _: &span::Record<'_>) {}
            fn record_follows_from(&self, _: &span::Id, _: &span::Id) {}
            fn enter(&self, _: &span::Id) {}
            fn exit(&self, _: &span::Id) {}
            fn event(&self, event: &Event<'_>) {
                event.record(&mut |_: &tracing::field::Field, v: &dyn std::fmt::Debug| {
                    self.0.lock().unwrap().push_str(&format!("{v:?}"));
                });
            }
        }
        let mut pkg = animation_pkg(
            780,
            &[
                "None",
                "Sequences",
                "ArrayProperty",
                "SequenceName",
                "NameProperty",
                "Idle",
            ],
        );
        let mut data = Vec::new();
        add_export(
            &mut pkg,
            &mut data,
            "AnimSet",
            "Set",
            &words(&[0, 1, 0, 2, 0, 12, 0, 2, 2, 3, 0, 0]),
        );
        add_export(&mut pkg, &mut data, "AnimSequence", "Broken", &[]);
        add_export(
            &mut pkg,
            &mut data,
            "AnimSequence",
            "Idle",
            &words(&[0, 3, 0, 4, 0, 8, 0, 5, 0, 0, 0, 0, 0]),
        );
        let messages = Arc::new(Mutex::new(String::new()));
        let seqs = tracing::subscriber::with_default(Warnings(messages.clone()), || {
            parse_animations(&pkg, &pkg.exports[0], &data, &root_skeleton()).unwrap()
        });
        assert_eq!(seqs.len(), 1);
        assert_eq!(seqs[0].name, "Idle");
        let warning = messages.lock().unwrap();
        assert!(
            warning.contains("Broken") && warning.contains("unexpected end"),
            "{warning}"
        );
    }

    #[test]
    fn negative_num_frames_is_invalid() {
        let mut pkg = animation_pkg(
            800,
            &[
                "None",
                "NumFrames",
                "IntProperty",
                "CompressedTrackOffsets",
                "ArrayProperty",
            ],
        );
        let mut bytes = words(&[0, 1, 0, 2, 0, 4, 0, i32::MIN]);
        bytes.extend(words(&[3, 0, 4, 0, 20, 0, 4, 0, 2, 0, 0]));
        bytes.extend(words(&[0, 0, 0, 24])); // None, no raw tracks, two vectors
        push_vecs(&mut bytes, &[[0.0; 3]; 2]);
        let mut data = Vec::new();
        add_export(&mut pkg, &mut data, "AnimSequence", "Bad", &bytes);
        assert!(matches!(
            parse_sequence(
                &pkg,
                &pkg.exports[0],
                &data,
                &["Root".into()],
                &root_skeleton()
            ),
            Err(ParseError::InvalidData { .. })
        ));
    }

    #[test]
    fn old_raw_only_sequence_is_reported_as_unsupported() {
        let mut pkg = animation_pkg(512, &["None", "RawAnimData", "ArrayProperty"]);
        let mut data = Vec::new();
        let bytes = words(&[0, 1, 0, 2, 0, 12, 0, 1, 0, 0, 0, 0, 0]);
        add_export(&mut pkg, &mut data, "AnimSequence", "Old", &bytes);
        assert!(matches!(
            parse_sequence(
                &pkg,
                &pkg.exports[0],
                &data,
                &["Root".into()],
                &root_skeleton()
            ),
            Err(ParseError::Unsupported(_))
        ));
    }

    #[test]
    fn early_key_times_apply_rate_scale_once() {
        for (scale, expected) in [(1.0f32, 0.5), (2.0, 0.25)] {
            let mut pkg = animation_pkg(180, &["None", "NumFrames", "SequenceLength", "RateScale"]);
            pkg.header.generation = EngineGeneration::Ue2;
            let mut bytes = Vec::new();
            for (name, tag, value) in [
                (1i32, 0x22, 2u32),
                (2, 0x24, 1f32.to_bits()),
                (3, 0x24, scale.to_bits()),
            ] {
                bytes.extend(name.to_le_bytes());
                bytes.push(tag);
                bytes.extend(value.to_le_bytes());
            }
            bytes.extend(words(&[0, 0, 1, 2])); // None, lazy array, one track, two positions
            push_vecs(&mut bytes, &[[0.0; 3], [1.0; 3]]);
            bytes.extend(words(&[0, 2, 0, 0.5f32.to_bits() as i32]));
            let mut data = Vec::new();
            add_export(&mut pkg, &mut data, "AnimSequence", "Early", &bytes);
            let seq = parse_sequence(
                &pkg,
                &pkg.exports[0],
                &data,
                &["Root".into()],
                &root_skeleton(),
            )
            .unwrap();
            assert_eq!(seq.tracks[0].times, [0.0, expected]);
        }
    }

    #[test]
    fn unequal_raw_keys_share_one_time_grid() {
        let id = [0.0, 0.0, 0.0, 1.0];
        let turn = [0.0, 0.0, 1.0, 0.0];
        let build = |pos, rot| {
            let mut seq = IrAnimSequence::new("Test");
            let raw = RawTrack {
                pos,
                rot,
                times: Vec::new(),
            };
            build_raw_tracks(&mut seq, &[raw], &["Root".into()], &root_skeleton(), 1.0);
            seq.tracks.remove(0)
        };
        let track = build(vec![[42.0; 3]], vec![id, turn]);
        assert_eq!(track.times, [0.0, 1.0]);
        assert_eq!(track.translations, [[42.0; 3]; 2]);
        let track = build(vec![[0.0; 3], [2.0; 3]], vec![id; 3]);
        assert_eq!(track.translations[1], [1.0; 3]);
        let track = build(vec![[0.0; 3]; 3], vec![id, turn]);
        assert_eq!(track.rotations.len(), 3);
        assert!((track.rotations[1][2] - std::f32::consts::FRAC_1_SQRT_2).abs() < 1e-5);
        assert_eq!(build(vec![[0.0; 3]], vec![[0.4; 4]]).rotations, [[0.4; 4]]);
    }

    #[test]
    fn negative_offsets_only_allowed_for_unused_or_identity_channels() {
        let build = |offsets: [i32; 4], fmt| {
            build_compressed_tracks(
                &mut IrAnimSequence::new("Test"),
                &test_package(800),
                &[0; 24],
                &offsets,
                &["Root".into()],
                &root_skeleton(),
                fmt,
                fmt,
                Akf::ConstantKeyLerp,
                2,
                1.0,
            )
        };
        for offsets in [[-1, 1, 0, 0], [0, 0, -1, 1]] {
            assert!(matches!(
                build(offsets, Acf::None),
                Err(ParseError::InvalidData { .. })
            ));
        }
        build([-1, 0, 0, 1], Acf::None).unwrap();
        build([-1, 2, -1, 2], Acf::Identity).unwrap();
    }

    #[test]
    fn unequal_variable_keys_resample_each_channel_by_its_own_times() {
        let h = std::f32::consts::FRAC_1_SQRT_2;
        let mut stream = Vec::new();
        push_vecs(&mut stream, &[[0.0; 3], [10.0, 0.0, 0.0]]);
        stream.extend_from_slice(&[0, 10, 0, 0]); // translation frames
        push_vecs(&mut stream, &[[0.0; 3], [0.0, 0.0, h], [0.0; 3]]);
        stream.extend_from_slice(&[0, 5, 10, 0]); // rotation frames

        let tr = compressed_track(&stream, [0, 2, 28, 3], Akf::VariableKeyLerp);

        assert_eq!(tr.times.len(), 3);
        assert!((tr.times[1] - 0.5).abs() < 1e-5, "{:?}", tr.times);
        assert!((tr.translations[1][0] - 5.0).abs() < 1e-4);
        assert!((tr.rotations[1][2] - h).abs() < 1e-4);
    }

    #[test]
    fn sparse_constant_keys_span_the_whole_sequence() {
        let mut stream = Vec::new();
        push_vecs(&mut stream, &[[0.0; 3], [10.0, 0.0, 0.0]]);

        let tr = compressed_track(&stream, [0, 2, 0, 0], Akf::ConstantKeyLerp);

        assert_eq!(tr.times.len(), 2);
        assert!((tr.times[1] - 1.0).abs() < 1e-5, "{:?}", tr.times);
        assert!(tr.rotations.is_empty());
    }

    #[test]
    fn fixed32_quaternion_unpacks_x_from_the_high_bits() {
        let pkg = test_package(800);
        // Z:10, Y:11, X:11 from the low bit; 511 / 1023 decode to zero.
        let data: u32 = 511 | (1023 << 10) | (1534 << 21);
        let bytes = data.to_le_bytes();
        let mut r = PkgReader::new(&bytes, &pkg);
        let q = decode_quat(&mut r, Acf::Fixed32NoW, None).unwrap();
        assert!((q[0] - 0.4995).abs() < 1e-3, "{q:?}");
        assert!(q[1].abs() < 1e-5 && q[2].abs() < 1e-5, "{q:?}");
    }

    #[test]
    fn check_key_count_and_read_time_array_reject_huge_or_truncated_counts() {
        let pkg = test_package(700);
        let bytes = [0u8; 8];
        let mut r = PkgReader::new(&bytes, &pkg);
        assert!(check_key_count(&r, i32::MAX, 30, 0, true).is_err());
        assert!(check_key_count(&r, 1000, 30, 0, true).is_err());
        assert!(check_key_count(&r, 100, 30, 12, false).is_err());
        assert!(read_time_array(&mut r, 100_000, 30).is_err());
        assert!(read_time_array(&mut r, i32::MAX, 30).is_err());
    }

    #[test]
    fn anim_rotation_only_locks_child_tracks_except_use_translation() {
        let mut skel = IrSkeleton::default();
        let mut b = |name: &str, parent: i32, tx: f32| {
            let mut bone = crate::ir::IrBone::new(name, parent);
            bone.bind_translation = [tx, 0.0, 0.0];
            skel.bones.push(bone);
        };
        b("b_Root", -1, 0.0);
        b("b_Hips", 0, 50.0);
        b("b_Neck", 1, 7.5);
        b("b_Forced", 1, 4.0);

        let mut seq = IrAnimSequence::new("Test");
        for i in 0..4 {
            let mut tr = IrBoneTrack::new(i);
            tr.translations = vec![[99.0, 1.0, 2.0]];
            seq.tracks.push(tr);
        }
        let policy = AnimSetTransPolicy {
            rotation_only: true,
            use_translation: ["b_hips", "b_forced"]
                .into_iter()
                .map(str::to_string)
                .collect(),
            force_mesh_translation: ["b_forced"].into_iter().map(str::to_string).collect(),
        };
        apply_trans_policy(&mut seq, &skel, &policy);
        assert_eq!(seq.tracks[0].translations, vec![[99.0, 1.0, 2.0]]);
        assert_eq!(seq.tracks[1].translations, vec![[99.0, 1.0, 2.0]]);
        assert_eq!(seq.tracks[2].translations, vec![[7.5, 0.0, 0.0]]);
        assert_eq!(seq.tracks[3].translations, vec![[4.0, 0.0, 0.0]]);
    }
}
