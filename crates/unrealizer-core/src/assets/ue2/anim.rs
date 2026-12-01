//! UE2 `UMeshAnimation` deserialization (UEViewer `UnAnim2.cpp` /
//! `UnMesh2.h`): raw per-bone keyframe tracks (`AnalogTrack`), grouped by
//! `MotionChunk` and sliced into sequences by `FMeshAnimSeq`.
//!
//! Unlike UE1, UE2 applies no X-mirror (that happens in UE1's `Upgrade()`),
//! stores a leading `Version` field, serializes `FMeshAnimSeq` with an `f28`
//! prefix (version >= 115), a `Groups` array, and a per-notify object
//! reference (version >= 112).

use crate::assets::common::{export_reader, FQuat, PkgReader};
use crate::error::Result;
use crate::ir::{IrAnimNotify, IrAnimSequence, IrBoneTrack, IrSkeleton};
use crate::package::primitives::FVector;
use crate::package::{ExportEntry, Package};

use super::{ensure_count, read_fname_text, read_object_ref, skip_property_list};

struct RawNamedBone {
    name: String,
    _flags: u32,
    _parent: i32,
}

struct RawAnalogTrack {
    _flags: u32,
    key_quat: Vec<FQuat>,
    key_pos: Vec<FVector>,
    key_time: Vec<f32>,
}

struct RawMotionChunk {
    track_time: f32,
    _start_bone: i32,
    _flags: u32,
    _bone_indices: Vec<i32>,
    anim_tracks: Vec<RawAnalogTrack>,
    _root_track: RawAnalogTrack,
}

struct RawAnimSeq {
    name: String,
    _start_frame: i32,
    num_frames: i32,
    rate: f32,
    notifies: Vec<(f32, String)>,
}

/// Parse a UE2 `UMeshAnimation` export into animation IR, mapped onto the given
/// skeleton by bone name.
pub(super) fn parse_animations(
    pkg: &Package,
    export: &ExportEntry,
    data: &[u8],
    skeleton: &IrSkeleton,
) -> Result<Vec<IrAnimSequence>> {
    let mut r = export_reader(pkg, export, data)?;
    skip_property_list(&mut r, pkg)?;

    // UE2+ adds a leading Version field (absent from UE1).
    let _version = r.read_i32()?;
    let ref_bones = read_ref_bones(&mut r, pkg)?;
    let moves = read_moves(&mut r)?;
    let anim_seqs = read_anim_seqs(&mut r, pkg)?;

    let mut sequences = Vec::with_capacity(anim_seqs.len());
    for (i, seq) in anim_seqs.iter().enumerate() {
        let Some(motion) = moves.get(i) else {
            continue;
        };
        sequences.push(build_sequence(seq, motion, &ref_bones, skeleton));
    }
    Ok(sequences)
}

fn read_ref_bones(r: &mut PkgReader<'_>, pkg: &Package) -> Result<Vec<RawNamedBone>> {
    let count = ensure_count(r.read_array_count()?, "ref bones")?;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        out.push(RawNamedBone {
            name: read_fname_text(r, pkg)?,
            _flags: r.read_u32()?,
            _parent: r.read_i32()?,
        });
    }
    Ok(out)
}

fn read_moves(r: &mut PkgReader<'_>) -> Result<Vec<RawMotionChunk>> {
    let count = ensure_count(r.read_array_count()?, "moves")?;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        let _root_speed = r.read_fvector()?;
        let track_time = r.read_f32()?;
        let _start_bone = r.read_i32()?;
        let _flags = r.read_u32()?;
        let bone_count = ensure_count(r.read_array_count()?, "bone indices")?;
        let mut bone_indices = Vec::with_capacity(bone_count);
        for _ in 0..bone_count {
            bone_indices.push(r.read_i32()?);
        }
        let track_count = ensure_count(r.read_array_count()?, "anim tracks")?;
        let mut anim_tracks = Vec::with_capacity(track_count);
        for _ in 0..track_count {
            anim_tracks.push(read_analog_track(r)?);
        }
        let root_track = read_analog_track(r)?;
        out.push(RawMotionChunk {
            track_time,
            _start_bone,
            _flags,
            _bone_indices: bone_indices,
            anim_tracks,
            _root_track: root_track,
        });
    }
    Ok(out)
}

