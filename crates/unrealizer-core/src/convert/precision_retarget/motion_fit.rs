// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Mode B2: Surface/landmark-guided motion retargeting under strict constant
//! target bone lengths, automatic swing-twist distribution onto roll/twist
//! bones, and universal Horn weapon-grip basis solving.

use std::collections::HashSet;

use crate::convert::vertex_to_skeletal::procrustes::{
    enforce_quat_continuity, fit_rotation_horn_pinned, fit_similarity_horn_opt, mat3_mul,
    mat3_mul_vec, mat3_to_quat, mat3_transpose, quat_conj, quat_mul, quat_normalize, quat_to_mat3,
    Mat3, Transform3, MAT3_IDENTITY, QUAT_IDENTITY,
};
use crate::ir::{IrAnimSequence, IrBoneTrack, IrSkeleton};
use crate::mixer::rig::CanonicalBone;

use super::collapse::{build_collapse_map, extract_spine_chain, sides_compatible, TwistRole};
use super::convention::{
    decompose_swing_twist, eval_world_bind_transforms, eval_world_frame_transforms,
    eval_world_transforms_with_locals, local_to_stored_quat, quat_angle_deg, quat_from_axis_angle,
    quat_slerp, safe_topo_order, stored_to_local_quat, swing_rotation_mat3, vec3_add, vec3_cross,
    vec3_dist, vec3_dot, vec3_len, vec3_normalize, vec3_scale, vec3_sub, SkeletonConvention,
};

/// Options controlling Mode B2 precision motion retargeting.
#[derive(Debug, Clone)]
pub struct MotionFitOptions {
    /// Fraction `[0.0, 1.0]` of distal axial twist routed onto `*Roll*`/`*Twist*`
    /// bones (default `0.5`).
    pub distribute_twist_ratio: f32,
    /// When true, smoothly distributes endpoint seam error so looping clips
    /// close to `0.0°` between last and first keyframes.
    pub enforce_loop_closure: bool,
    /// Rotation storage convention of the returned [`IrAnimSequence`].
    pub target_convention: SkeletonConvention,
}

impl Default for MotionFitOptions {
    fn default() -> Self {
        Self {
            distribute_twist_ratio: 0.5,
            enforce_loop_closure: false,
            target_convention: SkeletonConvention::LegacyUnreal,
        }
    }
}

