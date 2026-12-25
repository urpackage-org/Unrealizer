// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Local track extraction, sequence slicing, `SpecialVerts` `Bone_weapon`
//! solving, sparse `Lossless` morph residuals, and bind-pose normal recomputation.
//!
//! All stored bone rotations follow Unrealizer's IR convention (`bone == 0`
//! unconjugated, `bone > 0` conjugated; see [`super::procrustes`]).

use crate::ir::mesh::smooth_vertex_normals;
use crate::ir::{
    IrAnimSequence, IrBone, IrBoneTrack, IrCharacter, IrInfluence, IrMorphSequence, IrMorphTarget,
    IrSkeletalMesh,
};

use super::procrustes::{
    enforce_quat_continuity, eval_fk, eval_lbs_mesh, mat3_mul, mat3_mul_vec, mat3_to_quat,
    mat3_transpose, quat_conj, skin_deltas, Mat3, Transform3,
};
use super::ref_fit::RigTransferOutput;
use super::weld::WeldedMesh;
use super::{SkeletalBakePreset, VertexToSkeletalOptions};

/// Assemble the final rigged [`IrCharacter`] from `orig_mesh`, `welded`, and
/// the solved `rig` (updating `rig.skeleton` and `rig.bind_globals` if
/// `Bone_weapon` is added from `orig_mesh.weapon_triangle_frames`).
pub fn build_character(
    orig_mesh: &IrSkeletalMesh,
    welded: &WeldedMesh,
    rig: &mut RigTransferOutput,
    opts: &VertexToSkeletalOptions,
) -> IrCharacter {
    let f_count = welded.frame_count();

    if orig_mesh.weapon_triangle_frames.len() == f_count && f_count > 0 {
        solve_weapon_bone_tracks(orig_mesh, rig);
    }

    let n_bones = rig.skeleton.bones.len();

    // Finalize local bind transforms on `rig.skeleton`.
    for b in 0..n_bones {
        let parent = rig.skeleton.bones[b].parent;
        let (rb, tb) = rig.bind_globals[b];
        let (local_t, local_r) = if parent >= 0 && (parent as usize) < b {
            let (rp, tp) = rig.bind_globals[parent as usize];
            let rt_p = mat3_transpose(&rp);
            (mat3_mul_vec(&rt_p, sub3(tb, tp)), mat3_mul(&rt_p, &rb))
        } else {
            (tb, rb)
        };
        let q_local = mat3_to_quat(&local_r);
        rig.skeleton.bones[b].bind_translation = local_t;
        // Unrealizer's IR convention stores `b == 0` unconjugated and `b > 0` conjugated.
        rig.skeleton.bones[b].bind_rotation = if b > 0 { quat_conj(q_local) } else { q_local };
        rig.skeleton.bones[b].bind_scale = [1.0, 1.0, 1.0];
    }

    // Convert per-frame world bone transforms into parent-relative local tracks.
    let mut local_quats = vec![vec![[0.0f32, 0.0, 0.0, 1.0]; f_count]; n_bones];
    let mut local_trans = vec![vec![[0.0f32; 3]; f_count]; n_bones];

    for b in 0..n_bones {
        let parent = rig.skeleton.bones[b].parent;
        let has_parent = parent >= 0 && (parent as usize) < b;
        let is_weapon = rig.skeleton.bones[b]
            .name
            .eq_ignore_ascii_case("Bone_weapon");
        let bind_t = rig.skeleton.bones[b].bind_translation;
        for f in 0..f_count {
            let (rb, tb) = rig.bone_poses[b][f];
            let (local_t, local_r) = if has_parent {
                let (rp, tp) = rig.bone_poses[parent as usize][f];
                let rt_p = mat3_transpose(&rp);
                // Keep exact per-frame `SpecialVerts` weapon-triangle offset on `Bone_weapon`.
                let t = if opts.rigid_bone_lengths && !is_weapon {
                    bind_t
                } else {
                    mat3_mul_vec(&rt_p, sub3(tb, tp))
                };
                (t, mat3_mul(&rt_p, &rb))
            } else {
                (tb, rb)
            };
            let q_local = mat3_to_quat(&local_r);
            local_trans[b][f] = local_t;
            // Unrealizer's IR convention stores `b == 0` unconjugated and `b > 0` conjugated.
            local_quats[b][f] = if b > 0 { quat_conj(q_local) } else { q_local };
        }
        enforce_quat_continuity(&mut local_quats[b]);
    }

    // Slice into IrAnimSequences matching `orig_mesh.morph_sequences` (or `"All"`).
    let mut animations = Vec::new();
    if orig_mesh.morph_sequences.is_empty() {
        animations.push(slice_sequence(
            "All",
            30.0,
            0,
            f_count,
            &local_quats,
            &local_trans,
        ));
    } else {
        for seq in &orig_mesh.morph_sequences {
            let start = (seq.start_frame as usize).min(f_count);
            let count = (seq.num_frames as usize).min(f_count.saturating_sub(start));
            if count == 0 {
                continue;
            }
            let rate = if seq.rate.is_finite() && seq.rate > 0.001 {
                seq.rate
            } else {
                30.0
            };
            animations.push(slice_sequence(
                &seq.name,
                rate,
                start,
                count,
                &local_quats,
                &local_trans,
            ));
        }
        if animations.is_empty() && f_count > 0 {
            animations.push(slice_sequence(
                "All",
                30.0,
                0,
                f_count,
                &local_quats,
                &local_trans,
            ));
        }
    }

    // Build output IrSkeletalMesh preserving UVs, indices, sections, materials, sockets.
    let mut out_mesh = IrSkeletalMesh::new(orig_mesh.name.clone());
    out_mesh.meters_per_uu = orig_mesh.meters_per_uu;
    out_mesh.legacy_placement = orig_mesh.legacy_placement;
    out_mesh.vertices = orig_mesh
        .vertices
        .iter()
        .enumerate()
        .map(|(wi, v)| {
            let vi = welded.wedge_to_vert[wi];
            let mut out_v = v.clone();
            out_v.position = rig.bind_positions[vi];
            out_v.influences = rig.weights[vi]
                .iter()
                .map(|&(bone, weight)| IrInfluence {
                    bone: bone as u32,
                    weight,
                })
                .collect();
            out_v
        })
        .collect();
    out_mesh.indices = orig_mesh.indices.clone();
    out_mesh.sections = orig_mesh.sections.clone();
    out_mesh.materials = orig_mesh.materials.clone();
    out_mesh.sockets = orig_mesh.sockets.clone();
    out_mesh.skeleton = rig.skeleton.clone();

    // Unconditionally recompute smooth normals on the upright bind surface.
    let normals = smooth_vertex_normals(&out_mesh);
    for (v, n) in out_mesh.vertices.iter_mut().zip(normals) {
        v.normal = n;
    }

    // Lossless preset: glTF 2.0 defines frame 0 as morph weight 0 (the bind mesh
    // posed by frame 0's skeletal tracks), and frames `1..F-1` as dense morph
    // targets (`frame_1..frame_{F-1}`). If frame 0 exceeds `residual_threshold_uu`
    // (e.g. from SSDR bind-position averaging across squished frames), absorb
    // frame 0's pre-skinning residual into `out_mesh.vertices` first, then emit
    // dense pre-skinning `frame_1..frame_{F-1}` when any later frame exceeds it.
    if opts.preset == SkeletalBakePreset::Lossless && f_count > 0 {
        let bind_g = eval_fk(&out_mesh.skeleton, None);
        let w_count = out_mesh.vertices.len();

        let locals_0: Vec<([f32; 4], [f32; 3])> = (0..n_bones)
            .map(|b| (local_quats[b][0], local_trans[b][0]))
            .collect();
        let pose_0 = eval_fk(&out_mesh.skeleton, Some(&locals_0));
        let skin_d_0 = skin_deltas(&bind_g, &pose_0);
        let lbs_0 = eval_lbs_mesh(&out_mesh, &bind_g, &pose_0);
        let max_err_0 = lbs_0
            .iter()
            .enumerate()
            .map(|(wi, &lbs_p)| {
                let src_p = welded.frames[0][welded.wedge_to_vert[wi]];
                let d = sub3(src_p, lbs_p);
                (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt()
            })
            .fold(0.0f32, f32::max);
        if max_err_0 > opts.residual_threshold_uu {
            for (wi, &lbs_p) in lbs_0.iter().enumerate() {
                let src_p = welded.frames[0][welded.wedge_to_vert[wi]];
                let d_post = sub3(src_p, lbs_p);
                let delta0 =
                    solve_pre_skinning_delta(&out_mesh.vertices[wi].influences, &skin_d_0, d_post);
                out_mesh.vertices[wi].position[0] += delta0[0];
                out_mesh.vertices[wi].position[1] += delta0[1];
                out_mesh.vertices[wi].position[2] += delta0[2];
            }
            let normals = smooth_vertex_normals(&out_mesh);
            for (v, n) in out_mesh.vertices.iter_mut().zip(normals) {
                v.normal = n;
            }
        }

        if f_count > 1 {
            let mut dense_targets = Vec::with_capacity(f_count - 1);
            let mut any_residual = false;
            for f in 1..f_count {
                let locals_f: Vec<([f32; 4], [f32; 3])> = (0..n_bones)
                    .map(|b| (local_quats[b][f], local_trans[b][f]))
                    .collect();
                let pose_g = eval_fk(&out_mesh.skeleton, Some(&locals_f));
                let skin_d = skin_deltas(&bind_g, &pose_g);
                let lbs_w = eval_lbs_mesh(&out_mesh, &bind_g, &pose_g);

                let mut max_err = 0.0f32;
                let mut d_post = Vec::with_capacity(w_count);
                for (wi, &lbs_p) in lbs_w.iter().enumerate() {
                    let src_p = welded.frames[f][welded.wedge_to_vert[wi]];
                    let d = sub3(src_p, lbs_p);
                    let e = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt();
                    if e > max_err {
                        max_err = e;
                    }
                    d_post.push(d);
                }
                let deltas = if max_err > opts.residual_threshold_uu {
                    any_residual = true;
                    out_mesh
                        .vertices
                        .iter()
                        .zip(d_post)
                        .map(|(v, d)| solve_pre_skinning_delta(&v.influences, &skin_d, d))
                        .collect()
                } else {
                    vec![[0.0f32; 3]; w_count]
                };
                dense_targets.push(IrMorphTarget {
                    name: format!("frame_{f}"),
                    position_deltas: deltas,
                });
            }
            if any_residual {
                out_mesh.morph_targets = dense_targets;
                out_mesh.morph_sequences = if orig_mesh.morph_sequences.is_empty() {
                    vec![IrMorphSequence {
                        name: "All".into(),
                        start_frame: 0,
                        num_frames: f_count as u32,
                        rate: 30.0,
                    }]
                } else {
                    orig_mesh.morph_sequences.clone()
                };
            }
        }
    }

    let mut character = IrCharacter::new(orig_mesh.name.clone());
    character.skeleton = rig.skeleton.clone();
    character.mesh = out_mesh;
    character.animations = animations;
    character.sync_mesh_skeleton();
    character
}

fn slice_sequence(
    name: &str,
    rate: f32,
    start: usize,
    count: usize,
    local_quats: &[Vec<[f32; 4]>],
    local_trans: &[Vec<[f32; 3]>],
) -> IrAnimSequence {
    let n_bones = local_quats.len();
    let end = start + count;
    let times: Vec<f32> = (0..count).map(|k| k as f32 / rate).collect();
    let mut tracks = Vec::with_capacity(n_bones);
    for b in 0..n_bones {
        let mut rots = local_quats[b][start..end].to_vec();
        enforce_quat_continuity(&mut rots);
        let trans = local_trans[b][start..end].to_vec();
        tracks.push(IrBoneTrack {
            bone: b,
            times: times.clone(),
            rotations: rots,
            translations: trans,
            scales: Vec::new(),
        });
    }
    IrAnimSequence {
        name: name.to_string(),
        rate,
        num_frames: count as i32,
        tracks,
        notifies: Vec::new(),
        curves: Vec::new(),
    }
}

/// Solve `Bone_weapon` world transforms directly from per-frame UE1
/// `SpecialVerts` `[v0, v1, v2]` (`v0 -> v1` forward +X, `v2 -> v0` up +Z).
fn solve_weapon_bone_tracks(orig_mesh: &IrSkeletalMesh, rig: &mut RigTransferOutput) {
    let f_count = orig_mesh.weapon_triangle_frames.len();
    let existing = rig
        .skeleton
        .bones
        .iter()
        .position(|b| b.name.eq_ignore_ascii_case("Bone_weapon"));

    let wb = match existing {
        Some(idx) => idx,
        None => {
            let hand_idx = [
                "Bip01 R Hand",
                "Bip01 R Forearm",
                "RightHand",
                "hand_r",
                "R_Hand",
            ]
            .iter()
            .find_map(|name| {
                rig.skeleton
                    .bones
                    .iter()
                    .position(|b| b.name.eq_ignore_ascii_case(name))
            })
            .unwrap_or(0);
            let idx = rig.skeleton.bones.len();
            rig.skeleton
                .add_bone(IrBone::new("Bone_weapon", hand_idx as i32));
            let parent_bind = rig.bind_globals[hand_idx];
            rig.bind_globals.push(parent_bind);
            rig.bone_poses.push(rig.bone_poses[hand_idx].clone());
            let p_side = rig.bone_side[hand_idx];
            rig.bone_side.push(p_side);
            rig.skin_allowed.push(false);
            for row in &mut rig.bone_dist {
                let d = row[hand_idx] + 1;
                row.push(d);
            }
            let mut new_row = Vec::with_capacity(idx + 1);
            for row in rig.bone_dist.iter().take(idx) {
                new_row.push(row[idx]);
            }
            new_row.push(0);
            rig.bone_dist.push(new_row);
            idx
        }
    };

    let mut last_rotation = None;
    for (f, tri) in orig_mesh.weapon_triangle_frames.iter().enumerate() {
        if let Some(xf) = weapon_frame_from_tri(*tri) {
            last_rotation = Some(xf.0);
            rig.bone_poses[wb][f] = xf;
        } else if tri[0].iter().all(|x| x.is_finite()) {
            let pose = &mut rig.bone_poses[wb][f];
            *pose = (last_rotation.unwrap_or(pose.0), tri[0]);
        }
    }
    if rig.bind_frame < f_count {
        rig.bind_globals[wb] = rig.bone_poses[wb][rig.bind_frame];
    }
}

fn weapon_frame_from_tri(tri: [[f32; 3]; 3]) -> Option<Transform3> {
    let [v0, v1, v2] = tri;
    let x = norm3(sub3(v1, v0))?;
    let z_hint = norm3(sub3(v0, v2))?;
    let y = norm3(cross3(z_hint, x))?;
    let z = cross3(x, y);
    let r: Mat3 = [[x[0], y[0], z[0]], [x[1], y[1], z[1]], [x[2], y[2], z[2]]];
    Some((r, v0))
}

fn norm3(v: [f32; 3]) -> Option<[f32; 3]> {
    let l = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    (l.is_finite() && l > 1e-6).then_some([v[0] / l, v[1] / l, v[2] / l])
}

fn cross3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn sub3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

/// Invert the blended LBS rotation matrix `A = sum_b w_b * R_b` so glTF 2.0
/// pre-skinning morph targets (`LBS(P_bind + delta_pre)`) match `P_src` exactly.
fn solve_pre_skinning_delta(
    influences: &[IrInfluence],
    skin_d: &[Transform3],
    d_post: [f32; 3],
) -> [f32; 3] {
    let mut a = [[0.0f64; 3]; 3];
    let mut wsum = 0.0f64;
    for inf in influences {
        if inf.weight > 0.0 {
            if let Some(&(rd, _)) = skin_d.get(inf.bone as usize) {
                let w = inf.weight as f64;
                for r in 0..3 {
                    for c in 0..3 {
                        a[r][c] += w * rd[r][c] as f64;
                    }
                }
                wsum += w;
            }
        }
    }
    if wsum <= 1e-6 {
        return d_post;
    }
    let inv_w = 1.0 / wsum;
    for row in &mut a {
        for entry in row {
            *entry *= inv_w;
        }
    }

    let c00 = a[1][1] * a[2][2] - a[1][2] * a[2][1];
    let c01 = -(a[1][0] * a[2][2] - a[1][2] * a[2][0]);
    let c02 = a[1][0] * a[2][1] - a[1][1] * a[2][0];
    let det = a[0][0] * c00 + a[0][1] * c01 + a[0][2] * c02;
    if !det.is_finite() || det.abs() < 1e-6 {
        return d_post;
    }

    let c10 = -(a[0][1] * a[2][2] - a[0][2] * a[2][1]);
    let c11 = a[0][0] * a[2][2] - a[0][2] * a[2][0];
    let c12 = -(a[0][0] * a[2][1] - a[0][1] * a[2][0]);
    let c20 = a[0][1] * a[1][2] - a[0][2] * a[1][1];
    let c21 = -(a[0][0] * a[1][2] - a[0][2] * a[1][0]);
    let c22 = a[0][0] * a[1][1] - a[0][1] * a[1][0];

    let inv_det = 1.0 / det;
    let dx = d_post[0] as f64;
    let dy = d_post[1] as f64;
    let dz = d_post[2] as f64;
    let out = [
        ((c00 * dx + c10 * dy + c20 * dz) * inv_det) as f32,
        ((c01 * dx + c11 * dy + c21 * dz) * inv_det) as f32,
        ((c02 * dx + c12 * dy + c22 * dz) * inv_det) as f32,
    ];
    if out[0].is_finite() && out[1].is_finite() && out[2].is_finite() {
        out
    } else {
        d_post
    }
}