fn read_analog_track(r: &mut PkgReader<'_>) -> Result<RawAnalogTrack> {
    let _flags = r.read_u32()?;
    let quat_count = ensure_count(r.read_array_count()?, "key quat")?;
    let mut key_quat = Vec::with_capacity(quat_count);
    for _ in 0..quat_count {
        key_quat.push(r.read_fquat()?);
    }
    let pos_count = ensure_count(r.read_array_count()?, "key pos")?;
    let mut key_pos = Vec::with_capacity(pos_count);
    for _ in 0..pos_count {
        key_pos.push(r.read_fvector()?);
    }
    let time_count = ensure_count(r.read_array_count()?, "key time")?;
    let mut key_time = Vec::with_capacity(time_count);
    for _ in 0..time_count {
        key_time.push(r.read_f32()?);
    }
    Ok(RawAnalogTrack {
        _flags,
        key_quat,
        key_pos,
        key_time,
    })
}

fn read_anim_seqs(r: &mut PkgReader<'_>, pkg: &Package) -> Result<Vec<RawAnimSeq>> {
    let count = ensure_count(r.read_array_count()?, "anim seqs")?;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        // UE2 reads f28 before the sequence name (version >= 115).
        let _f28 = if r.version >= 115 { r.read_f32()? } else { 0.0 };
        let name = read_fname_text(r, pkg)?;
        let _groups = read_fname_array(r, pkg)?;
        let start_frame = r.read_i32()?;
        let num_frames = r.read_i32()?;
        let notifies = read_notifies(r, pkg)?;
        let rate = r.read_f32()?;
        out.push(RawAnimSeq {
            name,
            _start_frame: start_frame,
            num_frames,
            rate,
            notifies,
        });
    }
    Ok(out)
}

fn read_fname_array(r: &mut PkgReader<'_>, pkg: &Package) -> Result<Vec<String>> {
    let count = ensure_count(r.read_array_count()?, "groups")?;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        out.push(read_fname_text(r, pkg)?);
    }
    Ok(out)
}

fn read_notifies(r: &mut PkgReader<'_>, pkg: &Package) -> Result<Vec<(f32, String)>> {
    let count = ensure_count(r.read_array_count()?, "notifies")?;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        let time = r.read_f32()?;
        let function = read_fname_text(r, pkg)?;
        // UE2 notifies carry a NotifyObj object reference (version >= 112).
        if r.version >= 112 {
            let _notify_obj = read_object_ref(r)?;
        }
        out.push((time, function));
    }
    Ok(out)
}

fn build_sequence(
    seq: &RawAnimSeq,
    motion: &RawMotionChunk,
    ref_bones: &[RawNamedBone],
    skeleton: &IrSkeleton,
) -> IrAnimSequence {
    let mut out = IrAnimSequence::new(seq.name.clone());
    out.rate = seq.rate;
    out.num_frames = seq.num_frames;

    // Notifies are stored as 0..1 fractions; convert to seconds.
    let duration = seq.num_frames as f32 / seq.rate.max(0.001);
    for (time, function) in &seq.notifies {
        out.notifies.push(IrAnimNotify {
            time: time * duration,
            function: function.clone(),
        });
    }

    // KeyTime is in frames; scale by NumFrames/TrackTime then convert to
    // seconds (mirrors UEViewer ConvertAnims + ExportAnimations).
    let time_scale = if motion.track_time > 0.0 {
        seq.num_frames as f32 / motion.track_time
    } else {
        1.0
    };

    for (j, ref_bone) in ref_bones.iter().enumerate() {
        let Some(track) = motion.anim_tracks.get(j) else {
            continue;
        };
        let Some(bone) = skeleton.bone_index(&ref_bone.name) else {
            continue;
        };

        let key_count = track.key_time.len();
        let count = if key_count == 0 { 1 } else { key_count };
        let mut times = Vec::with_capacity(count);
        let mut rotations = Vec::with_capacity(count);
        let mut translations = Vec::with_capacity(count);

        for k in 0..count {
            let frame = if key_count == 0 {
                0.0
            } else {
                track.key_time[k]
            };
            times.push(frame * time_scale / seq.rate.max(0.001));
            if !track.key_quat.is_empty() {
                let q = track.key_quat[k.min(track.key_quat.len() - 1)];
                rotations.push([q.x, q.y, q.z, q.w]);
            }
            if !track.key_pos.is_empty() {
                let p = track.key_pos[k.min(track.key_pos.len() - 1)];
                translations.push([p.x, p.y, p.z]);
            }
        }

        if rotations.is_empty() && translations.is_empty() {
            continue;
        }
        out.tracks.push(IrBoneTrack {
            bone,
            times,
            rotations,
            translations,
        });
    }
    out
}
