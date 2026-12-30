// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! ActorX `.psa` skeletal animation export for UnrealEd / `ucc`
//! `#exec ANIM IMPORT` / `#exec ANIM DIGEST`.
//!
//! Layout follows UEViewer `Exporters/ExportPsk.cpp` / `Psk.h`: chunks
//! `ANIMHEAD`, `BONENAMES` (120-byte `VNamedBoneBinary`), `ANIMINFO`
//! (168-byte `AnimInfoBinary`), and `ANIMKEYS` (32-byte `VQuatAnimKey`).
//! Matches `export::psk`: root bone 0 stores `ParentIndex = 0`, translations
//! mirror Y, and bind and key rotations use the same ActorX conversion.

use crate::assets::psk::MAX_CHUNK_ITEMS;
use crate::error::{ParseError, Result};
use crate::ir::{IrAnimSequence, IrBoneTrack, IrSkeleton};

use super::psk::{actorx_rotation, chunk, f32s, fixed_name, validate_names};

/// Write `skeleton` and `animations` as an ActorX `.psa` file.
pub fn export_psa(skeleton: &IrSkeleton, animations: &[IrAnimSequence]) -> Result<Vec<u8>> {
    if skeleton.bones.is_empty() {
        return Err(ParseError::Unsupported(
            "PSA needs at least one bone in skeleton".into(),
        ));
    }
    if animations.is_empty() {
        return Err(ParseError::Unsupported(
            "PSA needs at least one animation sequence".into(),
        ));
    }

    let bone_count = skeleton.bones.len();
    let too_many_keys = || {
        ParseError::Unsupported(format!(
            "PSA exceeds the ActorX limit of {MAX_CHUNK_ITEMS} animation keys"
        ))
    };
    if bone_count > MAX_CHUNK_ITEMS || animations.len() > MAX_CHUNK_ITEMS {
        return Err(too_many_keys());
    }

    // Validate all counts before writing or allocating key storage. The same
    // cap also keeps frame offsets and per-sequence counts in range for i32.
    let mut sequences = Vec::new();
    let mut total_keys = 0usize;
    for anim in animations {
        let rate = if anim.rate.is_finite() && anim.rate > 0.001 {
            anim.rate
        } else {
            30.0
        };
        let track_max = anim.tracks.iter().map(|t| t.times.len()).max().unwrap_or(0);
        let time_frames = anim
            .tracks
            .iter()
            .filter_map(|t| t.times.last().copied())
            .filter(|t| t.is_finite() && *t >= 0.0)
            // Tolerance: retimed keys land a hair past a whole frame.
            .map(|t| ((t * rate - 1e-3).ceil().max(0.0) as usize).saturating_add(1))
            .max()
            .unwrap_or(1);
        let frames = (anim.num_frames.max(0) as usize)
            .max(track_max)
            .max(time_frames);
        total_keys = frames
            .checked_mul(bone_count)
            .and_then(|keys| total_keys.checked_add(keys))
            .filter(|&keys| keys <= MAX_CHUNK_ITEMS)
            .ok_or_else(too_many_keys)?;
        sequences.push((frames, rate));
    }
    validate_names("bone", skeleton.bones.iter().map(|bone| bone.name.as_str()))?;
    validate_names("sequence", animations.iter().map(|anim| anim.name.as_str()))?;

    let children = skeleton.child_indices();
    let mut out = Vec::new();
    chunk(&mut out, "ANIMHEAD", 0, 0);

    // BONENAMES: 120 bytes per bone.
    chunk(&mut out, "BONENAMES", 120, bone_count);
    for (i, b) in skeleton.bones.iter().enumerate() {
        fixed_name(&mut out, &b.name);
        out.extend_from_slice(&0u32.to_le_bytes()); // Flags
        out.extend_from_slice(&(children[i].len() as i32).to_le_bytes());
        out.extend_from_slice(&b.parent.max(0).to_le_bytes()); // bone 0 -> 0 per ActorX rule
        let t = b.bind_translation;
        f32s(&mut out, &actorx_rotation(b.bind_rotation, i));
        f32s(&mut out, &[t[0], -t[1], t[2]]);
        f32s(&mut out, &[0.0, 0.0, 0.0, 0.0]); // Length, Size
    }

    // ANIMINFO: 168 bytes per sequence.
    chunk(&mut out, "ANIMINFO", 168, animations.len());
    let mut first_raw_frame = 0i32;
    for (anim, &(frames, rate)) in animations.iter().zip(&sequences) {
        fixed_name(&mut out, &anim.name);
        fixed_name(&mut out, "None");
        out.extend_from_slice(&(bone_count as i32).to_le_bytes()); // TotalBones
        out.extend_from_slice(&1i32.to_le_bytes()); // RootInclude
        out.extend_from_slice(&0i32.to_le_bytes()); // KeyCompressionStyle
        out.extend_from_slice(&((frames * bone_count) as i32).to_le_bytes()); // KeyQuotum
        f32s(&mut out, &[1.0, frames as f32, rate]); // KeyReduction, TrackTime, AnimRate
        out.extend_from_slice(&0i32.to_le_bytes()); // StartBone
        out.extend_from_slice(&first_raw_frame.to_le_bytes()); // FirstRawFrame
        out.extend_from_slice(&(frames as i32).to_le_bytes()); // NumRawFrames
        first_raw_frame += frames as i32;
    }

    // ANIMKEYS: 32 bytes per (frame, bone).
    chunk(&mut out, "ANIMKEYS", 32, total_keys);
    for (anim, &(frames, rate)) in animations.iter().zip(&sequences) {
        let mut track_for = vec![None; bone_count];
        for track in &anim.tracks {
            let slot = track_for
                .get_mut(track.bone)
                .ok_or_else(|| ParseError::InvalidData {
                    offset: 0,
                    message: format!(
                        "PSA sequence {:?} references missing bone {}",
                        anim.name, track.bone
                    ),
                })?;
            if slot.replace(track).is_some() {
                return Err(ParseError::InvalidData {
                    offset: 0,
                    message: format!(
                        "PSA sequence {:?} has multiple tracks for bone {}",
                        anim.name, track.bone
                    ),
                });
            }
        }
        for f in 0..frames {
            let t_sec = f as f32 / rate;
            for (bone_idx, (bone, &tr_opt)) in skeleton.bones.iter().zip(&track_for).enumerate() {
                let (pos, quat) = match tr_opt {
                    Some(tr) => sample_track(tr, t_sec, bone.bind_translation, bone.bind_rotation),
                    None => (bone.bind_translation, bone.bind_rotation),
                };
                f32s(&mut out, &[pos[0], -pos[1], pos[2]]);
                f32s(&mut out, &actorx_rotation(quat, bone_idx));
                f32s(&mut out, &[1.0]); // Time
            }
        }
    }

    Ok(out)
}