/// Retarget `src_anim` (defined on `src_skel` under `src_conv`) onto `dst_skel`
/// (whose bind pose is stored under `dst_conv`), keeping every non-root target
/// bone at its exact constant bind translation, solving joint rotations via
/// pinned-joint Horn fitting, and distributing axial twist onto roll bones.
pub fn retarget_animation_precision(
    src_skel: &IrSkeleton,
    src_conv: SkeletonConvention,
    src_anim: &IrAnimSequence,
    dst_skel: &IrSkeleton,
    dst_conv: SkeletonConvention,
    opts: &MotionFitOptions,
) -> IrAnimSequence {
    const MAX_RETARGET_BONE_FRAMES: usize = 4_000_000;
    let n_dst = dst_skel.bones.len();
    let rate = if src_anim.rate.is_finite() && src_anim.rate > 1e-3 {
        src_anim.rate
    } else {
        30.0
    };
    let n_frames = if src_anim.num_frames > 0 {
        src_anim.num_frames as usize
    } else {
        src_anim
            .tracks
            .iter()
            .map(|t| t.rotations.len().max(t.translations.len()))
            .max()
            .unwrap_or(1)
            .max(1)
    };

    let within_cap = n_dst
        .checked_mul(n_frames)
        .is_some_and(|cells| cells <= MAX_RETARGET_BONE_FRAMES);
    if n_dst == 0 || src_skel.bones.is_empty() || !within_cap {
        return IrAnimSequence {
            name: src_anim.name.clone(),
            rate,
            num_frames: if within_cap { n_frames as i32 } else { 0 },
            tracks: Vec::new(),
            notifies: src_anim.notifies.clone(),
            curves: Vec::new(),
        };
    }

    let collapse = build_collapse_map(src_skel, dst_skel);
    let src_bind = eval_world_bind_transforms(src_skel, src_conv);
    let dst_bind = eval_world_bind_transforms(dst_skel, dst_conv);
    let (dst_order, dst_parents) = safe_topo_order(dst_skel);
    let dst_children = dst_skel.child_indices();

    let animated_src_bones: HashSet<usize> = src_anim
        .tracks
        .iter()
        .filter(|tr| has_non_constant_rotation(tr))
        .map(|tr| tr.bone)
        .collect();

    // Determine source bone correspondence per target bone.
    let mut pair_for_dst: Vec<Option<usize>> = vec![None; n_dst];
    for (db, slot) in pair_for_dst.iter_mut().enumerate() {
        if collapse.dst_twist[db].is_some() {
            // If source also has an exact matching roll bone that actually animates,
            // pair directly; otherwise leave `None` so twist distribution drives it.
            let d_name = dst_skel.bones[db].name.trim();
            if let Some(sb) = src_skel.bones.iter().position(|b| {
                b.name.trim().eq_ignore_ascii_case(d_name)
                    && sides_compatible(
                        collapse.src_side[b_idx_of(src_skel, &b.name)],
                        collapse.dst_side[db],
                    )
            }) {
                if opts.distribute_twist_ratio <= 1e-6 || animated_src_bones.contains(&sb) {
                    *slot = Some(sb);
                }
            }
            continue;
        }

        if let Some(c) = collapse.dst_canonical[db] {
            if let Some(&sb) = collapse.src_rig.landmarks.get(&c) {
                if sides_compatible(collapse.src_side[sb], collapse.dst_side[db]) {
                    *slot = Some(sb);
                    continue;
                }
            }
        }

        let d_name = dst_skel.bones[db].name.trim();
        if let Some(sb) = src_skel.bones.iter().position(|b| {
            b.name.trim().eq_ignore_ascii_case(d_name)
                && sides_compatible(
                    collapse.src_side[b_idx_of(src_skel, &b.name)],
                    collapse.dst_side[db],
                )
        }) {
            if collapse.src_canonical[sb].is_none() || collapse.dst_canonical[db].is_none() {
                *slot = Some(sb);
            }
        }
    }

    // Global source-to-target bind similarity alignment (absorbs X/Y/Z-up, yaw, scale).
    let (s_align, r_align) = solve_bind_similarity(&src_bind, &dst_bind, &collapse, &pair_for_dst);
    let disp_scale = compute_leg_disp_scale(&src_bind, &dst_bind, &r_align, s_align, &collapse);

    // Precompute rest-aligned basis conjugation `C[db]` so rest-angle differences
    // (e.g. A-pose vs T-pose) are removed while preserving axial twist.
    let mut s_rest_for_dst = vec![MAT3_IDENTITY; n_dst];
    let mut c_mat = vec![MAT3_IDENTITY; n_dst];
    for &db in &dst_order {
        let Some(sb) = pair_for_dst[db] else {
            if let Some(p) = dst_parents[db] {
                s_rest_for_dst[db] = s_rest_for_dst[p];
            }
            continue;
        };

        let s_rest = solve_rest_swing_for_bone(
            db,
            sb,
            &src_bind,
            &dst_bind,
            &r_align,
            &collapse,
            &dst_children,
            &pair_for_dst,
        )
        .unwrap_or_else(|| {
            dst_parents[db]
                .map(|p| s_rest_for_dst[p])
                .unwrap_or(MAT3_IDENTITY)
        });

        s_rest_for_dst[db] = s_rest;
        let b_s_aligned = mat3_mul(&s_rest, &mat3_mul(&r_align, &src_bind[sb].0));
        c_mat[db] = mat3_mul(&mat3_transpose(&b_s_aligned), &dst_bind[db].0);
    }

    let dst_bind_local_q: Vec<[f32; 4]> = (0..n_dst)
        .map(|b| stored_to_local_quat(dst_skel.bones[b].bind_rotation, b, dst_conv))
        .collect();
    let dst_bind_local_t: Vec<[f32; 3]> =
        dst_skel.bones.iter().map(|b| b.bind_translation).collect();

    let pelvis_pair: Option<(usize, usize)> = collapse
        .dst_rig
        .landmarks
        .get(&CanonicalBone::Pelvis)
        .copied()
        .and_then(|dp| pair_for_dst[dp].map(|sp| (dp, sp)))
        .or_else(|| pair_for_dst.first().and_then(|o| o.map(|sp| (0, sp))));

    let dst_spine_chain = extract_spine_chain(dst_skel, &collapse, true);
    let mut spine_pos_of_dst: Vec<Option<usize>> = vec![None; n_dst];
    for (idx, &db) in dst_spine_chain.iter().enumerate() {
        spine_pos_of_dst[db] = Some(idx);
    }
    let src_pelv_idx = collapse
        .src_rig
        .landmarks
        .get(&CanonicalBone::Pelvis)
        .copied();
    // A one-bone spine only has `Spine`; falling straight back to the pelvis
    // would make the torso's relative rotation identity.
    let src_chest_idx = collapse
        .src_rig
        .landmarks
        .get(&CanonicalBone::Chest)
        .or_else(|| collapse.src_rig.landmarks.get(&CanonicalBone::Spine))
        .copied()
        .or(src_pelv_idx);
    let src_neck_idx = collapse
        .src_rig
        .landmarks
        .get(&CanonicalBone::Neck)
        .copied();
    let src_head_idx = collapse
        .src_rig
        .landmarks
        .get(&CanonicalBone::Head)
        .copied();

    // Detect deeply hunched forward chests (e.g. UT3 `Krall` whose `Chest -> Neck`
    // vector already pitches forward > 25° in bind pose) so large upright human chest
    // yaw/pitch deltas don't swing the neck and shoulders ~15 UU sideways off midline.
    let chest_hunch_blend = match (
        collapse
            .dst_rig
            .landmarks
            .get(&CanonicalBone::Chest)
            .copied(),
        collapse
            .dst_rig
            .landmarks
            .get(&CanonicalBone::Neck)
            .copied(),
    ) {
        (Some(dc), Some(dn)) => {
            let d = vec3_sub(dst_bind[dn].1, dst_bind[dc].1);
            let len = vec3_len(d);
            if len > 1e-3 {
                let fwd_ratio = (d[0] / len).clamp(0.0, 1.0);
                ((fwd_ratio - 0.35) / 0.35).clamp(0.0, 1.0)
            } else {
                0.0
            }
        }
        _ => 0.0,
    };

    // Detect unpaired intermediate digitigrade leg hock/cannon bones (`Calf -> hock -> Foot`,
    // e.g. UT3 `b_LeftLegCannon`/`b_RightLegCannon`) so knee flexion splits smoothly between
    // Calf and Hock instead of driving the backwards shin up into the torso.
    let mut hock_info_for_dst: Vec<Option<(usize, usize)>> = vec![None; n_dst]; // (calf_b, foot_b) on hock bone
    let mut hock_child_for_calf: Vec<Option<(usize, usize)>> = vec![None; n_dst]; // (hock_b, foot_b) on calf bone
    for (calf_canon, foot_canon) in [
        (CanonicalBone::LeftCalf, CanonicalBone::LeftFoot),
        (CanonicalBone::RightCalf, CanonicalBone::RightFoot),
    ] {
        if let (Some(&calf_b), Some(&foot_b)) = (
            collapse.dst_rig.landmarks.get(&calf_canon),
            collapse.dst_rig.landmarks.get(&foot_canon),
        ) {
            if let Some(hock_b) = dst_parents[foot_b] {
                if hock_b != calf_b
                    && dst_parents[hock_b] == Some(calf_b)
                    && pair_for_dst[hock_b].is_none()
                    && collapse.dst_canonical[hock_b].is_none()
                    && collapse.dst_twist[hock_b].is_none()
                {
                    hock_info_for_dst[hock_b] = Some((calf_b, foot_b));
                    hock_child_for_calf[calf_b] = Some((hock_b, foot_b));
                }
            }
        }
    }

    let mut track_rots = vec![vec![QUAT_IDENTITY; n_frames]; n_dst];
    let mut track_trans = vec![vec![[0.0f32; 3]; n_frames]; n_dst];
    let twist_ratio = opts.distribute_twist_ratio.clamp(0.0, 1.0);

    for f in 0..n_frames {
        let src_pose = eval_world_frame_transforms(src_skel, src_anim, f, src_conv);
        let mut dst_pose = dst_bind.clone();
        let mut local_q = dst_bind_local_q.clone();
        let mut local_t = dst_bind_local_t.clone();

        let src_world_delta = |sb: usize| -> Mat3 {
            let bw = mat3_mul(&r_align, &src_bind[sb].0);
            let pw = mat3_mul(&r_align, &src_pose[sb].0);
            mat3_mul(&pw, &mat3_transpose(&bw))
        };

        // Precompute smooth torso twist/lean delta across the target spine chain so
        // multi-bone spines share curvature smoothly instead of snapping at Chest.
        let spine_world_deltas: Option<(Mat3, [f32; 4])> = match (src_pelv_idx, src_chest_idx) {
            (Some(sp), Some(sc)) => {
                let r_pelv = src_world_delta(sp);
                let r_chest = src_world_delta(sc);
                let r_rel = mat3_mul(&r_chest, &mat3_transpose(&r_pelv));
                let mut q_rel = mat3_to_quat(&r_rel);
                if q_rel[3] < 0.0 {
                    q_rel = [-q_rel[0], -q_rel[1], -q_rel[2], -q_rel[3]];
                }
                if chest_hunch_blend > 1e-4 {
                    // Preserve hunched chest elevation & keep shoulders/neck near midline.
                    q_rel = quat_slerp(QUAT_IDENTITY, q_rel, 1.0 - 0.55 * chest_hunch_blend);
                }
                Some((r_pelv, q_rel))
            }
            _ => None,
        };

        for &db in &dst_order {
            let t_pin = if let Some(p) = dst_parents[db] {
                vec3_add(dst_pose[p].1, mat3_mul_vec(&dst_pose[p].0, local_t[db]))
            } else {
                dst_bind[db].1
            };

            if let (Some(sp_i), Some((r_pelv, q_rel))) = (spine_pos_of_dst[db], spine_world_deltas)
            {
                let u = (sp_i + 1) as f32 / dst_spine_chain.len().max(1) as f32;
                let r_step = quat_to_mat3(quat_slerp(QUAT_IDENTITY, q_rel, u));
                let r_world = mat3_mul(&r_step, &mat3_mul(&r_pelv, &dst_bind[db].0));
                let r_loc = if let Some(p) = dst_parents[db] {
                    mat3_mul(&mat3_transpose(&dst_pose[p].0), &r_world)
                } else {
                    r_world
                };
                local_q[db] = mat3_to_quat(&r_loc);
                dst_pose[db] = (r_world, t_pin);
                continue;
            }

            if let Some((calf_b, foot_b)) = hock_info_for_dst[db] {
                if let (Some(src_calf), Some(src_foot)) =
                    (pair_for_dst[calf_b], pair_for_dst[foot_b])
                {
                    let d_bind = vec3_sub(dst_bind[foot_b].1, dst_bind[db].1);
                    let len_d = vec3_len(d_bind);
                    let target_dir = vec3_normalize(mat3_mul_vec(
                        &r_align,
                        vec3_sub(src_pose[src_foot].1, src_pose[src_calf].1),
                    ));
                    let r_delta_calf = src_world_delta(src_calf);
                    let r_prior = mat3_mul(&r_delta_calf, &dst_bind[db].0);
                    if let (Some(u_bind), Some(u_tgt)) = (vec3_normalize(d_bind), target_dir) {
                        if len_d > 1e-4 {
                            let cur_dir = mat3_mul_vec(
                                &dst_pose[calf_b].0,
                                mat3_mul_vec(&mat3_transpose(&dst_bind[calf_b].0), u_bind),
                            );
                            let r_world = mat3_mul(
                                &swing_rotation_mat3(cur_dir, u_tgt),
                                &mat3_mul(
                                    &dst_pose[calf_b].0,
                                    &mat3_mul(
                                        &mat3_transpose(&dst_bind[calf_b].0),
                                        &dst_bind[db].0,
                                    ),
                                ),
                            );
                            let mut q_p = mat3_to_quat(&r_prior);
                            let mut q_w = mat3_to_quat(&r_world);
                            if crate::convert::vertex_to_skeletal::procrustes::quat_dot(q_p, q_w)
                                < 0.0
                            {
                                q_w = [-q_w[0], -q_w[1], -q_w[2], -q_w[3]];
                            }
                            let _ = &mut q_p;
                            let r_blend = quat_to_mat3(quat_slerp(q_p, q_w, 0.70));
                            let r_loc = if let Some(p) = dst_parents[db] {
                                mat3_mul(&mat3_transpose(&dst_pose[p].0), &r_blend)
                            } else {
                                r_blend
                            };
                            local_q[db] = mat3_to_quat(&r_loc);
                            dst_pose[db] = (r_blend, t_pin);
                            continue;
                        }
                    }
                }
            }

            if let Some(sb) = pair_for_dst[db] {
                if let Some((_hock_b, _foot_b)) = hock_child_for_calf[db] {
                    // On digitigrade rigs (`Calf -> LegCannon -> Foot`), split source knee
                    // flexion (`Thigh -> Calf`) softly on Calf (~45%) so the backward shin
                    // never swings up into the torso, leaving `LegCannon` to extend to Foot.
                    let thigh_world_delta = dst_parents[db]
                        .and_then(|tp| pair_for_dst[tp])
                        .map(&src_world_delta)
                        .unwrap_or(MAT3_IDENTITY);
                    let r_calf_full = src_world_delta(sb);
                    let r_rel = mat3_mul(&r_calf_full, &mat3_transpose(&thigh_world_delta));
                    let mut q_rel = mat3_to_quat(&r_rel);
                    if q_rel[3] < 0.0 {
                        q_rel = [-q_rel[0], -q_rel[1], -q_rel[2], -q_rel[3]];
                    }
                    let r_half = mat3_mul(
                        &quat_to_mat3(quat_slerp(QUAT_IDENTITY, q_rel, 0.45)),
                        &thigh_world_delta,
                    );
                    let r_world = mat3_mul(&r_half, &dst_bind[db].0);
                    let r_loc = if let Some(p) = dst_parents[db] {
                        mat3_mul(&mat3_transpose(&dst_pose[p].0), &r_world)
                    } else {
                        r_world
                    };
                    local_q[db] = mat3_to_quat(&r_loc);
                    dst_pose[db] = (r_world, t_pin);
                    continue;
                }

                // Pelvis, Neck, Head, and Clavicles preserve each rig's natural posture
                // curvature via bind-relative world deltas instead of snapping hunched rigs.
                if matches!(
                    collapse.dst_canonical[db],
                    Some(
                        CanonicalBone::Pelvis
                            | CanonicalBone::Spine
                            | CanonicalBone::Chest
                            | CanonicalBone::Neck
                            | CanonicalBone::Head
                            | CanonicalBone::LeftClavicle
                            | CanonicalBone::RightClavicle
                    )
                ) {
                    let mut r_delta = src_world_delta(sb);
                    if collapse.dst_canonical[db] == Some(CanonicalBone::Neck) {
                        if let (Some((_, q_rel)), Some(sp), Some(sh)) =
                            (spine_world_deltas, src_pelv_idx, src_head_idx)
                        {
                            let r_chest_actual =
                                mat3_mul(&quat_to_mat3(q_rel), &src_world_delta(sp));
                            let r_head = src_world_delta(sh);
                            let q_c = mat3_to_quat(&r_chest_actual);
                            let q_n = mat3_to_quat(&r_delta);
                            let q_h = mat3_to_quat(&r_head);
                            let mut q_mid = quat_slerp(q_c, q_h, 0.45);
                            if crate::convert::vertex_to_skeletal::procrustes::quat_dot(q_n, q_mid)
                                < 0.0
                            {
                                q_mid = [-q_mid[0], -q_mid[1], -q_mid[2], -q_mid[3]];
                            }
                            let mix = if quat_angle_deg(q_n, q_h) > 35.0 || chest_hunch_blend > 0.1
                            {
                                0.65
                            } else {
                                0.25
                            };
                            r_delta = quat_to_mat3(quat_slerp(q_n, q_mid, mix));
                        }
                        let _ = src_neck_idx;
                    } else if matches!(
                        collapse.dst_canonical[db],
                        Some(CanonicalBone::LeftClavicle | CanonicalBone::RightClavicle)
                    ) && chest_hunch_blend > 1e-4
                    {
                        if let Some((r_pelv, q_rel)) = spine_world_deltas {
                            let r_chest_actual = mat3_mul(&quat_to_mat3(q_rel), &r_pelv);
                            let r_clav_rel = mat3_mul(
                                &r_delta,
                                &mat3_transpose(&src_world_delta(src_chest_idx.unwrap_or(sb))),
                            );
                            r_delta = mat3_mul(&r_clav_rel, &r_chest_actual);
                        }
                    }
                    let r_world = mat3_mul(&r_delta, &dst_bind[db].0);
                    let r_loc = if let Some(p) = dst_parents[db] {
                        mat3_mul(&mat3_transpose(&dst_pose[p].0), &r_world)
                    } else {
                        r_world
                    };
                    local_q[db] = mat3_to_quat(&r_loc);
                    dst_pose[db] = (r_world, t_pin);
                    continue;
                }

                let w_basis_des = mat3_mul(&mat3_mul(&r_align, &src_pose[sb].0), &c_mat[db]);
                let mut fit_src = Vec::new();
                let mut fit_dst = Vec::new();
                let mut fit_w = Vec::new();
                let mut max_child_len = 0.0f32;
                let mut has_primary_aim = false;

                let is_hub = matches!(
                    collapse.dst_canonical[db],
                    Some(CanonicalBone::Pelvis | CanonicalBone::Chest)
                );

                for (dc, sc) in collect_aim_descendants(db, &dst_children, &collapse, &pair_for_dst)
                {
                    let d_dst_bind = vec3_sub(dst_bind[dc].1, dst_bind[db].1);
                    let len_dst = vec3_len(d_dst_bind);
                    if len_dst <= 1e-4 {
                        continue;
                    }
                    let d_src_w = mat3_mul_vec(&r_align, vec3_sub(src_pose[sc].1, src_pose[sb].1));
                    let Some(u_src) = vec3_normalize(d_src_w) else {
                        continue;
                    };
                    let w_child = if is_hub
                        && matches!(
                            collapse.dst_canonical[dc],
                            Some(CanonicalBone::LeftClavicle | CanonicalBone::RightClavicle)
                        ) {
                        0.5
                    } else if is_hub {
                        1.0
                    } else {
                        has_primary_aim = true;
                        4.0
                    };
                    max_child_len = max_child_len.max(len_dst);
                    fit_src.push(dst_bind[dc].1);
                    fit_dst.push(vec3_add(t_pin, vec3_scale(u_src, len_dst)));
                    fit_w.push(w_child);
                }

                // Add orthonormal frame points from `w_basis_des` to constrain axial twist
                // and full 3-DOF orientation on leaves (`Hand`, `Head`, `Foot`) and hubs.
                let radius = (max_child_len * 0.5).max(5.0);
                let w_basis = if has_primary_aim { 1.0 } else { 4.0 };
                for (k, d_row_k) in dst_bind[db].0.iter().enumerate() {
                    let _ = d_row_k;
                    let b_col = [
                        dst_bind[db].0[0][k],
                        dst_bind[db].0[1][k],
                        dst_bind[db].0[2][k],
                    ];
                    let d_col = [w_basis_des[0][k], w_basis_des[1][k], w_basis_des[2][k]];
                    fit_src.push(vec3_add(dst_bind[db].1, vec3_scale(b_col, radius)));
                    fit_dst.push(vec3_add(t_pin, vec3_scale(d_col, radius)));
                    fit_w.push(w_basis);
                }

                let prior_skin = mat3_mul(&w_basis_des, &mat3_transpose(&dst_bind[db].0));
                let r_skin = fit_rotation_horn_pinned(
                    &fit_src,
                    &fit_dst,
                    &fit_w,
                    dst_bind[db].1,
                    t_pin,
                    Some((&prior_skin, 1e-4)),
                );
                let r_world = mat3_mul(&r_skin, &dst_bind[db].0);
                let r_loc = if let Some(p) = dst_parents[db] {
                    mat3_mul(&mat3_transpose(&dst_pose[p].0), &r_world)
                } else {
                    r_world
                };
                local_q[db] = mat3_to_quat(&r_loc);
                dst_pose[db] = (r_world, t_pin);
            } else {
                let r_loc = quat_to_mat3(local_q[db]);
                let r_world = if let Some(p) = dst_parents[db] {
                    mat3_mul(&dst_pose[p].0, &r_loc)
                } else {
                    r_loc
                };
                dst_pose[db] = (r_world, t_pin);
            }
        }

        // Apply pelvis displacement strictly onto the root bone so every non-root
        // bone keeps constant bind translation.
        if let Some((dp, sp)) = pelvis_pair {
            let src_disp = mat3_mul_vec(&r_align, vec3_sub(src_pose[sp].1, src_bind[sp].1));
            let want_pelv = vec3_add(dst_bind[dp].1, vec3_scale(src_disp, disp_scale));
            let shift = vec3_sub(want_pelv, dst_pose[dp].1);
            let mut root = dp;
            while let Some(p) = dst_parents[root] {
                root = p;
            }
            local_t[root] = vec3_add(local_t[root], shift);
            for &b in &dst_order {
                if b == root || is_descendant_of(b, root, &dst_parents) {
                    dst_pose[b].1 = vec3_add(dst_pose[b].1, shift);
                }
            }
        }

        // Distribute axial twist onto `*Roll*` / `*Twist*` helper bones while
        // preserving exact distal world transforms.
        if twist_ratio > 1e-6 {
            distribute_frame_twist(
                dst_skel,
                &dst_order,
                &dst_parents,
                &dst_children,
                &dst_bind,
                &dst_bind_local_q,
                &collapse,
                &pair_for_dst,
                twist_ratio,
                &mut dst_pose,
                &mut local_q,
            );
        }

        for b in 0..n_dst {
            track_rots[b][f] = local_to_stored_quat(local_q[b], b, opts.target_convention);
            track_trans[b][f] = local_t[b];
        }
    }

    // Continuity & optional loop closure.
    let times: Vec<f32> = (0..n_frames).map(|k| k as f32 / rate).collect();
    let mut tracks = Vec::with_capacity(n_dst);
    for b in 0..n_dst {
        enforce_quat_continuity(&mut track_rots[b]);
        if opts.enforce_loop_closure && n_frames >= 2 {
            close_loop_track(&mut track_rots[b], &mut track_trans[b]);
            enforce_quat_continuity(&mut track_rots[b]);
        }
        tracks.push(IrBoneTrack {
            bone: b,
            times: times.clone(),
            rotations: std::mem::take(&mut track_rots[b]),
            translations: std::mem::take(&mut track_trans[b]),
            scales: Vec::new(),
        });
    }

    IrAnimSequence {
        name: src_anim.name.clone(),
        rate,
        num_frames: n_frames as i32,
        tracks,
        notifies: src_anim.notifies.clone(),
        curves: Vec::new(),
    }
}

