// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Anatomically-constrained Smooth Skinning Decomposition with Rigid Bones (SSDR)
//! via Alternating Block Coordinate Descent, sparse simplex-projected NNLS,
//! kinematic core anchors, and adaptive `Aux_*` helper bone spawning.

use std::collections::{BTreeSet, VecDeque};

use crate::ir::IrBone;

use super::procrustes::{
    fit_rigid_horn_opt, fit_rotation_horn_pinned, mat3_mul, mat3_mul_vec, mat3_to_quat,
    mat3_transpose, quat_to_mat3, skin_deltas, solve_3x3_f64, solve_joint_center_with_prior,
    Transform3, MAT3_IDENTITY,
};
use super::ref_fit::RigTransferOutput;
use super::weld::{dist3, WeldedMesh};
use super::{SkeletalBakePreset, VertexToSkeletalOptions};

/// Run anatomically-constrained SSDR optimization (BCD bone transforms + sparse
/// convex weights + edge sanitization + optional adaptive `Aux_*` helper bones)
/// in place on `rig`.
pub fn optimize_ssdr(
    welded: &WeldedMesh,
    rig: &mut RigTransferOutput,
    opts: &VertexToSkeletalOptions,
) -> usize {
    let height = welded.height_at(rig.bind_frame);
    let max_inf = opts.max_influences.clamp(1, 8);
    let ref_bind_positions = rig.bind_positions.clone();
    let ref_bind_globals = rig.bind_globals.clone();
    let rigid_head_locked = detect_rigid_head_vertices(welded, rig, height);

    // Warm-up with unconstrained rigid poses + inverse-skinning bind refinement
    // so PC-vs-PS2 surface differences do not pollute kinematic joint fits.
    if opts.rigid_bone_lengths {
        run_bcd(
            welded,
            rig,
            false,
            false,
            &rigid_head_locked,
            max_inf,
            height,
            2,
        );
        refine_bind_positions_unposed(welded, rig, &ref_bind_positions, height);
        run_bcd(
            welded,
            rig,
            false,
            false,
            &rigid_head_locked,
            max_inf,
            height,
            2,
        );
        calibrate_pc_joint_centers(welded, rig, height);
        update_bone_transforms(welded, rig, false);
        update_bone_transforms_pinned_subtree(welded, rig);
        for iter in 0..3 {
            optimize_pinned_bind_offsets(welded, rig, &ref_bind_globals, height);
            update_bone_transforms_pinned_subtree(welded, rig);
            if iter == 1 {
                refine_bind_positions_unposed(welded, rig, &ref_bind_positions, height);
            }
        }
        run_bcd(
            welded,
            rig,
            true,
            false,
            &rigid_head_locked,
            max_inf,
            height,
            3,
        );
        optimize_pinned_bind_offsets(welded, rig, &ref_bind_globals, height);
        update_bone_transforms_pinned_subtree(welded, rig);
        refine_bind_positions_unposed(welded, rig, &ref_bind_positions, height);
        update_bone_transforms_pinned_subtree(welded, rig);
        return 0;
    }

    run_bcd(
        welded,
        rig,
        false,
        false,
        &rigid_head_locked,
        max_inf,
        height,
        4,
    );
    refine_bind_positions_unposed(welded, rig, &ref_bind_positions, height);
    run_bcd(
        welded,
        rig,
        false,
        false,
        &rigid_head_locked,
        max_inf,
        height,
        6,
    );

    // Adaptive `Aux_*` helper bone spawning (HighFidelity / Lossless).
    if opts.preset == SkeletalBakePreset::GameReady {
        return 0;
    }

    let base_bones = rig.skeleton.bones.len();
    let auto_cap = 48.min(base_bones + (welded.vert_count() / 12).max(2));
    let max_bones = opts.max_bones.unwrap_or(auto_cap).max(base_bones);
    let spacing_guard = 0.045 * height;
    let spawn_thresh = (0.002 * height).max(0.15);

    let mut aux_positions: Vec<[f32; 3]> = Vec::new();
    let mut aux_count = 0usize;

    while rig.skeleton.bones.len() < max_bones {
        // Spawn up to 3 well-separated Aux_* patches per batch, then re-run BCD.
        let mut spawned_batch = 0usize;
        while rig.skeleton.bones.len() < max_bones && spawned_batch < 3 {
            let rmse = compute_vertex_rmse(welded, rig);
            let mean_err = rmse.iter().sum::<f32>() / rmse.len().max(1) as f32;
            if mean_err < 0.12 && spawned_batch == 0 {
                break;
            }
            let seed_opt = (0..welded.vert_count())
                .filter(|&u| rmse[u] >= spawn_thresh)
                .filter(|&u| {
                    let p = rig.bind_positions[u];
                    aux_positions
                        .iter()
                        .all(|&ap| dist3(p, ap) >= spacing_guard)
                })
                .max_by(|&a, &b| rmse[a].total_cmp(&rmse[b]));

            let Some(u_seed) = seed_opt else {
                break;
            };

            let mut p_bone = rig.weights[u_seed][0].0;
            let mut visited = vec![false; rig.skeleton.bones.len()];
            while p_bone < rig.skeleton.bones.len()
                && !visited[p_bone]
                && rig.skeleton.bones[p_bone].name.starts_with("Aux_")
                && rig.skeleton.bones[p_bone].parent >= 0
            {
                visited[p_bone] = true;
                let gp = rig.skeleton.bones[p_bone].parent as usize;
                if gp == p_bone || gp >= rig.skeleton.bones.len() || visited[gp] {
                    break;
                }
                p_bone = gp;
            }
            aux_count += 1;
            spawned_batch += 1;
            let region_label = short_region_name(&rig.skeleton.bones[p_bone].name);
            let aux_name = format!("Aux_{region_label}_{aux_count:02}");
            let new_idx = rig.skeleton.bones.len();

            let (rp, tp) = rig.bind_globals[p_bone];
            let seed_pos = rig.bind_positions[u_seed];
            let local_t = mat3_mul_vec(&mat3_transpose(&rp), sub3(seed_pos, tp));
            let mut new_bone = IrBone::new(aux_name, p_bone as i32);
            new_bone.bind_translation = local_t;
            rig.skeleton.add_bone(new_bone);
            rig.bind_globals.push((rp, seed_pos));
            aux_positions.push(seed_pos);

            // Extend `bone_side`, `skin_allowed`, and `bone_dist` incrementally.
            let p_side = rig.bone_side[p_bone];
            rig.bone_side.push(p_side);
            rig.skin_allowed.push(true);
            for row in &mut rig.bone_dist {
                let d = row[p_bone] + 1;
                row.push(d);
            }
            let mut new_row = Vec::with_capacity(new_idx + 1);
            for row in rig.bone_dist.iter().take(new_idx) {
                new_row.push(row[new_idx]);
            }
            new_row.push(0);
            rig.bone_dist.push(new_row);

            // Gather compatible local patch (1-ring + close 2-ring within 0.07 H).
            let patch_radius = 0.07 * height;
            let mut patch_set: BTreeSet<usize> = BTreeSet::new();
            patch_set.insert(u_seed);
            for &(nb1, _) in &welded.adj[u_seed] {
                if !is_incompat(
                    &rig.bone_side,
                    &rig.bone_dist,
                    p_bone,
                    rig.weights[nb1][0].0,
                ) {
                    patch_set.insert(nb1);
                }
                for &(nb2, _) in &welded.adj[nb1] {
                    if dist3(rig.bind_positions[nb2], seed_pos) <= patch_radius
                        && !is_incompat(
                            &rig.bone_side,
                            &rig.bone_dist,
                            p_bone,
                            rig.weights[nb2][0].0,
                        )
                    {
                        patch_set.insert(nb2);
                    }
                }
            }
            let patch: Vec<usize> = patch_set.into_iter().collect();

            // Initialize Aux bone transforms across frames.
            let f_count = welded.frame_count();
            let mut aux_poses = Vec::with_capacity(f_count);
            let src_patch: Vec<[f32; 3]> = patch.iter().map(|&u| rig.bind_positions[u]).collect();
            let w_patch: Vec<f32> = patch
                .iter()
                .map(|&u| if u == u_seed { 2.0 } else { 1.0 })
                .collect();
            for f in 0..f_count {
                let dst_patch: Vec<[f32; 3]> = patch.iter().map(|&u| welded.frames[f][u]).collect();
                let (r_skin, t_skin) = fit_rigid_horn_opt(&src_patch, &dst_patch, &w_patch)
                    .unwrap_or_else(|| {
                        let (rp_f, tp_f) = rig.bone_poses[p_bone][f];
                        let r_sk = mat3_mul(&rp_f, &mat3_transpose(&rp));
                        let r_tp = mat3_mul_vec(&r_sk, tp);
                        (r_sk, sub3(tp_f, r_tp))
                    });
                let r_pose = mat3_mul(&r_skin, &rp);
                let r_sb = mat3_mul_vec(&r_skin, seed_pos);
                let t_pose = [
                    r_sb[0] + t_skin[0],
                    r_sb[1] + t_skin[1],
                    r_sb[2] + t_skin[2],
                ];
                aux_poses.push((r_pose, t_pose));
            }
            rig.bone_poses.push(aux_poses);

            // Seed Aux weight on patch vertices using SMO over `{old_weights} U {new_idx}`!
            let n_b = rig.skeleton.bones.len();
            let deltas_per_frame: Vec<Vec<Transform3>> = (0..f_count)
                .map(|f| {
                    let pose_f: Vec<Transform3> = (0..n_b).map(|b| rig.bone_poses[b][f]).collect();
                    skin_deltas(&rig.bind_globals, &pose_f)
                })
                .collect();
            for &u in &patch {
                let cur_sse = eval_vertex_sse(
                    u,
                    &rig.weights[u],
                    rig.bind_positions[u],
                    welded,
                    &deltas_per_frame,
                    None,
                );
                let mut local_cands: Vec<usize> = rig.weights[u]
                    .iter()
                    .copied()
                    .filter(|&(b, _)| !is_incompat(&rig.bone_side, &rig.bone_dist, new_idx, b))
                    .map(|(b, _)| b)
                    .collect();
                local_cands.push(new_idx);
                let w_sol = solve_simplex_qp(
                    u,
                    &local_cands,
                    None,
                    rig.bind_positions[u],
                    welded,
                    &deltas_per_frame,
                    None,
                );
                let mut map: Vec<(usize, f32)> = local_cands
                    .into_iter()
                    .zip(w_sol)
                    .filter(|&(_, w)| w > 1e-4)
                    .collect();
                map.sort_by(|a, b| b.1.total_cmp(&a.1));
                map.truncate(max_inf);
                normalize_weights(&mut map);
                let new_sse = eval_vertex_sse(
                    u,
                    &map,
                    rig.bind_positions[u],
                    welded,
                    &deltas_per_frame,
                    None,
                );
                if new_sse < cur_sse {
                    rig.weights[u] = map;
                }
            }
        }

        if spawned_batch == 0 {
            break;
        }
        run_bcd(
            welded,
            rig,
            opts.rigid_bone_lengths,
            false,
            &rigid_head_locked,
            max_inf,
            height,
            5,
        );
    }

    if aux_count > 0 {
        refine_bind_positions_unposed(welded, rig, &ref_bind_positions, height);
        run_bcd(
            welded,
            rig,
            opts.rigid_bone_lengths,
            false,
            &rigid_head_locked,
            max_inf,
            height,
            4,
        );
    }

    follow_parents_without_weights(rig);
    aux_count
}