fn sample_track(
    track: &IrBoneTrack,
    t_sec: f32,
    fallback_pos: [f32; 3],
    fallback_rot: [f32; 4],
) -> ([f32; 3], [f32; 4]) {
    let times = &track.times;
    if times.is_empty() {
        let p = track.translations.first().copied().unwrap_or(fallback_pos);
        let q = track.rotations.first().copied().unwrap_or(fallback_rot);
        return (p, q);
    }
    let idx = if t_sec <= times[0] {
        (0, 0, 0.0)
    } else if t_sec >= *times.last().unwrap() {
        let last = times.len() - 1;
        (last, last, 0.0)
    } else {
        let hi = times.partition_point(|&t| t <= t_sec).min(times.len() - 1);
        let lo = hi.saturating_sub(1);
        let span = (times[hi] - times[lo]).max(1e-6);
        let alpha = ((t_sec - times[lo]) / span).clamp(0.0, 1.0);
        (lo, hi, alpha)
    };
    let (i0, i1, a) = idx;
    let pos = if track.translations.is_empty() {
        fallback_pos
    } else {
        let p0 = track.translations[i0.min(track.translations.len() - 1)];
        let p1 = track.translations[i1.min(track.translations.len() - 1)];
        [
            p0[0] + (p1[0] - p0[0]) * a,
            p0[1] + (p1[1] - p0[1]) * a,
            p0[2] + (p1[2] - p0[2]) * a,
        ]
    };
    let quat = if track.rotations.is_empty() {
        fallback_rot
    } else {
        let q0 = track.rotations[i0.min(track.rotations.len() - 1)];
        let q1 = track.rotations[i1.min(track.rotations.len() - 1)];
        nlerp_quat(q0, q1, a)
    };
    (pos, quat)
}