/// Compute the parent-local weapon attachment frame `(R_local, t_local)`
/// relative to `hand_bone` (`ut_righthand` / `Bone_weapon`) for any rig family
/// (`Bip01 *`, `nf_b_*`, `b_*`, UE4/UE5) via pinned Horn alignment.
///
/// Attaching a child bone or socket under `hand_bone` with the returned local
/// transform places its world `+X` barrel axis directly along `stock_barrel_dir`.
pub fn solve_weapon_grip_basis(
    skel: &IrSkeleton,
    conv: SkeletonConvention,
    anim_opt: Option<&IrAnimSequence>,
    hand_bone: usize,
    stock_hand_world: Transform3,
    stock_barrel_dir: [f32; 3],
) -> Option<Transform3> {
    if hand_bone >= skel.bones.len() {
        return None;
    }
    let barrel = vec3_normalize(stock_barrel_dir)?;
    let globals = match anim_opt {
        Some(anim) => eval_world_frame_transforms(skel, anim, 0, conv),
        None => eval_world_bind_transforms(skel, conv),
    };
    let (r_hand_world, _) = globals[hand_bone];

    let stock_x = [
        stock_hand_world.0[0][0],
        stock_hand_world.0[1][0],
        stock_hand_world.0[2][0],
    ];
    let r_swing = swing_rotation_mat3(stock_x, barrel);
    let r_ref = mat3_mul(&r_swing, &stock_hand_world.0);

    let src_axes = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
    let dst_axes = [
        barrel,
        [r_ref[0][1], r_ref[1][1], r_ref[2][1]],
        [r_ref[0][2], r_ref[1][2], r_ref[2][2]],
    ];
    let weights = [4.0, 1.0, 1.0];
    let r_weapon_world = fit_rotation_horn_pinned(
        &src_axes,
        &dst_axes,
        &weights,
        [0.0; 3],
        [0.0; 3],
        Some((&r_ref, 1e-3)),
    );

    let r_local = mat3_mul(&mat3_transpose(&r_hand_world), &r_weapon_world);
    Some((r_local, [0.0, 0.0, 0.0]))
}