/// A virtual root is placed after its children, which leaves unskinned ones
/// (attach bones) behind. Runs last: no vertex moves and no weight changes.
fn follow_parents_without_weights(rig: &mut RigTransferOutput) {
    let n_bones = rig.skeleton.bones.len();
    let mut skinned = vec![false; n_bones];
    for &(b, w) in rig.weights.iter().flatten() {
        if w > 0.0 && b < n_bones {
            skinned[b] = true;
        }
    }
    for (b, bone) in rig.skeleton.bones.iter().enumerate().skip(1) {
        let p = bone.parent as usize;
        if p >= b || skinned[b] {
            continue;
        }
        let (rp, tp) = rig.bind_globals[p];
        let (rb, tb) = rig.bind_globals[b];
        let to_parent = mat3_transpose(&rp);
        let local_t = mat3_mul_vec(&to_parent, sub3(tb, tp));
        let local_r = mat3_mul(&to_parent, &rb);
        for f in 0..rig.bone_poses[b].len() {
            let (rp, tp) = rig.bone_poses[p][f];
            let t = add3(tp, mat3_mul_vec(&rp, local_t));
            rig.bone_poses[b][f] = (mat3_mul(&rp, &local_r), t);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn run_bcd(
    welded: &WeldedMesh,
    rig: &mut RigTransferOutput,
    rigid_bone_lengths: bool,
    irls_weights: bool,
    rigid_head_locked: &[bool],
    max_inf: usize,
    height: f32,
    max_iters: usize,
) {
    let mut prev_rmse = f32::INFINITY;
    for iter in 0..max_iters {
        update_bone_transforms(welded, rig, rigid_bone_lengths);
        update_skin_weights(
            welded,
            rig,
            rigid_head_locked,
            max_inf,
            height,
            irls_weights,
        );
        sanitize_edge_weights(welded, rig, rigid_head_locked, height);
        let rmse = mean_vertex_rmse(welded, rig);
        if iter >= 3 && (prev_rmse - rmse).abs() < 1e-4 {
            break;
        }
        prev_rmse = rmse;
    }
    // Final bone transform polish after final weight update.
    update_bone_transforms(welded, rig, rigid_bone_lengths);
}

/// Solve each vertex's optimal rest-pose position in the upright reference
/// frame via Cauchy-IRLS inverse linear blend skinning across all frames,
/// removing surface thickness differences between PS2 reference meshes and
/// PC meshes while clamping offsets within `0.08 * height` of `ref_bind_positions`.
fn refine_bind_positions_unposed(
    welded: &WeldedMesh,
    rig: &mut RigTransferOutput,
    ref_bind_positions: &[[f32; 3]],
    height: f32,
) {
    let f_count = welded.frame_count();
    let n_bones = rig.skeleton.bones.len();
    let nw = welded.vert_count();
    if f_count < 2 || nw == 0 {
        return;
    }

    let deltas_per_frame: Vec<Vec<Transform3>> = (0..f_count)
        .map(|f| {
            let pose_f: Vec<Transform3> = (0..n_bones).map(|b| rig.bone_poses[b][f]).collect();
            skin_deltas(&rig.bind_globals, &pose_f)
        })
        .collect();

    let max_shift = 0.08 * height;
    let irls_scale = (0.03 * height).max(0.5) as f64;
    let lambda = 0.015 * (f_count as f64);

    for (u, p_prior) in ref_bind_positions.iter().copied().enumerate().take(nw) {
        let mut p_cur = rig.bind_positions[u];

        for pass in 0..2 {
            let mut h = [[0.0f64; 3]; 3];
            let mut g = [0.0f64; 3];
            for r in 0..3 {
                h[r][r] = lambda;
                g[r] = lambda * p_prior[r] as f64;
            }

            for (f, deltas) in deltas_per_frame.iter().enumerate() {
                let mut a = [[0.0f64; 3]; 3];
                let mut c = [0.0f64; 3];
                for &(b, wt) in &rig.weights[u] {
                    let wf = wt as f64;
                    let (rd, td) = deltas[b];
                    for r in 0..3 {
                        c[r] += wf * td[r] as f64;
                        for col in 0..3 {
                            a[r][col] += wf * rd[r][col] as f64;
                        }
                    }
                }
                let tgt = welded.frames[f][u];
                let d = [
                    tgt[0] as f64 - c[0],
                    tgt[1] as f64 - c[1],
                    tgt[2] as f64 - c[2],
                ];
                let wf = if pass == 0 {
                    1.0
                } else {
                    let pred = [
                        a[0][0] * p_cur[0] as f64
                            + a[0][1] * p_cur[1] as f64
                            + a[0][2] * p_cur[2] as f64
                            + c[0],
                        a[1][0] * p_cur[0] as f64
                            + a[1][1] * p_cur[1] as f64
                            + a[1][2] * p_cur[2] as f64
                            + c[1],
                        a[2][0] * p_cur[0] as f64
                            + a[2][1] * p_cur[1] as f64
                            + a[2][2] * p_cur[2] as f64
                            + c[2],
                    ];
                    let dx = pred[0] - tgt[0] as f64;
                    let dy = pred[1] - tgt[1] as f64;
                    let dz = pred[2] - tgt[2] as f64;
                    let e2 = dx * dx + dy * dy + dz * dz;
                    1.0 / (1.0 + e2 / (irls_scale * irls_scale))
                };

                for i in 0..3 {
                    for k in 0..3 {
                        g[i] += wf * a[k][i] * d[k];
                        for j in 0..3 {
                            h[i][j] += wf * a[k][i] * a[k][j];
                        }
                    }
                }
            }

            if let Some(solved) = solve_3x3_f64(h, g) {
                let dlen = dist3(solved, p_prior);
                p_cur = if dlen > max_shift {
                    let delta = sub3(solved, p_prior);
                    let s = max_shift / dlen;
                    add3(p_prior, [delta[0] * s, delta[1] * s, delta[2] * s])
                } else {
                    solved
                };
            }
        }
        rig.bind_positions[u] = p_cur;
    }
}

/// Refine bind-pose joint positions (`bind_globals[b].1`) for `GameReady`
/// using relative-motion least squares `solve_joint_center_with_prior` on
/// free rigid bone trajectories, keeping updates only when relative discrepancy
/// improves materially (>= 15%) and stays within `0.03 * height` of `prior`.
fn calibrate_pc_joint_centers(welded: &WeldedMesh, rig: &mut RigTransferOutput, height: f32) {
    let n_bones = rig.skeleton.bones.len();
    let f_count = welded.frame_count();
    if f_count < 2 || n_bones < 2 {
        return;
    }
    let mut vert_counts = vec![0usize; n_bones];
    for infs in &rig.weights {
        if let Some(&(b, w)) = infs.first() {
            if w >= 0.3 && b < n_bones {
                vert_counts[b] += 1;
            }
        }
    }

    let deltas_by_bone: Vec<Vec<Transform3>> = (0..n_bones)
        .map(|b| {
            let (rb, tb) = rig.bind_globals[b];
            let rbt = mat3_transpose(&rb);
            (0..f_count)
                .map(|f| {
                    let (rp, tp) = rig.bone_poses[b][f];
                    let rd = mat3_mul(&rp, &rbt);
                    let td = sub3(tp, mat3_mul_vec(&rd, tb));
                    (rd, td)
                })
                .collect()
        })
        .collect();

    let max_shift = 0.03 * height;
    for b in 1..n_bones {
        let parent = rig.skeleton.bones[b].parent;
        if parent < 0 || (parent as usize) >= b {
            continue;
        }
        let p = parent as usize;
        let nl = rig.skeleton.bones[b].name.to_ascii_lowercase();
        if nl.contains("pelvis") || nl.contains("hips") || vert_counts[b] < 6 || vert_counts[p] < 6
        {
            continue;
        }
        let mut max_rel_cos_diff = 0.0f32;
        for (dp, db) in deltas_by_bone[p].iter().zip(&deltas_by_bone[b]) {
            let rel = mat3_mul(&mat3_transpose(&dp.0), &db.0);
            let tr = ((rel[0][0] + rel[1][1] + rel[2][2]) - 1.0) * 0.5;
            max_rel_cos_diff = max_rel_cos_diff.max(1.0 - tr.clamp(-1.0, 1.0));
        }
        // Require at least ~15 deg relative rotation (`1 - cos(15) ~ 0.034`).
        if max_rel_cos_diff < 0.034 {
            continue;
        }

        let prior = rig.bind_globals[b].1;
        let solved =
            solve_joint_center_with_prior(&deltas_by_bone[p], &deltas_by_bone[b], Some(prior));
        let dlen = dist3(solved, prior);
        if !dlen.is_finite() {
            continue;
        }
        let clamped = if dlen > max_shift {
            let delta = sub3(solved, prior);
            let s = max_shift / dlen;
            add3(prior, [delta[0] * s, delta[1] * s, delta[2] * s])
        } else {
            solved
        };

        let jnt_sse = |c: [f32; 3]| -> f64 {
            (0..f_count)
                .map(|f| {
                    let vp = add3(
                        mat3_mul_vec(&deltas_by_bone[p][f].0, c),
                        deltas_by_bone[p][f].1,
                    );
                    let vb = add3(
                        mat3_mul_vec(&deltas_by_bone[b][f].0, c),
                        deltas_by_bone[b][f].1,
                    );
                    let d = sub3(vp, vb);
                    (d[0] as f64).powi(2) + (d[1] as f64).powi(2) + (d[2] as f64).powi(2)
                })
                .sum()
        };
        if jnt_sse(clamped) < 0.85 * jnt_sse(prior) {
            rig.bind_globals[b].1 = clamped;
        }
    }
}

fn update_bone_transforms(
    welded: &WeldedMesh,
    rig: &mut RigTransferOutput,
    rigid_bone_lengths: bool,
) {
    if rigid_bone_lengths {
        update_bone_transforms_pinned_subtree(welded, rig);
        return;
    }

    let n_bones = rig.skeleton.bones.len();
    let f_count = welded.frame_count();
    let nw = welded.vert_count();

    let mut fit_verts: Vec<Vec<(usize, f32)>> = vec![Vec::new(); n_bones];
    let mut all_bone_verts: Vec<Vec<(usize, f32)>> = vec![Vec::new(); n_bones];
    for (u, infs) in rig.weights.iter().enumerate() {
        for &(b, w) in infs {
            if w > 0.0 && b < n_bones {
                all_bone_verts[b].push((u, w));
                if w >= 0.05 {
                    fit_verts[b].push((u, w));
                }
            }
        }
    }

    // Torso core anchor for Pelvis to prevent planar Kabsch flips.
    let is_pelvis: Vec<bool> = rig
        .skeleton
        .bones
        .iter()
        .map(|b| {
            let nl = b.name.to_ascii_lowercase();
            nl.contains("pelvis") || nl.contains("hips")
        })
        .collect();
    let mut torso_verts: Vec<(usize, f32)> = Vec::new();
    for (b, bone) in rig.skeleton.bones.iter().enumerate() {
        let nl = bone.name.to_ascii_lowercase();
        if nl.contains("spine") {
            for &(u, w) in &fit_verts[b] {
                if w >= 0.25 {
                    torso_verts.push((u, 0.05 * w));
                }
            }
        }
    }

    let mut bind_local_t = Vec::with_capacity(n_bones);
    let mut bind_local_r = Vec::with_capacity(n_bones);
    for (b, bone) in rig.skeleton.bones.iter().enumerate() {
        if bone.parent >= 0 && (bone.parent as usize) < b {
            let (rp, tp) = rig.bind_globals[bone.parent as usize];
            let (rb, tb) = rig.bind_globals[b];
            let rt_p = mat3_transpose(&rp);
            bind_local_t.push(mat3_mul_vec(&rt_p, sub3(tb, tp)));
            bind_local_r.push(mat3_mul(&rt_p, &rb));
        } else {
            bind_local_t.push(rig.bind_globals[b].1);
            bind_local_r.push(rig.bind_globals[b].0);
        }
    }
    let root_anchor_child: Option<usize> = if n_bones > 1 && fit_verts[0].len() < 3 {
        (1..n_bones).find(|&b| fit_verts[b].len() >= 3)
    } else {
        None
    };

    for f in 0..f_count {
        let src_frame = &welded.frames[f];
        let mut frame_pose: Vec<Transform3> = (0..n_bones).map(|b| rig.bone_poses[b][f]).collect();
        let mut deltas = skin_deltas(&rig.bind_globals, &frame_pose);

        // Current LBS predictions per vertex for Gauss-Seidel BCD updates.
        let mut pred = vec![[0.0f32; 3]; nw];
        for (u, pred_u) in pred.iter_mut().enumerate() {
            let p = rig.bind_positions[u];
            let mut acc = [0.0f32; 3];
            for &(b, w) in &rig.weights[u] {
                if w > 0.0 && b < n_bones {
                    let (rd, td) = deltas[b];
                    let tp = mat3_mul_vec(&rd, p);
                    acc[0] += w * (tp[0] + td[0]);
                    acc[1] += w * (tp[1] + td[1]);
                    acc[2] += w * (tp[2] + td[2]);
                }
            }
            *pred_u = acc;
        }

        for b in 0..n_bones {
            let parent = rig.skeleton.bones[b].parent;
            let has_parent = parent >= 0 && (parent as usize) < b;
            let (rd_old, td_old) = deltas[b];
            let (rb, tb) = rig.bind_globals[b];

            let (rd_new, td_new, r_pose_new, t_pose_new) = if fit_verts[b].len() < 3 {
                let (r_new, t_new) = if has_parent {
                    let (rp, tp) = frame_pose[parent as usize];
                    let off = mat3_mul_vec(&rp, bind_local_t[b]);
                    (mat3_mul(&rp, &bind_local_r[b]), add3(tp, off))
                } else {
                    rig.bind_globals[b]
                };
                let rd_new = mat3_mul(&r_new, &mat3_transpose(&rb));
                let td_new = sub3(t_new, mat3_mul_vec(&rd_new, tb));
                (rd_new, td_new, r_new, t_new)
            } else {
                let mut src_p = Vec::with_capacity(fit_verts[b].len() + 8);
                let mut dst_p = Vec::with_capacity(fit_verts[b].len() + 8);
                let mut w_p = Vec::with_capacity(fit_verts[b].len() + 8);

                for &(u, w) in &fit_verts[b] {
                    let p0 = rig.bind_positions[u];
                    let old_tp = add3(mat3_mul_vec(&rd_old, p0), td_old);
                    let other = [
                        pred[u][0] - w * old_tp[0],
                        pred[u][1] - w * old_tp[1],
                        pred[u][2] - w * old_tp[2],
                    ];
                    let q = [
                        (src_frame[u][0] - other[0]) / w,
                        (src_frame[u][1] - other[1]) / w,
                        (src_frame[u][2] - other[2]) / w,
                    ];
                    src_p.push(p0);
                    dst_p.push(q);
                    w_p.push(w * w);
                }

                if is_pelvis[b] && !torso_verts.is_empty() {
                    for &(u, aw) in &torso_verts {
                        src_p.push(rig.bind_positions[u]);
                        dst_p.push(src_frame[u]);
                        w_p.push(aw);
                    }
                }

                if let Some((r_sk, t_sk)) = fit_rigid_horn_opt(&src_p, &dst_p, &w_p) {
                    let r_p = mat3_mul(&r_sk, &rb);
                    let t_p = add3(mat3_mul_vec(&r_sk, tb), t_sk);
                    (r_sk, t_sk, r_p, t_p)
                } else {
                    (rd_old, td_old, frame_pose[b].0, frame_pose[b].1)
                }
            };

            for &(u, w) in &all_bone_verts[b] {
                let p0 = rig.bind_positions[u];
                let old_tp = add3(mat3_mul_vec(&rd_old, p0), td_old);
                let new_tp = add3(mat3_mul_vec(&rd_new, p0), td_new);
                pred[u][0] += w * (new_tp[0] - old_tp[0]);
                pred[u][1] += w * (new_tp[1] - old_tp[1]);
                pred[u][2] += w * (new_tp[2] - old_tp[2]);
            }

            deltas[b] = (rd_new, td_new);
            frame_pose[b] = (r_pose_new, t_pose_new);
        }

        // Virtual root bone (`b == 0`, 0 verts): drive from first skinned child (`Pelvis`).
        if let Some(rc) = root_anchor_child {
            let (rc_pose, tc_pose) = frame_pose[rc];
            let (r0_b, t0_b) = rig.bind_globals[0];
            let (rc_b, tc_b) = rig.bind_globals[rc];
            let r_0_to_c = mat3_mul(&mat3_transpose(&r0_b), &rc_b);
            let t_0_to_c = mat3_mul_vec(&mat3_transpose(&r0_b), sub3(tc_b, t0_b));
            let r0_pose = mat3_mul(&rc_pose, &mat3_transpose(&r_0_to_c));
            let off = mat3_mul_vec(&r0_pose, t_0_to_c);
            frame_pose[0] = (r0_pose, sub3(tc_pose, off));
        }

        for (b, fp) in frame_pose.iter().enumerate() {
            rig.bone_poses[b][f] = *fp;
        }
    }
}

pub(super) struct TreeMeta {
    pub(super) topo_order: Vec<usize>,
    pub(super) subtree_bones: Vec<Vec<usize>>,
    pub(super) is_in_subtree: Vec<Vec<bool>>,
    pub(super) subtree_verts: Vec<Vec<usize>>,
}

pub(super) fn build_tree_meta(rig: &RigTransferOutput) -> TreeMeta {
    let n_bones = rig.skeleton.bones.len();
    let children = rig.skeleton.child_indices();
    let mut topo_order = Vec::with_capacity(n_bones);
    let mut visited = vec![false; n_bones];
    let mut q_topo = VecDeque::new();
    for (b, bone) in rig.skeleton.bones.iter().enumerate() {
        if bone.parent < 0 || (bone.parent as usize) >= n_bones || (bone.parent as usize) == b {
            visited[b] = true;
            q_topo.push_back(b);
        }
    }
    let mut next_seed = 0usize;
    loop {
        while let Some(b) = q_topo.pop_front() {
            topo_order.push(b);
            for &c in &children[b] {
                if c < n_bones && c != b && !visited[c] {
                    visited[c] = true;
                    q_topo.push_back(c);
                }
            }
        }
        // Break any disconnected parent cycles so every bone enters `topo_order` once.
        while next_seed < n_bones && visited[next_seed] {
            next_seed += 1;
        }
        if next_seed >= n_bones {
            break;
        }
        visited[next_seed] = true;
        q_topo.push_back(next_seed);
    }

    let mut subtree_bones = vec![Vec::new(); n_bones];
    let mut is_in_subtree = vec![vec![false; n_bones]; n_bones];
    for root_b in 0..n_bones {
        let mut stack = vec![root_b];
        while let Some(d) = stack.pop() {
            if is_in_subtree[root_b][d] {
                continue;
            }
            is_in_subtree[root_b][d] = true;
            subtree_bones[root_b].push(d);
            for &c in &children[d] {
                stack.push(c);
            }
        }
    }

    let mut subtree_verts = vec![Vec::new(); n_bones];
    for (u, infs) in rig.weights.iter().enumerate() {
        for b in 0..n_bones {
            if infs.iter().any(|&(d, w)| w >= 0.05 && is_in_subtree[b][d]) {
                subtree_verts[b].push(u);
            }
        }
    }

    TreeMeta {
        topo_order,
        subtree_bones,
        is_in_subtree,
        subtree_verts,
    }
}

/// Optimize each non-root bone's constant parent-relative bind offset (`bind_local_t[b]`)
/// directly across all `F` frames (`min || J(f,u) * delta - res ||^2 + prior`),
/// keeping cumulative joint drift within `0.045 * height` of `ref_bind_globals`.
fn optimize_pinned_bind_offsets(
    welded: &WeldedMesh,
    rig: &mut RigTransferOutput,
    ref_bind_globals: &[Transform3],
    height: f32,
) {
    let n_bones = rig.skeleton.bones.len();
    let f_count = welded.frame_count();
    let nw = welded.vert_count();
    if n_bones < 2 || f_count < 2 || nw == 0 {
        return;
    }

    let meta = build_tree_meta(rig);
    let max_local_shift = 0.050 * height;
    let max_world_shift = 0.065 * height;
    let root_unskinned = !rig.skin_allowed[0];

    let mut deltas_all: Vec<Vec<Transform3>> = (0..f_count)
        .map(|f| {
            let pose_f: Vec<Transform3> = (0..n_bones).map(|b| rig.bone_poses[b][f]).collect();
            skin_deltas(&rig.bind_globals, &pose_f)
        })
        .collect();
    let mut pred: Vec<Vec<[f32; 3]>> = (0..f_count)
        .map(|f| {
            (0..nw)
                .map(|u| eval_single_vertex(rig.bind_positions[u], &rig.weights[u], &deltas_all[f]))
                .collect()
        })
        .collect();

    for &b in &meta.topo_order {
        let parent = rig.skeleton.bones[b].parent;
        if b == 0 || parent < 0 || parent as usize >= n_bones || parent as usize == b {
            continue;
        }
        let p = parent as usize;
        // Skip offset tuning directly under an unskinned virtual root (`Bip01 -> Pelvis`),
        // since root's 6-DOF track already places `Pelvis` freely on every frame.
        if p == 0 && root_unskinned {
            continue;
        }
        if meta.subtree_verts[b].len() < 3 {
            continue;
        }
        let r_bp = rig.bind_globals[p].0;
        let rt_bp = mat3_transpose(&r_bp);

        // Precompute `R_bind[d]^T * R_bind[p]` per descendant `d` in subtree(b).
        let sub_list = &meta.subtree_bones[b];
        let mut sub_idx = vec![None; n_bones];
        let mut mat_d = Vec::with_capacity(sub_list.len());
        for (idx, &d) in sub_list.iter().enumerate() {
            sub_idx[d] = Some(idx);
            mat_d.push(mat3_mul(&mat3_transpose(&rig.bind_globals[d].0), &r_bp));
        }

        let cur_local_t = mat3_mul_vec(&rt_bp, sub3(rig.bind_globals[b].1, rig.bind_globals[p].1));
        let ref_local_t = mat3_mul_vec(
            &mat3_transpose(&ref_bind_globals[p].0),
            sub3(ref_bind_globals[b].1, ref_bind_globals[p].1),
        );
        let delta_prior = sub3(ref_local_t, cur_local_t);

        let lambda = 0.0015 * (f_count as f64) * (meta.subtree_verts[b].len().max(1) as f64);
        let irls_s2 = (0.025 * height as f64).max(0.5).powi(2);
        let mut h = [[0.0f64; 3]; 3];
        let mut g = [0.0f64; 3];
        for r in 0..3 {
            h[r][r] = lambda;
            g[r] = lambda * delta_prior[r] as f64;
        }

        let mut r_diff = vec![[[0.0f64; 3]; 3]; sub_list.len()];
        for (f, frame_pts) in welded.frames.iter().enumerate() {
            let rp_f = rig.bone_poses[p][f].0;
            for (idx, &d) in sub_list.iter().enumerate() {
                let rm = mat3_mul(&rig.bone_poses[d][f].0, &mat_d[idx]);
                for r in 0..3 {
                    for c in 0..3 {
                        r_diff[idx][r][c] = rp_f[r][c] as f64 - rm[r][c] as f64;
                    }
                }
            }

            for &u in &meta.subtree_verts[b] {
                let mut j = [[0.0f64; 3]; 3];
                for &(d, wt) in &rig.weights[u] {
                    if let Some(idx) = sub_idx[d] {
                        let wf = wt as f64;
                        for r in 0..3 {
                            for c in 0..3 {
                                j[r][c] += wf * r_diff[idx][r][c];
                            }
                        }
                    }
                }
                let res = [
                    (frame_pts[u][0] - pred[f][u][0]) as f64,
                    (frame_pts[u][1] - pred[f][u][1]) as f64,
                    (frame_pts[u][2] - pred[f][u][2]) as f64,
                ];
                let e2 = res[0] * res[0] + res[1] * res[1] + res[2] * res[2];
                let wf = 1.0 / (1.0 + e2 / irls_s2);
                for r in 0..3 {
                    for k in 0..3 {
                        g[r] += wf * j[k][r] * res[k];
                        for c in 0..3 {
                            h[r][c] += wf * j[k][r] * j[k][c];
                        }
                    }
                }
            }
        }

        let Some(delta_raw) = solve_3x3_f64(h, g) else {
            continue;
        };
        // Clamp parent-relative bone length change so ancestor shifts do not
        // starve descendant joint budgets, plus a gentle world guard.
        let cand_local = add3(cur_local_t, delta_raw);
        let loc_diff = dist3(cand_local, ref_local_t);
        let clamped_local = if loc_diff > max_local_shift {
            let d = sub3(cand_local, ref_local_t);
            let s = max_local_shift / loc_diff;
            add3(ref_local_t, [d[0] * s, d[1] * s, d[2] * s])
        } else {
            cand_local
        };
        let mut cand_bind_b = add3(rig.bind_globals[p].1, mat3_mul_vec(&r_bp, clamped_local));
        let ref_b = ref_bind_globals[b].1;
        let world_shift = dist3(cand_bind_b, ref_b);
        if world_shift > max_world_shift {
            let d = sub3(cand_bind_b, ref_b);
            let s = max_world_shift / world_shift;
            cand_bind_b = add3(ref_b, [d[0] * s, d[1] * s, d[2] * s]);
        }
        let delta_w_bind = sub3(cand_bind_b, rig.bind_globals[b].1);
        let delta_loc = mat3_mul_vec(&rt_bp, delta_w_bind);
        if (delta_loc[0] * delta_loc[0] + delta_loc[1] * delta_loc[1] + delta_loc[2] * delta_loc[2])
            < 1e-10
        {
            continue;
        }

        // Verify Cauchy-weighted SSE reduction over `subtree_verts[b]` before applying.
        let mut sse_before = 0.0f64;
        let mut sse_after = 0.0f64;
        let mut r_diff_f32 = vec![[[0.0f32; 3]; 3]; sub_list.len()];
        for (f, frame_pts) in welded.frames.iter().enumerate() {
            let rp_f = rig.bone_poses[p][f].0;
            for (idx, &d) in sub_list.iter().enumerate() {
                let rm = mat3_mul(&rig.bone_poses[d][f].0, &mat_d[idx]);
                for r in 0..3 {
                    for c in 0..3 {
                        r_diff_f32[idx][r][c] = rp_f[r][c] - rm[r][c];
                    }
                }
            }
            for &u in &meta.subtree_verts[b] {
                let mut dp = [0.0f32; 3];
                for &(d, wt) in &rig.weights[u] {
                    if let Some(idx) = sub_idx[d] {
                        let v = mat3_mul_vec(&r_diff_f32[idx], delta_loc);
                        dp[0] += wt * v[0];
                        dp[1] += wt * v[1];
                        dp[2] += wt * v[2];
                    }
                }
                let tgt = frame_pts[u];
                let old_p = pred[f][u];
                let mut e2_0 = 0.0f64;
                let mut e2_1 = 0.0f64;
                for c in 0..3 {
                    let e0 = (tgt[c] - old_p[c]) as f64;
                    let e1 = (tgt[c] - (old_p[c] + dp[c])) as f64;
                    e2_0 += e0 * e0;
                    e2_1 += e1 * e1;
                }
                let wf = 1.0 / (1.0 + e2_0 / irls_s2);
                sse_before += wf * e2_0;
                sse_after += wf * e2_1;
            }
        }
        if sse_after + 1e-4 >= sse_before {
            continue;
        }

        // Commit joint shift uniformly to bind & posed positions across `subtree(b)`.
        for &d in sub_list {
            rig.bind_globals[d].1 = add3(rig.bind_globals[d].1, delta_w_bind);
        }
        for f in 0..f_count {
            let delta_pose = mat3_mul_vec(&rig.bone_poses[p][f].0, delta_loc);
            for &d in sub_list {
                rig.bone_poses[d][f].1 = add3(rig.bone_poses[d][f].1, delta_pose);
                let (rb, tb) = rig.bind_globals[d];
                let (rp, tp) = rig.bone_poses[d][f];
                let rd = mat3_mul(&rp, &mat3_transpose(&rb));
                let td = sub3(tp, mat3_mul_vec(&rd, tb));
                deltas_all[f][d] = (rd, td);
            }
            for &u in &meta.subtree_verts[b] {
                pred[f][u] =
                    eval_single_vertex(rig.bind_positions[u], &rig.weights[u], &deltas_all[f]);
            }
        }
    }
}

/// Whole-subtree hierarchical cyclic coordinate descent for `GameReady` (`rigid_bone_lengths`):
/// keeps every non-root bone locked at its exact bind-pose offset from its parent,
/// optimizes root `(R, t)` rigidly over the body, then sweeps top-down solving each
/// joint's exact `SO(3)` rotation around its parent pivot across its entire descendant subtree.
fn update_bone_transforms_pinned_subtree(welded: &WeldedMesh, rig: &mut RigTransferOutput) {
    let n_bones = rig.skeleton.bones.len();
    let f_count = welded.frame_count();
    let nw = welded.vert_count();
    if n_bones == 0 || f_count == 0 || nw == 0 {
        return;
    }

    let meta = build_tree_meta(rig);

    let mut bind_local_t = vec![[0.0f32; 3]; n_bones];
    for (b, bone) in rig.skeleton.bones.iter().enumerate() {
        if bone.parent >= 0 && (bone.parent as usize) < n_bones && bone.parent as usize != b {
            let (rp, tp) = rig.bind_globals[bone.parent as usize];
            let (_, tb) = rig.bind_globals[b];
            bind_local_t[b] = mat3_mul_vec(&mat3_transpose(&rp), sub3(tb, tp));
        } else {
            bind_local_t[b] = rig.bind_globals[b].1;
        }
    }

    let root_has_verts = rig
        .weights
        .iter()
        .filter(|infs| infs.iter().any(|&(b, w)| b == 0 && w >= 0.25))
        .count()
        >= 3;
    let is_core_bone: Vec<bool> = rig
        .skeleton
        .bones
        .iter()
        .enumerate()
        .map(|(b, bone)| {
            if root_has_verts {
                b == 0
            } else {
                let nl = bone.name.to_ascii_lowercase();
                nl.contains("pelvis") || nl.contains("hips") || nl.contains("spine")
            }
        })
        .collect();
    let root_vert_is_core: Vec<bool> = (0..nw)
        .map(|u| {
            rig.weights[u]
                .iter()
                .any(|&(b, w)| w >= 0.25 && is_core_bone[b])
        })
        .collect();

    let mut pred = vec![[0.0f32; 3]; nw];
    let mut src_r = Vec::with_capacity(nw);
    let mut dst_r = Vec::with_capacity(nw);
    let mut w_r = Vec::with_capacity(nw);
    let mut src_p = Vec::with_capacity(nw);
    let mut dst_p = Vec::with_capacity(nw);
    let mut w_p = Vec::with_capacity(nw);

    for f in 0..f_count {
        let src_frame = &welded.frames[f];
        let mut frame_pose: Vec<Transform3> = (0..n_bones).map(|b| rig.bone_poses[b][f]).collect();

        // Enforce exact pinned translations top-down from root.
        for &b in &meta.topo_order {
            let parent = rig.skeleton.bones[b].parent;
            if parent >= 0 && (parent as usize) < n_bones && parent as usize != b {
                let (rp, tp) = frame_pose[parent as usize];
                frame_pose[b].1 = add3(tp, mat3_mul_vec(&rp, bind_local_t[b]));
            }
        }

        let mut deltas = skin_deltas(&rig.bind_globals, &frame_pose);
        for ((p_out, &p0), w) in pred
            .iter_mut()
            .zip(rig.bind_positions.iter())
            .zip(rig.weights.iter())
        {
            *p_out = eval_single_vertex(p0, w, &deltas);
        }

        for sweep in 0..12 {
            let mut max_step_cos = 0.0f32;
            // Root rigid (R, t) polish preserving all internal bone lengths.
            if nw >= 3 {
                src_r.clear();
                dst_r.clear();
                w_r.clear();
                let limb_w = if sweep == 0 { 0.1 } else { 0.25 };
                src_r.extend_from_slice(&pred);
                dst_r.extend_from_slice(src_frame);
                w_r.extend(
                    root_vert_is_core
                        .iter()
                        .map(|&is_core| if is_core { 1.0 } else { limb_w }),
                );
                if let Some((dr, dt)) = fit_rigid_horn_opt(&src_r, &dst_r, &w_r) {
                    let tr_dr = (dr[0][0] + dr[1][1] + dr[2][2] - 1.0) * 0.5;
                    max_step_cos = max_step_cos.max((1.0 - tr_dr).max(0.0));
                    for b in 0..n_bones {
                        let (r_old, t_old) = frame_pose[b];
                        let r_new = mat3_mul(&dr, &r_old);
                        let t_new = add3(mat3_mul_vec(&dr, t_old), dt);
                        frame_pose[b] = (r_new, t_new);
                        let (rb, tb) = rig.bind_globals[b];
                        let rd = mat3_mul(&r_new, &mat3_transpose(&rb));
                        let td = sub3(t_new, mat3_mul_vec(&rd, tb));
                        deltas[b] = (rd, td);
                    }
                    for p_out in &mut pred {
                        *p_out = add3(mat3_mul_vec(&dr, *p_out), dt);
                    }
                }
            }

            // Alternate top-down and bottom-up whole-subtree SO(3) sweeps.
            let n_topo = meta.topo_order.len();
            for step_idx in 0..n_topo {
                let b = if sweep % 2 == 0 {
                    meta.topo_order[step_idx]
                } else {
                    meta.topo_order[n_topo - 1 - step_idx]
                };
                let parent = rig.skeleton.bones[b].parent;
                if parent < 0 || parent as usize >= n_bones || parent as usize == b {
                    continue;
                }
                if meta.subtree_verts[b].len() < 2 {
                    continue;
                }
                let pivot = frame_pose[b].1;
                src_p.clear();
                dst_p.clear();
                w_p.clear();

                for &u in &meta.subtree_verts[b] {
                    let p0 = rig.bind_positions[u];
                    let mut w_sub = 0.0f32;
                    let mut acc_sub = [0.0f32; 3];
                    for &(d, w) in &rig.weights[u] {
                        if meta.is_in_subtree[b][d] {
                            let (rd, td) = deltas[d];
                            let tp = mat3_mul_vec(&rd, p0);
                            acc_sub[0] += w * (tp[0] + td[0]);
                            acc_sub[1] += w * (tp[1] + td[1]);
                            acc_sub[2] += w * (tp[2] + td[2]);
                            w_sub += w;
                        }
                    }
                    if w_sub < 0.05 {
                        continue;
                    }
                    let sub_pt = [acc_sub[0] / w_sub, acc_sub[1] / w_sub, acc_sub[2] / w_sub];
                    let q = [
                        (src_frame[u][0] - (pred[u][0] - acc_sub[0])) / w_sub,
                        (src_frame[u][1] - (pred[u][1] - acc_sub[1])) / w_sub,
                        (src_frame[u][2] - (pred[u][2] - acc_sub[2])) / w_sub,
                    ];
                    src_p.push(sub_pt);
                    dst_p.push(q);
                    w_p.push(w_sub * w_sub);
                }
                if src_p.len() < 2 {
                    continue;
                }

                let reg = if src_p.len() < 6 { 5e-4 } else { 1e-4 };
                let delta_r = fit_rotation_horn_pinned(
                    &src_p,
                    &dst_p,
                    &w_p,
                    pivot,
                    pivot,
                    Some((&MAT3_IDENTITY, reg)),
                );
                let tr_d = (delta_r[0][0] + delta_r[1][1] + delta_r[2][2] - 1.0) * 0.5;
                let step_cos = (1.0 - tr_d).max(0.0);
                if step_cos < 5e-8 {
                    continue;
                }
                max_step_cos = max_step_cos.max(step_cos);

                for &d in &meta.subtree_bones[b] {
                    let (r_old, t_old) = frame_pose[d];
                    let r_new = mat3_mul(&delta_r, &r_old);
                    let t_new = add3(pivot, mat3_mul_vec(&delta_r, sub3(t_old, pivot)));
                    frame_pose[d] = (r_new, t_new);
                    let (rb, tb) = rig.bind_globals[d];
                    let rd = mat3_mul(&r_new, &mat3_transpose(&rb));
                    let td = sub3(t_new, mat3_mul_vec(&rd, tb));
                    deltas[d] = (rd, td);
                }
                for &u in &meta.subtree_verts[b] {
                    pred[u] = eval_single_vertex(rig.bind_positions[u], &rig.weights[u], &deltas);
                }
            }
            if sweep >= 2 && max_step_cos < 1e-6 {
                break;
            }
        }

        // Clean orthonormalization & exact FK length projection to eliminate float drift.
        for &b in &meta.topo_order {
            frame_pose[b].0 = quat_to_mat3(mat3_to_quat(&frame_pose[b].0));
            let parent = rig.skeleton.bones[b].parent;
            if parent >= 0 && (parent as usize) < n_bones && parent as usize != b {
                let (rp, tp) = frame_pose[parent as usize];
                frame_pose[b].1 = add3(tp, mat3_mul_vec(&rp, bind_local_t[b]));
            }
        }

        for (b, fp) in frame_pose.iter().enumerate() {
            rig.bone_poses[b][f] = *fp;
        }
    }
}

fn update_skin_weights(
    welded: &WeldedMesh,
    rig: &mut RigTransferOutput,
    rigid_head_locked: &[bool],
    max_inf: usize,
    height: f32,
    irls_weights: bool,
) {
    let n_bones = rig.skeleton.bones.len();
    let f_count = welded.frame_count();

    let deltas_per_frame: Vec<Vec<Transform3>> = (0..f_count)
        .map(|f| {
            let pose_f: Vec<Transform3> = (0..n_bones).map(|b| rig.bone_poses[b][f]).collect();
            skin_deltas(&rig.bind_globals, &pose_f)
        })
        .collect();
    let children = rig.skeleton.child_indices();
    let head_idx = rig.skeleton.bones.iter().position(|b| {
        let nl = b.name.to_ascii_lowercase();
        (nl == "head" || nl.ends_with(" head")) && !nl.contains("nub")
    });
    let irls_s2 = (0.025 * height as f64).max(0.5).powi(2);
    let mut frame_w = if irls_weights {
        vec![1.0f64; f_count]
    } else {
        Vec::new()
    };

    for (u, (&head_locked, &p0)) in rigid_head_locked
        .iter()
        .zip(rig.bind_positions.iter())
        .enumerate()
    {
        let dom = rig.weights[u][0].0;

        // Gather local candidate bones respecting tree-distance & L/R barrier.
        let mut cands: Vec<usize> = Vec::new();
        let mut push_cand = |b: usize| {
            if b < n_bones
                && rig.skin_allowed[b]
                && !is_incompat(&rig.bone_side, &rig.bone_dist, dom, b)
                && !is_distal_limb_mismatch(
                    &rig.skeleton.bones,
                    &rig.bone_side,
                    &rig.bone_dist,
                    dom,
                    b,
                )
                && !cands.contains(&b)
            {
                cands.push(b);
            }
        };

        if head_locked {
            let Some(hi) = head_idx else { continue };
            let has_aux_head = children[hi]
                .iter()
                .any(|&c| rig.skeleton.bones[c].name.starts_with("Aux_"));
            if !has_aux_head {
                continue;
            }
            push_cand(hi);
            for &c in &children[hi] {
                if rig.skeleton.bones[c].name.starts_with("Aux_") {
                    push_cand(c);
                }
            }
        } else {
            for &(b, _) in &rig.weights[u] {
                push_cand(b);
            }
            // Prioritize nearby Aux_* bones before neighbors so truncate(16) never drops Aux_*.
            let near_thresh = 0.16 * height;
            for b in 0..n_bones {
                if rig.skeleton.bones[b].name.starts_with("Aux_")
                    && dist3(p0, rig.bind_globals[b].1) <= near_thresh
                {
                    push_cand(b);
                }
            }
            let p_dom = rig.skeleton.bones[dom].parent;
            if p_dom >= 0 && (p_dom as usize) < n_bones && (p_dom as usize) != dom {
                let p_idx = p_dom as usize;
                push_cand(p_idx);
                for &sib in &children[p_idx] {
                    push_cand(sib);
                }
            }
            for &ch in &children[dom] {
                push_cand(ch);
            }
            for &(nb, _) in &welded.adj[u] {
                for &(b, _) in &rig.weights[nb] {
                    push_cand(b);
                }
            }
            for (b, &(_, bg_pos)) in rig.bind_globals.iter().enumerate().take(n_bones) {
                if dist3(p0, bg_pos) <= near_thresh {
                    push_cand(b);
                }
            }
        }
        if cands.len() <= 1 {
            continue;
        }
        if cands.len() > 16 {
            cands.truncate(16);
        }

        let fw_opt = if irls_weights {
            for (f, deltas) in deltas_per_frame.iter().enumerate() {
                let pred = eval_single_vertex(p0, &rig.weights[u], deltas);
                let tgt = welded.frames[f][u];
                let e2 = (pred[0] as f64 - tgt[0] as f64).powi(2)
                    + (pred[1] as f64 - tgt[1] as f64).powi(2)
                    + (pred[2] as f64 - tgt[2] as f64).powi(2);
                frame_w[f] = 1.0 / (1.0 + e2 / irls_s2);
            }
            Some(frame_w.as_slice())
        } else {
            None
        };

        // Compute current SSE to enforce monotonic decrease.
        let cur_sse = eval_vertex_sse(u, &rig.weights[u], p0, welded, &deltas_per_frame, fw_opt);

        // Solve sparse simplex-projected NNLS over `cands` via exact SMO.
        let mut active = solve_simplex_qp(
            u,
            &cands,
            Some(&rig.weights[u]),
            p0,
            welded,
            &deltas_per_frame,
            fw_opt,
        );
        let mut picked: Vec<(usize, f32)> = cands
            .iter()
            .copied()
            .zip(active.drain(..))
            .filter(|&(_, w)| w > 1e-4)
            .collect();
        picked.sort_by(|a, b| b.1.total_cmp(&a.1));

        // Enforce pairwise compatibility + sparsity cap `max_inf`.
        let mut sparse_cands = Vec::with_capacity(max_inf);
        for (b, _) in picked {
            if sparse_cands
                .iter()
                .all(|&other| !is_incompat(&rig.bone_side, &rig.bone_dist, b, other))
            {
                sparse_cands.push(b);
                if sparse_cands.len() == max_inf {
                    break;
                }
            }
        }
        if sparse_cands.is_empty() {
            continue;
        }

        let sparse_w = solve_simplex_qp(
            u,
            &sparse_cands,
            Some(&rig.weights[u]),
            p0,
            welded,
            &deltas_per_frame,
            fw_opt,
        );
        let mut new_infs: Vec<(usize, f32)> = sparse_cands
            .into_iter()
            .zip(sparse_w)
            .filter(|&(_, w)| w > 1e-4)
            .collect();
        new_infs.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        normalize_weights(&mut new_infs);

        let new_sse = eval_vertex_sse(u, &new_infs, p0, welded, &deltas_per_frame, fw_opt);
        if new_sse <= cur_sse + 1e-8 {
            rig.weights[u] = new_infs;
        }
    }
}

/// Minimize `w^T H w` over `{w >= 0, sum w = 1}` using exact pairwise SMO
/// coordinate line search where `H[j][k] = sum_f wf * dot(x_j(f) - y(f), x_k(f) - y(f))`.
fn solve_simplex_qp(
    u: usize,
    cands: &[usize],
    init_weights: Option<&[(usize, f32)]>,
    p0: [f32; 3],
    welded: &WeldedMesh,
    deltas_per_frame: &[Vec<Transform3>],
    frame_weights: Option<&[f64]>,
) -> Vec<f32> {
    let k = cands.len();
    if k == 0 {
        return Vec::new();
    }
    if k == 1 {
        return vec![1.0];
    }

    let mut h = vec![vec![0.0f64; k]; k];
    let mut diffs = Vec::with_capacity(k);
    for (f, deltas) in deltas_per_frame.iter().enumerate() {
        let wf = frame_weights.map_or(1.0, |fw| fw[f]);
        let y = welded.frames[f][u];
        diffs.clear();
        for &b in cands {
            let (rd, td) = deltas[b];
            let tp = mat3_mul_vec(&rd, p0);
            diffs.push([
                (tp[0] + td[0] - y[0]) as f64,
                (tp[1] + td[1] - y[1]) as f64,
                (tp[2] + td[2] - y[2]) as f64,
            ]);
        }
        for i in 0..k {
            for j in i..k {
                let d = wf
                    * (diffs[i][0] * diffs[j][0]
                        + diffs[i][1] * diffs[j][1]
                        + diffs[i][2] * diffs[j][2]);
                h[i][j] += d;
                if i != j {
                    h[j][i] += d;
                }
            }
        }
    }

    for (i, row) in h.iter_mut().enumerate() {
        row[i] += 1e-8;
    }

    // Initialize `w` from `init_weights` projected onto `cands`, else best single candidate.
    let mut w = vec![0.0f64; k];
    if let Some(init) = init_weights {
        let mut sum = 0.0f64;
        for (idx, &b) in cands.iter().enumerate() {
            if let Some(&(_, wt)) = init.iter().find(|&&(ob, _)| ob == b) {
                w[idx] = wt.max(0.0) as f64;
                sum += w[idx];
            }
        }
        if sum > 1e-8 {
            for val in &mut w {
                *val /= sum;
            }
        } else {
            let best_i = (0..k)
                .min_by(|&a, &b| h[a][a].total_cmp(&h[b][b]))
                .unwrap_or(0);
            w[best_i] = 1.0;
        }
    } else {
        let best_i = (0..k)
            .min_by(|&a, &b| h[a][a].total_cmp(&h[b][b]))
            .unwrap_or(0);
        w[best_i] = 1.0;
    }

    // Gradient `g = H * w`.
    let mut g = vec![0.0f64; k];
    for i in 0..k {
        let mut acc = 0.0f64;
        for j in 0..k {
            acc += h[i][j] * w[j];
        }
        g[i] = acc;
    }

    for _ in 0..40 {
        let mut i_min = 0usize;
        let mut g_min = f64::INFINITY;
        let mut j_max = 0usize;
        let mut g_max = f64::NEG_INFINITY;
        for idx in 0..k {
            if g[idx] < g_min {
                g_min = g[idx];
                i_min = idx;
            }
            if w[idx] > 1e-12 && g[idx] > g_max {
                g_max = g[idx];
                j_max = idx;
            }
        }
        if i_min == j_max || g_max - g_min <= 1e-10 {
            break;
        }
        let denom = h[i_min][i_min] + h[j_max][j_max] - 2.0 * h[i_min][j_max];
        let step = if denom > 1e-14 {
            ((g_max - g_min) / denom).clamp(0.0, w[j_max])
        } else {
            w[j_max]
        };
        if step <= 1e-14 {
            break;
        }
        w[i_min] += step;
        w[j_max] -= step;
        for r in 0..k {
            g[r] += step * (h[r][i_min] - h[r][j_max]);
        }
    }

    w.into_iter().map(|v| v as f32).collect()
}

fn sanitize_edge_weights(
    welded: &WeldedMesh,
    rig: &mut RigTransferOutput,
    rigid_head_locked: &[bool],
    height: f32,
) {
    let f_count = welded.frame_count();
    let n_bones = rig.skeleton.bones.len();
    let deltas_per_frame: Vec<Vec<Transform3>> = (0..f_count)
        .map(|f| {
            let pose_f: Vec<Transform3> = (0..n_bones).map(|b| rig.bone_poses[b][f]).collect();
            skin_deltas(&rig.bind_globals, &pose_f)
        })
        .collect();
    let sample_step = (f_count / 16).max(1);

    for _ in 0..3 {
        let mut changed = false;
        for (u, (&head_locked, adj_u)) in
            rigid_head_locked.iter().zip(welded.adj.iter()).enumerate()
        {
            if head_locked || adj_u.is_empty() {
                continue;
            }
            let dom_u = rig.weights[u][0].0;
            let has_bad_edge = adj_u.iter().any(|&(nb, _)| {
                let dom_nb = rig.weights[nb][0].0;
                if is_incompat(&rig.bone_side, &rig.bone_dist, dom_u, dom_nb) {
                    return true;
                }
                let d_bind = dist3(rig.bind_positions[u], rig.bind_positions[nb]).max(1e-3);
                (0..f_count).step_by(sample_step).any(|f| {
                    let pu = eval_single_vertex(
                        rig.bind_positions[u],
                        &rig.weights[u],
                        &deltas_per_frame[f],
                    );
                    let pv = eval_single_vertex(
                        rig.bind_positions[nb],
                        &rig.weights[nb],
                        &deltas_per_frame[f],
                    );
                    dist3(pu, pv) > (d_bind * 1.75).max(d_bind + 0.08 * height)
                })
            });
            if !has_bad_edge {
                continue;
            }
            let cur_sse = eval_vertex_sse(
                u,
                &rig.weights[u],
                rig.bind_positions[u],
                welded,
                &deltas_per_frame,
                None,
            );
            let mut best_sse = cur_sse;
            let mut best_w = None;
            for &(nb, _) in adj_u {
                let cand = &rig.weights[nb];
                let dom_c = cand[0].0;
                let incompat_cnt = adj_u
                    .iter()
                    .filter(|&&(m, _)| {
                        is_incompat(&rig.bone_side, &rig.bone_dist, dom_c, rig.weights[m][0].0)
                    })
                    .count();
                if incompat_cnt > 0 {
                    continue;
                }
                let s = eval_vertex_sse(
                    u,
                    cand,
                    rig.bind_positions[u],
                    welded,
                    &deltas_per_frame,
                    None,
                );
                if s < best_sse * 1.05 + 0.1 {
                    best_sse = s;
                    best_w = Some(cand.clone());
                }
            }
            if let Some(w_new) = best_w {
                rig.weights[u] = w_new;
                changed = true;
            } else {
                // Opposite-side bridge (e.g. L Thigh <-> R Thigh across groin on coarse UE1 meshes):
                // find common compatible neutral ancestor (`Pelvis`) and insert a smooth 60/40 blend
                // so neither vertex jumps straight across opposite thighs.
                let opp_nb = adj_u.iter().find_map(|&(nb, _)| {
                    let dom_nb = rig.weights[nb][0].0;
                    let s_u = rig.bone_side[dom_u];
                    let s_n = rig.bone_side[dom_nb];
                    (s_u != 0 && s_n != 0 && s_u != s_n).then_some(dom_nb)
                });
                if let Some(dom_nb) = opp_nb {
                    let mut anc = rig.skeleton.bones[dom_u].parent;
                    let mut guard = 0usize;
                    let mut common_neutral = None;
                    while anc >= 0 && (anc as usize) < n_bones && guard < n_bones {
                        let a = anc as usize;
                        if rig.skin_allowed[a]
                            && rig.bone_side[a] == 0
                            && !is_incompat(&rig.bone_side, &rig.bone_dist, a, dom_u)
                            && !is_incompat(&rig.bone_side, &rig.bone_dist, a, dom_nb)
                        {
                            common_neutral = Some(a);
                            break;
                        }
                        anc = rig.skeleton.bones[a].parent;
                        guard += 1;
                    }
                    if let Some(pa) = common_neutral {
                        let cand = if rig.weights[u].len() == 1 || rig.weights[u][0].1 > 0.70 {
                            vec![(pa, 0.60), (dom_u, 0.40)]
                        } else {
                            vec![(pa, 1.0)]
                        };
                        rig.weights[u] = cand;
                        changed = true;
                    }
                }
            }
        }
        if !changed {
            break;
        }
    }
}

fn detect_rigid_head_vertices(
    welded: &WeldedMesh,
    rig: &RigTransferOutput,
    height: f32,
) -> Vec<bool> {
    let head_idx = rig.skeleton.bones.iter().position(|b| {
        let nl = b.name.to_ascii_lowercase();
        (nl == "head" || nl.ends_with(" head")) && !nl.contains("nub")
    });
    let Some(hi) = head_idx else {
        return vec![false; welded.vert_count()];
    };
    let head_z = rig.bind_globals[hi].1[2];
    (0..welded.vert_count())
        .map(|u| {
            rig.weights[u][0].0 == hi
                && rig.weights[u][0].1 >= 0.90
                && rig.bind_positions[u][2] >= head_z + 0.015 * height
        })
        .collect()
}

fn eval_single_vertex(p0: [f32; 3], infs: &[(usize, f32)], deltas: &[Transform3]) -> [f32; 3] {
    let mut acc = [0.0f32; 3];
    for &(b, w) in infs {
        let (rd, td) = deltas[b];
        let tp = mat3_mul_vec(&rd, p0);
        acc[0] += w * (tp[0] + td[0]);
        acc[1] += w * (tp[1] + td[1]);
        acc[2] += w * (tp[2] + td[2]);
    }
    acc
}

fn eval_vertex_sse(
    u: usize,
    infs: &[(usize, f32)],
    p0: [f32; 3],
    welded: &WeldedMesh,
    deltas_per_frame: &[Vec<Transform3>],
    frame_weights: Option<&[f64]>,
) -> f32 {
    let mut sse = 0.0f64;
    for (f, deltas) in deltas_per_frame.iter().enumerate() {
        let wf = frame_weights.map_or(1.0, |fw| fw[f]);
        let pred = eval_single_vertex(p0, infs, deltas);
        let tgt = welded.frames[f][u];
        let dx = (pred[0] - tgt[0]) as f64;
        let dy = (pred[1] - tgt[1]) as f64;
        let dz = (pred[2] - tgt[2]) as f64;
        sse += wf * (dx * dx + dy * dy + dz * dz);
    }
    sse as f32
}

fn compute_vertex_rmse(welded: &WeldedMesh, rig: &RigTransferOutput) -> Vec<f32> {
    let nw = welded.vert_count();
    let f_count = welded.frame_count().max(1);
    let n_bones = rig.skeleton.bones.len();
    let mut sse = vec![0.0f64; nw];
    for (f, src_frame) in welded.frames.iter().enumerate() {
        let pose_f: Vec<Transform3> = (0..n_bones).map(|b| rig.bone_poses[b][f]).collect();
        let deltas = skin_deltas(&rig.bind_globals, &pose_f);
        for ((sse_u, &p0), (w, &tgt)) in sse
            .iter_mut()
            .zip(rig.bind_positions.iter())
            .zip(rig.weights.iter().zip(src_frame.iter()))
        {
            let pred = eval_single_vertex(p0, w, &deltas);
            let dx = (pred[0] - tgt[0]) as f64;
            let dy = (pred[1] - tgt[1]) as f64;
            let dz = (pred[2] - tgt[2]) as f64;
            *sse_u += dx * dx + dy * dy + dz * dz;
        }
    }
    sse.into_iter()
        .map(|s| (s / f_count as f64).sqrt() as f32)
        .collect()
}

fn mean_vertex_rmse(welded: &WeldedMesh, rig: &RigTransferOutput) -> f32 {
    let v = compute_vertex_rmse(welded, rig);
    v.iter().sum::<f32>() / v.len().max(1) as f32
}

fn is_incompat(bone_side: &[i8], bone_dist: &[Vec<usize>], b1: usize, b2: usize) -> bool {
    let opp = bone_side[b1] != 0 && bone_side[b2] != 0 && bone_side[b1] != bone_side[b2];
    bone_dist[b1][b2] >= 4 || opp
}

fn is_distal_limb_mismatch(
    bones: &[crate::ir::IrBone],
    bone_side: &[i8],
    bone_dist: &[Vec<usize>],
    dom: usize,
    b: usize,
) -> bool {
    if bone_side[dom] == 0 && bone_side[b] != 0 && bone_dist[dom][b] >= 2 {
        let nl = bones[b].name.to_ascii_lowercase();
        if nl.contains("calf")
            || nl.contains("foot")
            || nl.contains("toe")
            || nl.contains("forearm")
            || nl.contains("hand")
            || nl.contains("finger")
        {
            return true;
        }
    }
    false
}

fn short_region_name(bone_name: &str) -> String {
    let clean: String = bone_name
        .replace("Bip01 ", "")
        .replace("Aux_", "")
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect();
    if clean.is_empty() {
        "Core".into()
    } else {
        clean
    }
}

fn normalize_weights(infs: &mut Vec<(usize, f32)>) {
    let sum: f32 = infs.iter().map(|&(_, w)| w).sum();
    if sum > 1e-6 {
        for (_, w) in infs.iter_mut() {
            *w /= sum;
        }
    } else {
        *infs = vec![(0, 1.0)];
    }
}

fn add3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

fn sub3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