fn nlerp_quat(a: [f32; 4], b: [f32; 4], t: f32) -> [f32; 4] {
    let dot = a[0] * b[0] + a[1] * b[1] + a[2] * b[2] + a[3] * b[3];
    let sign = if dot < 0.0 { -1.0 } else { 1.0 };
    let r = [
        a[0] + (sign * b[0] - a[0]) * t,
        a[1] + (sign * b[1] - a[1]) * t,
        a[2] + (sign * b[2] - a[2]) * t,
        a[3] + (sign * b[3] - a[3]) * t,
    ];
    let len = (r[0] * r[0] + r[1] * r[1] + r[2] * r[2] + r[3] * r[3]).sqrt();
    if len > 1e-6 {
        r.map(|v| v / len)
    } else {
        a
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::export::psk::tests::read_chunks;
    use crate::ir::IrBone;

    #[test]
    fn writes_valid_psa_chunks_and_samples_keys() {
        let mut skel = IrSkeleton::new();
        skel.add_bone(IrBone::new("Bip01", -1));
        let mut child = IrBone::new("Bip01 Spine", 0);
        child.bind_translation = [0.0, 2.0, 10.0];
        child.bind_rotation = [0.0, 0.1, 0.0, 0.995];
        skel.add_bone(child);

        let mut anim = IrAnimSequence::new("Idle_Rest");
        anim.rate = 10.0;
        anim.num_frames = 3;
        anim.tracks.push(IrBoneTrack {
            bone: 0,
            times: vec![0.0, 0.2],
            rotations: vec![[0.0, 0.0, 0.0, 1.0], [0.0, 0.0, 0.0, 1.0]],
            translations: vec![[1.0, 4.0, 50.0], [3.0, 6.0, 50.0]],
            scales: Vec::new(),
        });

        let bytes = export_psa(&skel, &[anim]).unwrap();
        let chunks = read_chunks(&bytes);
        let ids: Vec<&str> = chunks.iter().map(|c| c.0.as_str()).collect();
        assert_eq!(ids, ["ANIMHEAD", "BONENAMES", "ANIMINFO", "ANIMKEYS"]);
        assert_eq!((chunks[1].1, chunks[1].2), (120, 2));
        assert_eq!((chunks[2].1, chunks[2].2), (168, 1));
        assert_eq!((chunks[3].1, chunks[3].2), (32, 6));

        // Bone 0 ParentIndex must be 0.
        assert_eq!(&chunks[1].3[72..76], &0i32.to_le_bytes());
        assert_eq!(&chunks[1].3[200..204], &0.1f32.to_le_bytes());
        // AnimInfo name and NumRawFrames.
        assert!(chunks[2].3.starts_with(b"Idle_Rest\0"));
        assert_eq!(&chunks[2].3[164..168], &3i32.to_le_bytes());
        // Key 0 (frame 0, bone 0): translation Y mirrored (4.0 -> -4.0).
        let f = |off: usize| f32::from_le_bytes(chunks[3].3[off..off + 4].try_into().unwrap());
        assert!((f(0) - 1.0).abs() < 1e-4 && (f(4) + 4.0).abs() < 1e-4);
        // Key 2 (frame 1, bone 0): halfway interpolated [2.0, -5.0, 50.0].
        assert!((f(64) - 2.0).abs() < 1e-4 && (f(68) + 5.0).abs() < 1e-4);
        // Key 3 (frame 1, bone 1): unkeyed bone falls back to bind translation/rotation.
        assert!((f(96 + 4) + 2.0).abs() < 1e-4 && (f(96 + 16) - 0.1).abs() < 1e-4);
    }

    #[test]
    fn rejects_oversized_key_counts_before_writing() {
        let mut skel = IrSkeleton::new();
        skel.add_bone(IrBone::new("Root", -1));
        skel.add_bone(IrBone::new("Child", 0));
        let mut a = IrAnimSequence::new("A");
        let mut b = IrAnimSequence::new("B");
        a.num_frames = (MAX_CHUNK_ITEMS / 4) as i32;
        b.num_frames = a.num_frames + 1;
        let mut huge = IrAnimSequence::new("Huge");
        huge.rate = 30.0;
        huge.tracks.push(IrBoneTrack {
            bone: 0,
            times: vec![0.0, f32::MAX],
            translations: Vec::new(),
            rotations: Vec::new(),
            scales: Vec::new(),
        });
        for animations in [vec![a, b], vec![huge]] {
            let err = export_psa(&skel, &animations).unwrap_err();
            assert!(err.to_string().contains("16000000 animation keys"), "{err}");
        }
    }

    #[test]
    fn rejects_truncated_name_collisions_but_keeps_ordered_duplicates() {
        let prefix = "a".repeat(63);
        let mut skel = IrSkeleton::new();
        skel.add_bone(IrBone::new(format!("{prefix}1"), -1));
        skel.add_bone(IrBone::new(format!("{prefix}2"), 0));
        let anim = IrAnimSequence::new("Idle");
        assert!(export_psa(&skel, std::slice::from_ref(&anim)).is_err());

        let mut skel = IrSkeleton::new();
        skel.add_bone(IrBone::new("Root", -1));
        skel.add_bone(IrBone::new("Spine", 0));
        skel.add_bone(IrBone::new("Spine", 1));
        let psa = export_psa(&skel, &[anim]).unwrap();
        let (_, animations) = crate::assets::psk::read_psa(&psa, Some(&skel)).unwrap();
        assert_eq!(animations[0].tracks.len(), 3);

        let a = IrAnimSequence::new(format!("{prefix}1"));
        let b = IrAnimSequence::new(format!("{prefix}2"));
        assert!(export_psa(&skel, &[a, b]).is_err());
    }

    #[test]
    fn rejects_duplicate_and_unmapped_tracks_before_losing_motion() {
        let mut skel = IrSkeleton::new();
        skel.add_bone(IrBone::new("Root", -1));
        for (bones, error) in [(vec![0, 0], "multiple tracks"), (vec![1], "missing bone")] {
            let mut anim = IrAnimSequence::new("Jump");
            for bone in bones {
                let mut track = IrBoneTrack::new(bone);
                track.times.push(0.0);
                track.translations.push([1.0, 2.0, 3.0]);
                anim.tracks.push(track);
            }
            let err = export_psa(&skel, &[anim]).unwrap_err();
            assert!(err.to_string().contains(error), "{err}");
        }
    }

    #[test]
    fn rejects_empty_skeleton_or_animations() {
        let skel = IrSkeleton::new();
        assert!(export_psa(&skel, &[]).is_err());
    }
}