/// Precomputed skeleton metadata reused across frames when calling
/// [`solve_two_bone_limb_ik_with_context`].
pub(crate) struct LimbIkContext {
    pub(crate) collapse: super::collapse::BoneCollapseMap,
    pub(crate) bind: Vec<Transform3>,
    pub(crate) bind_local_q: Vec<[f32; 4]>,
    pub(crate) order: Vec<usize>,
    pub(crate) parents: Vec<Option<usize>>,
    pub(crate) children: Vec<Vec<usize>>,
}

impl LimbIkContext {
    pub(crate) fn new(skel: &IrSkeleton, conv: SkeletonConvention) -> Self {
        let collapse = build_collapse_map(skel, skel);
        let bind = eval_world_bind_transforms(skel, conv);
        let bind_local_q = (0..skel.bones.len())
            .map(|b| stored_to_local_quat(skel.bones[b].bind_rotation, b, conv))
            .collect();
        let (order, parents) = safe_topo_order(skel);
        let children = skel.child_indices();
        Self {
            collapse,
            bind,
            bind_local_q,
            order,
            parents,
            children,
        }
    }
}

/// Solve analytical constant-bone-length two-bone IK on `locals` (stored under
/// `conv`) for `(upper_bone, lower_bone, end_bone)` toward `target_world`.
///
/// Looks through any intermediate `*Roll*`/`*Twist*` bones (or digitigrade
/// hock bones such as `LegCannon`) while keeping all bone lengths strictly
/// constant. Preserves the existing bend-plane pole `(P_mid - P_root) x
/// (P_end - P_root)` when well-defined, falling back to `fallback_pole_world`
/// if nearly collinear. Updates only local rotations on `upper_bone` and
/// `lower_bone`, then re-applies swing-twist roll distribution onto any
/// `*Roll*`/`*Twist*` children (`distribute_twist_ratio` in `[0.0, 1.0]`) so
/// distal `end_bone` world position stays exact (`<= 1e-3 UU`).
///
/// Returns the remaining distance `|P_end - target_world|` in UU.
#[allow(clippy::too_many_arguments)]
pub fn solve_two_bone_limb_ik(
    skel: &IrSkeleton,
    conv: SkeletonConvention,
    locals: &mut [([f32; 4], [f32; 3])],
    upper_bone: usize,
    lower_bone: usize,
    end_bone: usize,
    target_world: [f32; 3],
    fallback_pole_world: Option<[f32; 3]>,
    distribute_twist_ratio: f32,
) -> f32 {
    let ctx = LimbIkContext::new(skel, conv);
    solve_two_bone_limb_ik_with_context(
        skel,
        conv,
        &ctx,
        locals,
        upper_bone,
        lower_bone,
        end_bone,
        target_world,
        fallback_pole_world,
        false,
        distribute_twist_ratio,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn solve_two_bone_limb_ik_with_context(
    skel: &IrSkeleton,
    conv: SkeletonConvention,
    ctx: &LimbIkContext,
    locals: &mut [([f32; 4], [f32; 3])],
    upper_bone: usize,
    lower_bone: usize,
    end_bone: usize,
    target_world: [f32; 3],
    pole_hint_world: Option<[f32; 3]>,
    prefer_pole_hint: bool,
    distribute_twist_ratio: f32,
) -> f32 {
    let n = skel.bones.len();
    if locals.len() != n
        || upper_bone >= n
        || lower_bone >= n
        || end_bone >= n
        || upper_bone == lower_bone
        || lower_bone == end_bone
        || upper_bone == end_bone
        || !target_world.iter().all(|x| x.is_finite())
        || !is_descendant_of(lower_bone, upper_bone, &ctx.parents)
        || !is_descendant_of(end_bone, lower_bone, &ctx.parents)
    {
        return f32::INFINITY;
    }

    let g0 = eval_world_transforms_with_locals(skel, Some(locals), conv);
    let p_root = g0[upper_bone].1;
    let p_mid = g0[lower_bone].1;
    let p_end = g0[end_bone].1;

    let seg1 = vec3_sub(p_mid, p_root);
    let seg2 = vec3_sub(p_end, p_mid);
    let l1 = vec3_len(seg1);
    let l2 = vec3_len(seg2);
    if !l1.is_finite() || !l2.is_finite() || l1 < 1e-4 || l2 < 1e-4 {
        return vec3_dist(p_end, target_world);
    }

    let to_target = vec3_sub(target_world, p_root);
    let raw_d = vec3_len(to_target);
    if !raw_d.is_finite() {
        return vec3_dist(p_end, target_world);
    }

    let min_d = ((l1 - l2).abs() + 1e-3).min((l1 + l2) * 0.998);
    let max_d = (l1 + l2) * 0.999;
    if !min_d.is_finite() || !max_d.is_finite() || min_d >= max_d {
        return vec3_dist(p_end, target_world);
    }

    let chord_cur = vec3_sub(p_end, p_root);
    let u = vec3_normalize(to_target).unwrap_or_else(|| {
        vec3_normalize(chord_cur)
            .or_else(|| vec3_normalize(seg1))
            .unwrap_or([1.0, 0.0, 0.0])
    });
    let d = raw_d.clamp(min_d, max_d);
    let t_clamped = vec3_add(p_root, vec3_scale(u, d));

    // Existing bend plane normal `(P_mid - P_root) x (P_end - P_root)`.
    let n_exist = vec3_cross(seg1, chord_cur);
    let n_len = vec3_len(n_exist);
    let existing_v = if n_len > 0.02 * l1 * l2 {
        let n_hat = vec3_scale(n_exist, 1.0 / n_len);
        vec3_normalize(chord_cur).and_then(|u_cur| {
            let v_cur = vec3_normalize(vec3_cross(u_cur, n_hat))?;
            if vec3_dot(u_cur, u) < -0.99 {
                let perp = vec3_sub(v_cur, vec3_scale(u, vec3_dot(v_cur, u)));
                vec3_normalize(perp).or_else(|| vec3_normalize(vec3_cross(u, n_hat)))
            } else {
                let q_chord = super::convention::quat_swing(u_cur, u);
                let rotated = mat3_mul_vec(&quat_to_mat3(q_chord), v_cur);
                vec3_normalize(vec3_sub(rotated, vec3_scale(u, vec3_dot(rotated, u))))
            }
        })
    } else {
        None
    };

    let hint_v = pole_hint_world.and_then(|h| {
        let h_len = vec3_len(h);
        if !h_len.is_finite() || h_len <= 1e-6 {
            return None;
        }
        let perp = vec3_sub(h, vec3_scale(u, vec3_dot(h, u)));
        if vec3_len(perp) <= 1e-3 * h_len {
            return None;
        }
        let perp2 = vec3_sub(perp, vec3_scale(u, vec3_dot(perp, u)));
        vec3_normalize(perp2)
    });

    let raw_v = if prefer_pole_hint {
        hint_v.or(existing_v)
    } else {
        existing_v.or(hint_v)
    }
    .unwrap_or_else(|| {
        let helper = if u[2].abs() < 0.9 {
            [0.0, 0.0, 1.0]
        } else {
            [1.0, 0.0, 0.0]
        };
        vec3_normalize(vec3_cross(u, helper)).unwrap_or([1.0, 0.0, 0.0])
    });
    let v = vec3_normalize(vec3_sub(raw_v, vec3_scale(u, vec3_dot(raw_v, u)))).unwrap_or(raw_v);

    // Law of cosines for exact mid-joint position.
    let cos_alpha = ((l1 * l1 + d * d - l2 * l2) / (2.0 * l1 * d)).clamp(-1.0, 1.0);
    let sin_alpha = (1.0 - cos_alpha * cos_alpha).max(0.0).sqrt();
    let p_mid_des = vec3_add(
        vec3_add(p_root, vec3_scale(u, l1 * cos_alpha)),
        vec3_scale(v, l1 * sin_alpha),
    );

    // 1. Update ONLY upper_bone local rotation so P_mid -> P_mid_des.
    let r_swing_1 = swing_rotation_mat3(seg1, vec3_sub(p_mid_des, p_root));
    let r_upper_new = mat3_mul(&r_swing_1, &g0[upper_bone].0);
    let r_loc_u = if let Some(p_u) = ctx.parents[upper_bone] {
        mat3_mul(&mat3_transpose(&g0[p_u].0), &r_upper_new)
    } else {
        r_upper_new
    };
    locals[upper_bone].0 = local_to_stored_quat(mat3_to_quat(&r_loc_u), upper_bone, conv);

    // Re-evaluate FK after upper rotation so intermediate bones (`Roll`/`Twist`)
    // carry `lower_bone` rigidly to `p_mid_des`.
    let g1 = eval_world_transforms_with_locals(skel, Some(locals), conv);
    let p_mid_1 = g1[lower_bone].1;
    let p_end_1 = g1[end_bone].1;

    // 2. Update ONLY lower_bone local rotation so P_end -> t_clamped (preserving
    // any intermediate `LegCannon` / `Roll` child orientation rigidly).
    let r_swing_2 = swing_rotation_mat3(vec3_sub(p_end_1, p_mid_1), vec3_sub(t_clamped, p_mid_1));
    let r_lower_new = mat3_mul(&r_swing_2, &g1[lower_bone].0);
    let r_loc_l = if let Some(p_l) = ctx.parents[lower_bone] {
        mat3_mul(&mat3_transpose(&g1[p_l].0), &r_lower_new)
    } else {
        r_lower_new
    };
    locals[lower_bone].0 = local_to_stored_quat(mat3_to_quat(&r_loc_l), lower_bone, conv);

    // 3. Re-apply swing-twist roll distribution onto any `*Roll*`/`*Twist*` child
    // under `upper_bone` or `lower_bone` while preserving exact distal world position.
    let ratio = distribute_twist_ratio.clamp(0.0, 1.0);
    if ratio > 1e-6 {
        let mut g2 = eval_world_transforms_with_locals(skel, Some(locals), conv);
        let mut local_q: Vec<[f32; 4]> = (0..n)
            .map(|b| stored_to_local_quat(locals[b].0, b, conv))
            .collect();
        let local_t: Vec<[f32; 3]> = locals.iter().map(|l| l.1).collect();
        for &roll_idx in &ctx.order {
            if ctx.collapse.dst_twist[roll_idx].is_none() {
                continue;
            }
            let Some(p_idx) = ctx.parents[roll_idx] else {
                continue;
            };
            if p_idx != upper_bone && p_idx != lower_bone {
                continue;
            }
            apply_roll_bone_twist(
                skel,
                roll_idx,
                p_idx,
                &ctx.parents,
                &ctx.children,
                &ctx.bind,
                &ctx.bind_local_q,
                Some(&local_t),
                &ctx.collapse,
                ratio,
                &mut g2,
                &mut local_q,
            );
        }
        for b in 0..n {
            locals[b].0 = local_to_stored_quat(local_q[b], b, conv);
        }
    }

    let g_final = eval_world_transforms_with_locals(skel, Some(locals), conv);
    vec3_dist(g_final[end_bone].1, target_world)
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

fn b_idx_of(skel: &IrSkeleton, name: &str) -> usize {
    skel.bone_index(name).unwrap_or(0)
}

fn has_non_constant_rotation(tr: &IrBoneTrack) -> bool {
    let Some(&first) = tr.rotations.first() else {
        return false;
    };
    tr.rotations
        .iter()
        .skip(1)
        .any(|&q| quat_angle_deg(first, q) > 0.25)
}

fn solve_bind_similarity(
    src_bind: &[Transform3],
    dst_bind: &[Transform3],
    collapse: &super::collapse::BoneCollapseMap,
    pair_for_dst: &[Option<usize>],
) -> (f32, Mat3) {
    let mut core_src = Vec::new();
    let mut core_dst = Vec::new();
    let mut core_w = Vec::new();
    let mut all_src = Vec::new();
    let mut all_dst = Vec::new();
    let mut all_w = Vec::new();

    for c in CanonicalBone::ALL {
        let (Some(&si), Some(&di)) = (
            collapse.src_rig.landmarks.get(&c),
            collapse.dst_rig.landmarks.get(&c),
        ) else {
            continue;
        };
        let is_distal = matches!(
            c,
            CanonicalBone::LeftForearm
                | CanonicalBone::RightForearm
                | CanonicalBone::LeftHand
                | CanonicalBone::RightHand
                | CanonicalBone::LeftToe
                | CanonicalBone::RightToe
        );
        let w = if is_distal { 0.5 } else { 2.0 };
        all_src.push(src_bind[si].1);
        all_dst.push(dst_bind[di].1);
        all_w.push(w);
        if !is_distal {
            core_src.push(src_bind[si].1);
            core_dst.push(dst_bind[di].1);
            core_w.push(w);
        }
    }

    if all_src.len() < 3 {
        for (db, sb_opt) in pair_for_dst.iter().enumerate() {
            if let Some(sb) = sb_opt {
                all_src.push(src_bind[*sb].1);
                all_dst.push(dst_bind[db].1);
                all_w.push(1.0);
            }
        }
    }

    let (src_pts, dst_pts, weights) = if core_src.len() >= 4 {
        (&core_src, &core_dst, &core_w)
    } else {
        (&all_src, &all_dst, &all_w)
    };

    if let Some((s, mut r, _)) = fit_similarity_horn_opt(src_pts, dst_pts, weights) {
        if s.is_finite() && s > 1e-4 {
            // When source and target share the same +Z up hemisphere, lock `r_align` to
            // pure horizontal yaw so curved/hunched spines never tilt limbs off the floor.
            if r[2][2] > 0.85 {
                let yaw = r[1][0].atan2(r[0][0]);
                let (sy, cy) = yaw.sin_cos();
                r = [[cy, -sy, 0.0], [sy, cy, 0.0], [0.0, 0.0, 1.0]];
            }
            return (s, r);
        }
    }
    (1.0, MAT3_IDENTITY)
}

fn compute_leg_disp_scale(
    src_bind: &[Transform3],
    dst_bind: &[Transform3],
    r_align: &Mat3,
    s_align: f32,
    collapse: &super::collapse::BoneCollapseMap,
) -> f32 {
    let leg_height =
        |rig: &crate::mixer::rig::RigMap, bind: &[Transform3], rot: Option<&Mat3>| -> Option<f32> {
            let pelv_i = *rig.landmarks.get(&CanonicalBone::Pelvis)?;
            let lf = rig
                .landmarks
                .get(&CanonicalBone::LeftFoot)
                .or_else(|| rig.landmarks.get(&CanonicalBone::LeftToe))
                .copied();
            let rf = rig
                .landmarks
                .get(&CanonicalBone::RightFoot)
                .or_else(|| rig.landmarks.get(&CanonicalBone::RightToe))
                .copied();
            let foot_z = match (lf, rf) {
                (Some(a), Some(b)) => {
                    let za = rot.map_or(bind[a].1[2], |r| mat3_mul_vec(r, bind[a].1)[2]);
                    let zb = rot.map_or(bind[b].1[2], |r| mat3_mul_vec(r, bind[b].1)[2]);
                    za.min(zb)
                }
                (Some(a), None) | (None, Some(a)) => {
                    rot.map_or(bind[a].1[2], |r| mat3_mul_vec(r, bind[a].1)[2])
                }
                (None, None) => return None,
            };
            let pelv_z = rot.map_or(bind[pelv_i].1[2], |r| mat3_mul_vec(r, bind[pelv_i].1)[2]);
            let h = pelv_z - foot_z;
            (h > 5.0).then_some(h)
        };

    match (
        leg_height(&collapse.src_rig, src_bind, Some(r_align)),
        leg_height(&collapse.dst_rig, dst_bind, None),
    ) {
        (Some(sh), Some(dh)) => (dh / sh).clamp(0.5 * s_align, 2.0 * s_align),
        _ => s_align,
    }
}

#[allow(clippy::too_many_arguments)]
fn solve_rest_swing_for_bone(
    db: usize,
    sb: usize,
    src_bind: &[Transform3],
    dst_bind: &[Transform3],
    r_align: &Mat3,
    collapse: &super::collapse::BoneCollapseMap,
    dst_children: &[Vec<usize>],
    pair_for_dst: &[Option<usize>],
) -> Option<Mat3> {
    if let Some(c) = collapse.dst_canonical[db] {
        if let Some(child_c) = c.aim_child() {
            if let (Some(&sc), Some(&dc)) = (
                collapse.src_rig.landmarks.get(&child_c),
                collapse.dst_rig.landmarks.get(&child_c),
            ) {
                let us = vec3_normalize(mat3_mul_vec(
                    r_align,
                    vec3_sub(src_bind[sc].1, src_bind[sb].1),
                ));
                let ud = vec3_normalize(vec3_sub(dst_bind[dc].1, dst_bind[db].1));
                if let (Some(u_s), Some(u_d)) = (us, ud) {
                    return Some(swing_rotation_mat3(u_s, u_d));
                }
            }
        }
    }

    for (dc, sc) in collect_aim_descendants(db, dst_children, collapse, pair_for_dst) {
        let us = vec3_normalize(mat3_mul_vec(
            r_align,
            vec3_sub(src_bind[sc].1, src_bind[sb].1),
        ));
        let ud = vec3_normalize(vec3_sub(dst_bind[dc].1, dst_bind[db].1));
        if let (Some(u_s), Some(u_d)) = (us, ud) {
            return Some(swing_rotation_mat3(u_s, u_d));
        }
    }

    None
}

fn collect_aim_descendants(
    db: usize,
    dst_children: &[Vec<usize>],
    collapse: &super::collapse::BoneCollapseMap,
    pair_for_dst: &[Option<usize>],
) -> Vec<(usize, usize)> {
    let n = dst_children.len();
    let mut visited = vec![false; n];
    visited[db] = true;
    let mut stack: Vec<usize> = dst_children[db].iter().copied().rev().collect();
    let mut out = Vec::new();
    while let Some(dc) = stack.pop() {
        if dc >= n || visited[dc] {
            continue;
        }
        visited[dc] = true;
        if collapse.dst_twist[dc].is_some() {
            for &grand in dst_children[dc].iter().rev() {
                stack.push(grand);
            }
            continue;
        }
        if let Some(sc) = pair_for_dst[dc] {
            out.push((dc, sc));
        }
    }
    out
}

#[inline]
pub(crate) fn is_descendant_of(mut b: usize, ancestor: usize, parents: &[Option<usize>]) -> bool {
    let mut steps = 0usize;
    while let Some(p) = parents.get(b).copied().flatten() {
        if p == ancestor {
            return true;
        }
        b = p;
        steps += 1;
        if steps >= parents.len() {
            break;
        }
    }
    false
}

#[allow(clippy::too_many_arguments)]
fn distribute_frame_twist(
    dst_skel: &IrSkeleton,
    dst_order: &[usize],
    dst_parents: &[Option<usize>],
    dst_children: &[Vec<usize>],
    dst_bind: &[Transform3],
    dst_bind_local_q: &[[f32; 4]],
    collapse: &super::collapse::BoneCollapseMap,
    pair_for_dst: &[Option<usize>],
    ratio: f32,
    dst_pose: &mut [Transform3],
    local_q: &mut [[f32; 4]],
) {
    for &roll_idx in dst_order {
        if collapse.dst_twist[roll_idx].is_none() || pair_for_dst[roll_idx].is_some() {
            continue;
        }
        let Some(p_idx) = dst_parents[roll_idx] else {
            continue;
        };
        apply_roll_bone_twist(
            dst_skel,
            roll_idx,
            p_idx,
            dst_parents,
            dst_children,
            dst_bind,
            dst_bind_local_q,
            None,
            collapse,
            ratio,
            dst_pose,
            local_q,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_roll_bone_twist(
    dst_skel: &IrSkeleton,
    roll_idx: usize,
    p_idx: usize,
    dst_parents: &[Option<usize>],
    dst_children: &[Vec<usize>],
    dst_bind: &[Transform3],
    dst_bind_local_q: &[[f32; 4]],
    local_t: Option<&[[f32; 3]]>,
    collapse: &super::collapse::BoneCollapseMap,
    ratio: f32,
    dst_pose: &mut [Transform3],
    local_q: &mut [[f32; 4]],
) {
    let Some(role) = collapse.dst_twist[roll_idx] else {
        return;
    };
    let Some(d_idx) = find_distal_child_for_roll(
        roll_idx,
        p_idx,
        dst_children,
        dst_bind,
        dst_parents,
        collapse,
    ) else {
        return;
    };

    let axis_world_bind = vec3_sub(dst_bind[d_idx].1, dst_bind[p_idx].1);
    let Some(axis_p) = vec3_normalize(mat3_mul_vec(
        &mat3_transpose(&dst_bind[p_idx].0),
        axis_world_bind,
    )) else {
        return;
    };

    let is_chained = dst_parents[d_idx] == Some(roll_idx);
    if !is_chained && is_descendant_of(d_idx, roll_idx, dst_parents) {
        return;
    }

    let twist_axis_p = if is_chained {
        let off_rd_bind = vec3_sub(dst_bind[d_idx].1, dst_bind[roll_idx].1);
        if vec3_len(off_rd_bind) > 1e-4 {
            let Some(axis_rd_p) = vec3_normalize(mat3_mul_vec(
                &mat3_transpose(&dst_bind[p_idx].0),
                off_rd_bind,
            )) else {
                return;
            };
            if super::convention::vec3_dot(axis_rd_p, axis_p) < 0.99 {
                return;
            }
            axis_rd_p
        } else {
            axis_p
        }
    } else {
        axis_p
    };

    let theta = if !is_chained && matches!(role, TwistRole::UpperArmRoll | TwistRole::ThighRoll) {
        let Some(gp_idx) = dst_parents[p_idx] else {
            return;
        };
        let r_local_p_f = mat3_mul(&mat3_transpose(&dst_pose[gp_idx].0), &dst_pose[p_idx].0);
        let r_local_p_bind = mat3_mul(&mat3_transpose(&dst_bind[gp_idx].0), &dst_bind[p_idx].0);
        let r_twist = mat3_mul(&mat3_transpose(&r_local_p_bind), &r_local_p_f);
        let (_, _, theta_p) = decompose_swing_twist(mat3_to_quat(&r_twist), twist_axis_p);
        (-theta_p).clamp(-55.0f32.to_radians(), 55.0f32.to_radians())
    } else {
        let r_local_d_f = mat3_mul(&mat3_transpose(&dst_pose[p_idx].0), &dst_pose[d_idx].0);
        let r_local_d_bind = mat3_mul(&mat3_transpose(&dst_bind[p_idx].0), &dst_bind[d_idx].0);
        let r_delta_d = mat3_mul(&r_local_d_f, &mat3_transpose(&r_local_d_bind));
        let (_, _, mut t) = decompose_swing_twist(mat3_to_quat(&r_delta_d), twist_axis_p);

        if t.abs() < 1e-4 && matches!(role, TwistRole::UpperArmRoll | TwistRole::ThighRoll) {
            if let Some(gp_idx) = dst_parents[p_idx] {
                if let Some(axis_gp) = vec3_normalize(mat3_mul_vec(
                    &mat3_transpose(&dst_bind[gp_idx].0),
                    axis_world_bind,
                )) {
                    let r_local_p_f =
                        mat3_mul(&mat3_transpose(&dst_pose[gp_idx].0), &dst_pose[p_idx].0);
                    let r_local_p_bind =
                        mat3_mul(&mat3_transpose(&dst_bind[gp_idx].0), &dst_bind[p_idx].0);
                    let r_delta_p = mat3_mul(&r_local_p_f, &mat3_transpose(&r_local_p_bind));
                    let (_, _, theta_p) = decompose_swing_twist(mat3_to_quat(&r_delta_p), axis_gp);
                    if theta_p.abs() >= 1e-4 {
                        t = -theta_p;
                    }
                }
            }
        }
        t
    };

    let q_twist_part = quat_from_axis_angle(twist_axis_p, ratio * theta);
    let q_roll_new = quat_normalize(quat_mul(q_twist_part, dst_bind_local_q[roll_idx]));
    let w_roll_new = mat3_mul(&dst_pose[p_idx].0, &quat_to_mat3(q_roll_new));
    if is_chained {
        let mut moves_distal = false;
        for &c in &dst_children[roll_idx] {
            let bt = local_t
                .and_then(|arr| arr.get(c).copied())
                .unwrap_or(dst_skel.bones[c].bind_translation);
            let old_off = mat3_mul_vec(&dst_pose[roll_idx].0, bt);
            let new_off = mat3_mul_vec(&w_roll_new, bt);
            if vec3_dist(old_off, new_off) > 1e-3 {
                moves_distal = true;
                break;
            }
        }
        if moves_distal {
            return;
        }
    }
    local_q[roll_idx] = q_roll_new;
    dst_pose[roll_idx].0 = w_roll_new;

    // If the distal bone is a direct child of `roll_idx` (chained `P -> roll -> D`),
    // update `d_idx`'s local rotation so its world transform remains exact.
    if is_chained {
        let w_d_target = dst_pose[d_idx].0;
        let r_loc_d = mat3_mul(&mat3_transpose(&w_roll_new), &w_d_target);
        local_q[d_idx] = mat3_to_quat(&r_loc_d);
        // `dst_pose[d_idx]` stays equal to `w_d_target`!
    }
}

fn find_distal_child_for_roll(
    roll_idx: usize,
    p_idx: usize,
    dst_children: &[Vec<usize>],
    dst_bind: &[Transform3],
    dst_parents: &[Option<usize>],
    collapse: &super::collapse::BoneCollapseMap,
) -> Option<usize> {
    // 1. Chained topology (`P -> roll -> D`).
    if let Some(&child) = dst_children[roll_idx]
        .iter()
        .find(|&&c| collapse.dst_twist[c].is_none())
    {
        if vec3_len(vec3_sub(dst_bind[child].1, dst_bind[p_idx].1)) > 1e-4 {
            return Some(child);
        }
    }

    // 2. Canonical aim child under `p_idx` (e.g. Forearm -> Hand, UpperArm -> Forearm).
    if let Some(c) = collapse.dst_canonical[p_idx] {
        if let Some(aim_c) = c.aim_child() {
            if let Some(&dc) = collapse.dst_rig.landmarks.get(&aim_c) {
                if (dst_parents[dc] == Some(p_idx) || is_descendant_of(dc, p_idx, dst_parents))
                    && vec3_len(vec3_sub(dst_bind[dc].1, dst_bind[p_idx].1)) > 1e-4
                {
                    return Some(dc);
                }
            }
        }
    }

    // 3. Longest non-roll sibling child under `p_idx`.
    dst_children[p_idx]
        .iter()
        .copied()
        .filter(|&c| c != roll_idx && collapse.dst_twist[c].is_none())
        .max_by(|&a, &b| {
            let la = vec3_len(vec3_sub(dst_bind[a].1, dst_bind[p_idx].1));
            let lb = vec3_len(vec3_sub(dst_bind[b].1, dst_bind[p_idx].1));
            la.total_cmp(&lb)
        })
        .filter(|&c| vec3_len(vec3_sub(dst_bind[c].1, dst_bind[p_idx].1)) > 1e-4)
}

pub(crate) fn close_loop_track(rots: &mut [[f32; 4]], trans: &mut [[f32; 3]]) {
    let n = rots.len();
    if n < 2 {
        return;
    }
    let mut q0 = quat_normalize(rots[0]);
    let qn = quat_normalize(rots[n - 1]);
    if crate::convert::vertex_to_skeletal::procrustes::quat_dot(q0, qn) < 0.0 {
        q0 = [-q0[0], -q0[1], -q0[2], -q0[3]];
    }
    let q_err = quat_normalize(quat_mul(q0, quat_conj(qn)));
    let t_err = if trans.len() == n {
        vec3_sub(trans[0], trans[n - 1])
    } else {
        [0.0; 3]
    };

    let denom = (n - 1) as f32;
    for f in 0..n {
        let u = f as f32 / denom;
        let alpha = u * u;
        let corr = quat_slerp(QUAT_IDENTITY, q_err, alpha);
        rots[f] = quat_normalize(quat_mul(corr, rots[f]));
        if trans.len() == n {
            trans[f] = vec3_add(trans[f], vec3_scale(t_err, alpha));
        }
    }
    rots[n - 1] = rots[0];
    if trans.len() == n {
        trans[n - 1] = trans[0];
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::IrBone;

    #[test]
    fn single_bone_spine_keeps_its_rotation() {
        let mut skel = IrSkeleton::new();
        for (name, parent, offset) in [
            ("pelvis", -1, [0.0, 0.0, 50.0]),
            ("spine_01", 0, [0.0, 0.0, 10.0]),
            ("neck_01", 1, [0.0, 0.0, 10.0]),
            ("head", 2, [0.0, 0.0, 10.0]),
            ("upperarm_l", 1, [0.0, -10.0, 5.0]),
            ("upperarm_r", 1, [0.0, 10.0, 5.0]),
        ] {
            let mut bone = IrBone::new(name, parent);
            bone.bind_translation = offset;
            skel.add_bone(bone);
        }
        // Bend the only spine bone 30 degrees.
        let mut track = IrBoneTrack::new(1);
        track.times.push(0.0);
        track.rotations.push([0.258_819, 0.0, 0.0, 0.965_926]);
        track.translations.push([0.0, 0.0, 10.0]);
        let mut anim = IrAnimSequence::new("Bend");
        anim.tracks.push(track);
        let opts = MotionFitOptions {
            target_convention: SkeletonConvention::Standard,
            ..MotionFitOptions::default()
        };

        let out = retarget_animation_precision(
            &skel,
            SkeletonConvention::Standard,
            &anim,
            &skel,
            SkeletonConvention::Standard,
            &opts,
        );

        let spine = out.tracks.iter().find(|t| t.bone == 1).unwrap();
        let angle = quat_angle_deg(QUAT_IDENTITY, spine.rotations[0]);
        assert!((angle - 30.0).abs() < 1.0, "spine angle {angle}");
    }
}
