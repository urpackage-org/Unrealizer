// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! UE1 `UMeshAnimation` deserialization (UEViewer `UnAnim2.cpp` /
//! `UnMesh2.h`): raw per-bone keyframe tracks (`AnalogTrack`), grouped by
//! `MotionChunk` and sliced into sequences by `FMeshAnimSeq`.

use crate::assets::common::{export_reader, skip_state_frame, FQuat, PkgReader};
use crate::error::Result;
use crate::ir::{IrAnimNotify, IrAnimSequence, IrBoneTrack, IrSkeleton};
use crate::package::primitives::FVector;
use crate::package::{ExportEntry, Package};

use super::mesh::is_ue1_extra_ci_anim_seq;
use super::{ensure_count, read_fname_text, skip_property_list};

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

/// Parse a UE1 `UMeshAnimation` export into animation IR, mapped onto the given
/// skeleton by bone name.
pub(super) fn parse_animations(
    pkg: &Package,
    export: &ExportEntry,
    data: &[u8],
    skeleton: &IrSkeleton,
) -> Result<Vec<IrAnimSequence>> {
    let mut r = export_reader(pkg, export, data)?;
    skip_state_frame(&mut r, export)?;
    skip_property_list(&mut r, pkg)?;

    // UE1 UMeshAnimation has no `Version` field (UE2+ only).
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
    let mut out = Vec::with_capacity(crate::assets::common::safe_vec_capacity(
        count,
        r.remaining(),
        9,
    ));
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
    let mut out = Vec::with_capacity(crate::assets::common::safe_vec_capacity(
        count,
        r.remaining(),
        28,
    ));
    for _ in 0..count {
        let _root_speed = r.read_fvector()?;
        let track_time = r.read_f32()?;
        let _start_bone = r.read_i32()?;
        let _flags = r.read_u32()?;
        let bone_count = ensure_count(r.read_array_count()?, "bone indices")?;
        let mut bone_indices = Vec::with_capacity(crate::assets::common::safe_vec_capacity(
            bone_count,
            r.remaining(),
            4,
        ));
        for _ in 0..bone_count {
            bone_indices.push(r.read_i32()?);
        }
        let track_count = ensure_count(r.read_array_count()?, "anim tracks")?;
        let mut anim_tracks = Vec::with_capacity(crate::assets::common::safe_vec_capacity(
            track_count,
            r.remaining(),
            8,
        ));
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
    let mut key_quat = Vec::with_capacity(crate::assets::common::safe_vec_capacity(
        quat_count,
        r.remaining(),
        16,
    ));
    for _ in 0..quat_count {
        key_quat.push(r.read_fquat()?);
    }
    let pos_count = ensure_count(r.read_array_count()?, "key pos")?;
    let mut key_pos = Vec::with_capacity(crate::assets::common::safe_vec_capacity(
        pos_count,
        r.remaining(),
        12,
    ));
    for _ in 0..pos_count {
        key_pos.push(r.read_fvector()?);
    }
    let time_count = ensure_count(r.read_array_count()?, "key time")?;
    let mut key_time = Vec::with_capacity(crate::assets::common::safe_vec_capacity(
        time_count,
        r.remaining(),
        4,
    ));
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
    let mut out = Vec::with_capacity(crate::assets::common::safe_vec_capacity(
        count,
        r.remaining(),
        16,
    ));
    let extra_group_ci = is_ue1_extra_ci_anim_seq(pkg);
    let lic635_extra = pkg.header.generation == crate::package::EngineGeneration::Ue1
        && pkg.header.version == 83
        && pkg.header.licensee_version >= 635;
    for _ in 0..count {
        let name = read_fname_text(r, pkg)?;
        let _group = read_fname_text(r, pkg)?; // UE1 stores a single group FName
        if lic635_extra {
            // UE1 v83 licensee 635+ packages writes 5 extra FName compact indices after Group.
            for _ in 0..5 {
                let _extra = r.read_compact_index()?;
            }
        } else if extra_group_ci {
            // UE1 packages (`v68/7+`, `v69/15+`) writes one extra FName compact index.
            let _orig_name = r.read_compact_index()?;
        }
        let start_frame = r.read_i32()?;
        let num_frames = r.read_i32()?;
        let notify_count = ensure_count(r.read_array_count()?, "notifies")?;
        let mut notifies = Vec::with_capacity(crate::assets::common::safe_vec_capacity(
            notify_count,
            r.remaining(),
            5,
        ));
        for _ in 0..notify_count {
            let time = r.read_f32()?;
            let function = read_fname_text(r, pkg)?;
            notifies.push((time, function));
        }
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

    // KeyTime is in frames; scale by NumFrames/TrackTime then convert to seconds.
    let time_scale = if motion.track_time > 0.0 {
        seq.num_frames as f32 / motion.track_time
    } else {
        1.0
    };

    for (j, ref_bone) in ref_bones.iter().enumerate() {
        let Some(track) = motion.anim_tracks.get(j) else {
            continue;
        };
        let Some(bone) = super::animation_bone(skeleton, &ref_bone.name) else {
            continue;
        };

        let key_count = track.key_time.len();
        let count = if key_count == 0 {
            track.key_quat.len().max(track.key_pos.len()).max(1)
        } else {
            key_count
        };
        let mut times = Vec::with_capacity(count);
        let mut rotations = Vec::with_capacity(count);
        let mut translations = Vec::with_capacity(count);

        for k in 0..count {
            let t = if key_count == 0 {
                k as f32 / seq.rate.max(0.001)
            } else {
                track.key_time[k] * time_scale / seq.rate.max(0.001)
            };
            times.push(t);
            if !track.key_quat.is_empty() {
                // Flip Y before undoing the child conjugation.
                let q = flip_rotation(track.key_quat[k.min(track.key_quat.len() - 1)]);
                rotations.push(if j > 0 {
                    [-q[0], -q[1], -q[2], q[3]]
                } else {
                    q
                });
            }
            if !track.key_pos.is_empty() {
                let p = track.key_pos[k.min(track.key_pos.len() - 1)];
                translations.push([p.x, -p.y, p.z]);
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
            scales: Vec::new(),
        });
    }
    out
}

/// The Y flip of the reference skeleton (see `mesh.rs`) for a rotation key.
fn flip_rotation(q: FQuat) -> [f32; 4] {
    [q.x, -q.y, q.z, -q.w]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::IrBone;

    #[test]
    fn remapped_child_keeps_source_rotation_convention() {
        let mut skeleton = IrSkeleton::new();
        skeleton.add_bone(IrBone::new("Hip", -1));
        let bones = [("Wrapper", -1), ("Hip", 0)].map(|(name, _parent)| RawNamedBone {
            name: name.into(),
            _flags: 0,
            _parent,
        });
        let empty = || RawAnalogTrack {
            _flags: 0,
            key_quat: vec![],
            key_pos: vec![],
            key_time: vec![],
        };
        let hip = RawAnalogTrack {
            key_quat: vec![FQuat {
                x: 0.6,
                y: 0.,
                z: 0.,
                w: 0.8,
            }],
            key_pos: vec![FVector {
                x: 1.,
                y: 2.,
                z: 3.,
            }],
            ..empty()
        };
        let motion = RawMotionChunk {
            track_time: 1.,
            _start_bone: 0,
            _flags: 0,
            _bone_indices: vec![],
            anim_tracks: vec![empty(), hip],
            _root_track: empty(),
        };
        let seq = RawAnimSeq {
            name: "Walk".into(),
            _start_frame: 0,
            num_frames: 1,
            rate: 30.,
            notifies: vec![],
        };
        let out = build_sequence(&seq, &motion, &bones, &skeleton);
        assert_eq!(out.tracks[0].bone, 0);
        assert_eq!(out.tracks[0].translations, [[1., -2., 3.]]);
        assert_eq!(out.tracks[0].rotations, [[-0.6, 0., 0., -0.8]]);
    }

    #[test]
    fn build_sequence_generates_uniform_times_when_key_time_is_empty() {
        let mut skeleton = IrSkeleton::new();
        skeleton.add_bone(IrBone {
            name: "Root".into(),
            parent: -1,
            bind_translation: [0.0; 3],
            bind_rotation: [0.0, 0.0, 0.0, 1.0],
            bind_scale: [1.0; 3],
        });
        let seq = RawAnimSeq {
            name: "Idle".into(),
            _start_frame: 0,
            num_frames: 2,
            rate: 10.0,
            notifies: Vec::new(),
        };
        let motion = RawMotionChunk {
            track_time: 2.0,
            _start_bone: 0,
            _flags: 0,
            _bone_indices: Vec::new(),
            anim_tracks: vec![RawAnalogTrack {
                _flags: 0,
                key_quat: vec![
                    FQuat {
                        x: 0.0,
                        y: 0.0,
                        z: 0.0,
                        w: 1.0,
                    },
                    FQuat {
                        x: 0.0,
                        y: 0.5,
                        z: 0.0,
                        w: 0.866,
                    },
                ],
                key_pos: Vec::new(),
                key_time: Vec::new(),
            }],
            _root_track: RawAnalogTrack {
                _flags: 0,
                key_quat: Vec::new(),
                key_pos: Vec::new(),
                key_time: Vec::new(),
            },
        };
        let out = build_sequence(
            &seq,
            &motion,
            &[RawNamedBone {
                name: "Root".into(),
                _flags: 0,
                _parent: -1,
            }],
            &skeleton,
        );
        assert_eq!(out.tracks.len(), 1);
        assert_eq!(out.tracks[0].times, vec![0.0, 0.1]);
        assert_eq!(out.tracks[0].rotations.len(), 2);
        let upper = RawNamedBone {
            name: "ROOT".into(),
            _flags: 0,
            _parent: -1,
        };
        assert_eq!(build_sequence(&seq, &motion, &[upper], &skeleton), out);
    }

    #[test]
    fn reads_ue1_extra_ci_anim_seqs_with_extra_name_ci() {
        let mut pkg = Package::parse(&crate::package::build_minimal_ue1_package()).unwrap();
        pkg.header.generation = crate::package::EngineGeneration::Ue1;
        pkg.header.version = 69;
        pkg.header.licensee_version = 127;
        pkg.names = ["None", "Walk"]
            .into_iter()
            .map(|s| crate::package::NameTableEntry {
                name: s.into(),
                ..Default::default()
            })
            .collect();
        // 1 seq: name=1(Walk), group=0(None), extra=1, start=0, num=24, notifies=0, rate=30.0
        let mut buf = vec![1, 1, 0, 1];
        buf.extend_from_slice(&0i32.to_le_bytes());
        buf.extend_from_slice(&24i32.to_le_bytes());
        buf.push(0);
        buf.extend_from_slice(&30.0f32.to_le_bytes());
        buf.push(0xEE);

        let mut r = PkgReader::new(&buf, &pkg);
        let seqs = read_anim_seqs(&mut r, &pkg).unwrap();
        assert_eq!(seqs.len(), 1);
        assert_eq!(seqs[0].name, "Walk");
        assert_eq!(seqs[0].num_frames, 24);
        assert_eq!(r.read_u8().unwrap(), 0xEE);
    }

    #[test]
    fn reads_ue1_lic635_anim_seqs_with_five_extra_name_cis() {
        let mut pkg = Package::parse(&crate::package::build_minimal_ue1_package()).unwrap();
        pkg.header.generation = crate::package::EngineGeneration::Ue1;
        pkg.header.version = 83;
        pkg.header.licensee_version = 763;
        pkg.names = ["None", "Base"]
            .into_iter()
            .map(|s| crate::package::NameTableEntry {
                name: s.into(),
                ..Default::default()
            })
            .collect();
        // 1 seq: name=1(Base), group=0(None), 5 extra cis (1,1,0,0,0), start=0, num=30, notifies=0, rate=30.0
        let mut buf = vec![1, 1, 0, 1, 1, 0, 0, 0];
        buf.extend_from_slice(&0i32.to_le_bytes());
        buf.extend_from_slice(&30i32.to_le_bytes());
        buf.push(0);
        buf.extend_from_slice(&30.0f32.to_le_bytes());
        buf.push(0xAB);

        let mut r = PkgReader::new(&buf, &pkg);
        let seqs = read_anim_seqs(&mut r, &pkg).unwrap();
        assert_eq!(seqs.len(), 1);
        assert_eq!(seqs[0].name, "Base");
        assert_eq!(seqs[0].num_frames, 30);
        assert_eq!(r.read_u8().unwrap(), 0xAB);
    }
}
