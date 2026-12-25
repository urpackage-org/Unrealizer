// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Mode 1: reference-rig skeleton & weight transfer (UV-barycentric or
//! Procrustes + 3D surface) and per-frame bone pose fitting onto vertex frames.

use std::collections::{HashMap, VecDeque};

use crate::error::{ParseError, Result};
use crate::ir::{IrBone, IrSkeletalMesh, IrSkeleton};

use super::procrustes::{
    closest_pt_3d_tri, closest_pt_uv_tri, eval_fk, fit_rigid_horn_opt, fit_rotation_horn_pinned,
    fit_similarity_horn_opt, mat3_mul, mat3_mul_vec, mat3_transpose, skin_deltas, Mat3, Transform3,
    MAT3_IDENTITY,
};
use super::weld::{bounds, dist3, ranked_canonical_frames, WeldedMesh};
use super::VertexToSkeletalOptions;

/// Ground-truth reference data mapped into the target mesh's coordinate space
/// for oracle evaluation in [`super::metrics`].
#[derive(Debug, Clone)]
pub struct RefOracleData {
    /// Reference bone names corresponding 1:1 to `oracle_joints_pc`.
    pub oracle_joint_names: Vec<String>,
    /// Reference bone bind positions transformed into the vertex mesh's space.
    pub oracle_joints_pc: Vec<[f32; 3]>,
    /// Initial transferred weights per welded vertex (before SSDR refinement).
    pub oracle_weights: Vec<Vec<(usize, f32)>>,
    /// True when the reference has UV area and `median_uv_distance < 0.035`.
    pub shared_uv_atlas: bool,
    /// Median nearest-UV distance across welded vertices.
    pub median_uv_distance: f32,
}

/// Output of Mode 1 reference rig transfer & initial per-frame fit.
#[derive(Debug, Clone)]
pub struct RigTransferOutput {
    pub skeleton: IrSkeleton,
    pub bind_globals: Vec<Transform3>,
    pub bind_positions: Vec<[f32; 3]>,
    pub bind_frame: usize,
    pub weights: Vec<Vec<(usize, f32)>>,
    /// World bone transforms `bone_poses[bone][frame] = (R, t)` in PC mesh space.
    pub bone_poses: Vec<Vec<Transform3>>,
    pub bone_side: Vec<i8>,
    pub bone_dist: Vec<Vec<usize>>,
    /// Which bones are permitted to receive skin weights (false for collapsed
    /// leaves, dummies, props, and `Bone_weapon`).
    pub skin_allowed: Vec<bool>,
    pub oracle: RefOracleData,
}

pub(crate) struct OracleTransfer {
    pub best_frame: usize,
    pub ref_bind_pc: Vec<Transform3>,
    pub bone_side: Vec<i8>,
    pub bone_dist: Vec<Vec<usize>>,
    pub bone_collapse: Vec<usize>,
    pub skin_allowed: Vec<bool>,
    pub shared_uv_atlas: bool,
    pub median_uv_distance: f32,
    pub weld_infs: Vec<Vec<(usize, f32)>>,
    pub oracle_weights: Vec<Vec<(usize, f32)>>,
    pub weld_target_bind: Vec<[f32; 3]>,
    pub weld_target_bone: Vec<usize>,
    pub weld_target_raw_bone: Vec<usize>,
    pub weld_uv_dist: Vec<f32>,
    pub weld_match_err: Vec<f32>,
}

/// Align `ref_rig` onto `welded`'s cleanest matching upright frame and
/// transfer UV/3D surface correspondence weights and bind joint positions.
pub(crate) fn transfer_oracle_correspondence(
    welded: &WeldedMesh,
    ref_rig: &IrSkeletalMesh,
    max_inf: usize,
    inpaint: bool,
) -> Result<OracleTransfer> {
    let n_bones = ref_rig.skeleton.bones.len();
    let n_ref = ref_rig.vertices.len();
    if n_bones == 0 || n_ref == 0 {
        return Err(ParseError::InvalidData {
            offset: 0,
            message: "reference rig has no bones or vertices".into(),
        });
    }
    validate_skeleton_acyclic(&ref_rig.skeleton)?;
    for bone in &ref_rig.skeleton.bones {
        if !bone.bind_translation.into_iter().all(f32::is_finite)
            || !bone.bind_rotation.into_iter().all(f32::is_finite)
        {
            return Err(ParseError::InvalidData {
                offset: 0,
                message: format!(
                    "reference bone {} has a non-finite bind transform",
                    bone.name
                ),
            });
        }
    }
    let mut ref_pts = Vec::with_capacity(n_ref);
    for (i, v) in ref_rig.vertices.iter().enumerate() {
        if !v.position.into_iter().all(f32::is_finite) {
            return Err(ParseError::InvalidData {
                offset: 0,
                message: format!("reference vertex {i} has a non-finite position"),
            });
        }
        ref_pts.push(v.position);
    }

    let ref_bind = eval_fk(&ref_rig.skeleton, None);
    let (ref_lo, ref_hi) = bounds(&ref_pts);
    let ref_h = (ref_hi[2] - ref_lo[2]).max(1e-4);

    let ref_slots = vertex_skin_slots(ref_rig);
    let mut ref_tris_by_slot: HashMap<i32, Vec<[usize; 3]>> = HashMap::new();
    let mut all_ref_tris: Vec<[usize; 3]> = Vec::new();
    for sec in &ref_rig.sections {
        let skin = usize::try_from(sec.material_index)
            .ok()
            .and_then(|i| ref_rig.materials.get(i))
            .map_or(sec.material_index, |m| m.skin_index);
        let start = (sec.first_index as usize).min(ref_rig.indices.len());
        let end = start
            .saturating_add(sec.index_count as usize)
            .min(ref_rig.indices.len());
        for tri in ref_rig.indices[start..end].as_chunks::<3>().0 {
            let t = [tri[0] as usize, tri[1] as usize, tri[2] as usize];
            if t[0].max(t[1]).max(t[2]) < n_ref {
                ref_tris_by_slot.entry(skin).or_default().push(t);
                all_ref_tris.push(t);
            }
        }
    }
    if all_ref_tris.is_empty() {
        for tri in ref_rig.indices.as_chunks::<3>().0 {
            let t = [tri[0] as usize, tri[1] as usize, tri[2] as usize];
            if t[0].max(t[1]).max(t[2]) < n_ref {
                ref_tris_by_slot.entry(0).or_default().push(t);
                all_ref_tris.push(t);
            }
        }
    }

    let bone_side = classify_bone_sides(&ref_rig.skeleton);
    let bone_dist = skeleton_tree_distances(&ref_rig.skeleton);
    let (bone_collapse, skin_allowed) = build_bone_collapse(&ref_rig.skeleton);

    let ref_vert_side: Vec<i8> = ref_rig
        .vertices
        .iter()
        .map(|v| {
            v.influences
                .iter()
                .max_by(|a, b| a.weight.total_cmp(&b.weight))
                .and_then(|i| bone_side.get(i.bone as usize).copied())
                .unwrap_or(0)
        })
        .collect();

    // Check coarse UV overlap against all reference triangles (ignoring slot IDs,
    // since UE1 MultiSkins offsets like `[1,2,3]` vs PS2 `[0,1,2]` can differ).
    let mut coarse_duvs = Vec::with_capacity(welded.vert_count());
    for wedges in &welded.vert_to_wedges {
        let mut best_d2 = f32::INFINITY;
        for &w in wedges {
            let uv = welded.wedge_uvs[w];
            for &t in &all_ref_tris {
                let (_, d2) = closest_pt_uv_tri(
                    uv,
                    ref_rig.vertices[t[0]].uv,
                    ref_rig.vertices[t[1]].uv,
                    ref_rig.vertices[t[2]].uv,
                );
                if d2 < best_d2 {
                    best_d2 = d2;
                }
            }
        }
        coarse_duvs.push(if best_d2.is_finite() {
            best_d2.sqrt()
        } else {
            1.0
        });
    }
    coarse_duvs.sort_by(|a, b| a.total_cmp(b));
    let coarse_med_duv = coarse_duvs
        .get(coarse_duvs.len() / 2)
        .copied()
        .unwrap_or(1.0);
    // Blank UVs can match perfectly without identifying a point on the surface.
    let has_uv_area = all_ref_tris.iter().any(|tri| {
        let [a, b, c] = tri.map(|i| ref_rig.vertices[i].uv.map(f64::from));
        let area = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
        area.is_finite() && area != 0.0
    });
    let direct_uv_ok = coarse_med_duv < 0.035 && has_uv_area;

    // Candidate upright frames from `welded`.
    let ranked = ranked_canonical_frames(welded);
    let cand_frames: Vec<usize> = ranked.iter().take(6).map(|&(f, _)| f).collect();

    let (mut ref_cx, mut ref_cy) = (0.0f32, 0.0f32);
    for p in &ref_pts {
        ref_cx += p[0];
        ref_cy += p[1];
    }
    ref_cx /= n_ref as f32;
    ref_cy /= n_ref as f32;

    let build_yaw_xform = |frame_pts: &[[f32; 3]], yaw_deg: f32| -> (f32, Mat3, [f32; 3]) {
        let (pc_lo, pc_hi) = bounds(frame_pts);
        let pc_h = (pc_hi[2] - pc_lo[2]).max(1e-4);
        let s = pc_h / ref_h;
        let (mut pc_cx, mut pc_cy) = (0.0f32, 0.0f32);
        for p in frame_pts {
            pc_cx += p[0];
            pc_cy += p[1];
        }
        pc_cx /= frame_pts.len().max(1) as f32;
        pc_cy /= frame_pts.len().max(1) as f32;

        let (sn, cs) = yaw_deg.to_radians().sin_cos();
        let r = [[cs, -sn, 0.0], [sn, cs, 0.0], [0.0, 0.0, 1.0]];
        let r_ref_c = mat3_mul_vec(&r, [ref_cx, ref_cy, ref_lo[2]]);
        let t = [
            pc_cx - s * r_ref_c[0],
            pc_cy - s * r_ref_c[1],
            pc_lo[2] - s * r_ref_c[2],
        ];
        (s, r, t)
    };

    let nw = welded.vert_count();
    let stride = (nw / 96).max(1);
    let yaw_score = |frame_pts: &[[f32; 3]], yaw_deg: f32, step: usize| -> f32 {
        let (s, r, t) = build_yaw_xform(frame_pts, yaw_deg);
        let pc_h = (bounds(frame_pts).1[2] - bounds(frame_pts).0[2]).max(1e-4);
        let transformed_ref: Vec<[f32; 3]> =
            ref_pts.iter().map(|&p| apply_sim(s, &r, t, p)).collect();
        let mut costs = Vec::with_capacity(nw.div_ceil(step));
        for vi in (0..nw).step_by(step) {
            let p = frame_pts[vi];
            let rep = welded.vert_to_wedges[vi][0];
            let uv = welded.wedge_uvs[rep];
            let mut best = f32::INFINITY;
            for (qi, &q) in transformed_ref.iter().enumerate() {
                let d3 = dist3(p, q) / pc_h;
                let c = if direct_uv_ok {
                    let quv = ref_rig.vertices[qi].uv;
                    let duv = (uv[0] - quv[0]).hypot(uv[1] - quv[1]);
                    d3 + 0.50 * duv
                } else {
                    d3
                };
                if c < best {
                    best = c;
                }
            }
            costs.push(best);
        }
        costs.sort_by(|a, b| a.total_cmp(b));
        costs.get(costs.len() / 2).copied().unwrap_or(1.0)
    };

    let mut best_frame = cand_frames[0];
    let mut best_yaw = 0.0f32;
    let mut best_score = f32::INFINITY;
    let mut frame_best: Vec<(usize, f32, f32)> = Vec::new();
    for &f in &cand_frames {
        let pts = &welded.frames[f];
        let mut f_yaw = 0.0f32;
        let mut f_sc = f32::INFINITY;
        for step_idx in 0..24 {
            let yaw = step_idx as f32 * 15.0;
            let sc = yaw_score(pts, yaw, stride);
            if sc < f_sc {
                f_sc = sc;
                f_yaw = yaw;
            }
        }
        frame_best.push((f, f_yaw, f_sc));
    }
    frame_best.sort_by(|a, b| a.2.total_cmp(&b.2));

    for &(f, coarse_yaw, _) in frame_best.iter().take(2) {
        let pts = &welded.frames[f];
        for delta in -15..=15 {
            let yaw = coarse_yaw + delta as f32;
            let sc = yaw_score(pts, yaw, 1);
            if sc < best_score {
                best_score = sc;
                best_yaw = yaw;
                best_frame = f;
            }
        }
    }

    let frame_pts = &welded.frames[best_frame];
    let (pc_lo, pc_hi) = bounds(frame_pts);
    let pc_h = (pc_hi[2] - pc_lo[2]).max(1e-4);
    let base_scale = pc_h / ref_h;
    let (mut sim_s, mut sim_r, mut sim_t) = build_yaw_xform(frame_pts, best_yaw);

    // Map PC material slots to reference slots using joint UV + 3D alignment
    // so shifted MultiSkins tables (e.g. `[1,2,3]` vs `[0,1,2]`) map cleanly.
    let pc_to_ref_slot = map_material_slots(
        welded,
        frame_pts,
        pc_h,
        ref_rig,
        &ref_pts,
        &ref_tris_by_slot,
        sim_s,
        &sim_r,
        sim_t,
    );

    // Recompute median UV distance using slot mapping.
    let mut mapped_duvs = Vec::with_capacity(nw);
    for wedges in &welded.vert_to_wedges {
        let mut best_d2 = f32::INFINITY;
        for &w in wedges {
            let uv = welded.wedge_uvs[w];
            let slot = pc_to_ref_slot
                .get(&welded.wedge_skin_index[w])
                .copied()
                .unwrap_or(welded.wedge_skin_index[w]);
            let tris = ref_tris_by_slot
                .get(&slot)
                .filter(|t| !t.is_empty())
                .unwrap_or(&all_ref_tris);
            for &t in tris {
                let (_, d2) = closest_pt_uv_tri(
                    uv,
                    ref_rig.vertices[t[0]].uv,
                    ref_rig.vertices[t[1]].uv,
                    ref_rig.vertices[t[2]].uv,
                );
                if d2 < best_d2 {
                    best_d2 = d2;
                }
            }
        }
        mapped_duvs.push(if best_d2.is_finite() {
            best_d2.sqrt()
        } else {
            1.0
        });
    }
    mapped_duvs.sort_by(|a, b| a.total_cmp(b));
    let median_uv_distance = mapped_duvs
        .get(mapped_duvs.len() / 2)
        .copied()
        .unwrap_or(1.0);
    let shared_uv_atlas = median_uv_distance < 0.035 && has_uv_area;

    // Refine global similarity alignment (s, R, t) via trimmed similarity Horn Procrustes.
    for _ in 0..3 {
        let ref_xformed: Vec<[f32; 3]> = ref_pts
            .iter()
            .map(|&p| apply_sim(sim_s, &sim_r, sim_t, p))
            .collect();
        let mut pairs: Vec<(f32, [f32; 3], [f32; 3])> = Vec::with_capacity(nw);
        for (vi, wedges) in welded.vert_to_wedges.iter().enumerate() {
            let p_pc = frame_pts[vi];
            let rep = wedges[0];
            let uv = welded.wedge_uvs[rep];
            let mapped_slot = pc_to_ref_slot
                .get(&welded.wedge_skin_index[rep])
                .copied()
                .unwrap_or(welded.wedge_skin_index[rep]);
            let has_slot = ref_tris_by_slot.contains_key(&mapped_slot);
            let mut best_cost = f32::INFINITY;
            let mut best_ref = [0.0f32; 3];
            let mut best_d3 = f32::INFINITY;
            for (qi, &p_ref_x) in ref_xformed.iter().enumerate() {
                if shared_uv_atlas && has_slot && ref_slots[qi] != mapped_slot {
                    continue;
                }
                let d3 = dist3(p_pc, p_ref_x) / pc_h;
                let cost = if shared_uv_atlas {
                    let quv = ref_rig.vertices[qi].uv;
                    let duv = (uv[0] - quv[0]).hypot(uv[1] - quv[1]);
                    d3 + 0.55 * duv
                } else {
                    d3
                };
                if cost < best_cost {
                    best_cost = cost;
                    best_ref = ref_pts[qi];
                    best_d3 = d3;
                }
            }
            pairs.push((best_d3, best_ref, p_pc));
        }
        pairs.sort_by(|a, b| a.0.total_cmp(&b.0));
        let take = ((pairs.len() * 3) / 4).max(3).min(pairs.len());
        let src_p: Vec<[f32; 3]> = pairs[..take].iter().map(|x| x.1).collect();
        let dst_p: Vec<[f32; 3]> = pairs[..take].iter().map(|x| x.2).collect();
        let w_p = vec![1.0f32; take];
        if let Some((ns, nr, nt)) = fit_similarity_horn_opt(&src_p, &dst_p, &w_p) {
            if ns.is_finite()
                && ns >= 0.70 * base_scale
                && ns <= 1.35 * base_scale
                && nr[2][2] > 0.75
            {
                sim_s = ns;
                sim_r = nr;
                sim_t = nt;
            }
        }
    }

    // Transform ref_rig vertices & bind globals into PC mesh space.
    let ref_pts_pc: Vec<[f32; 3]> = ref_pts
        .iter()
        .map(|&p| apply_sim(sim_s, &sim_r, sim_t, p))
        .collect();
    let ref_bind_pc: Vec<Transform3> = ref_bind
        .iter()
        .map(|&(rb, tb)| (mat3_mul(&sim_r, &rb), apply_sim(sim_s, &sim_r, sim_t, tb)))
        .collect();

    // Compute L/R lateral axis in PC space directly from sided reference bones.
    let (mid_pt, lat_axis) = compute_lateral_axis(&ref_bind_pc, &bone_side, &ref_pts_pc);
    let side_of = |p: [f32; 3], thresh: f32| -> i8 {
        let d = dot3(sub3(p, mid_pt), lat_axis);
        if d > thresh {
            -1 // Left
        } else if d < -thresh {
            1 // Right
        } else {
            0
        }
    };

    // Determine each welded vertex's L/R side across non-first frames (avoiding crossed StillSmFr[0]).
    let side_thresh = if shared_uv_atlas {
        0.04 * pc_h
    } else {
        0.015 * pc_h
    };
    let pc_side: Vec<i8> = (0..nw)
        .map(|vi| {
            let mut sum = [0.0f32; 3];
            let start_f = if welded.frame_count() > 1 { 1 } else { 0 };
            let cnt = (welded.frame_count() - start_f).max(1) as f32;
            for frame in welded.frames.iter().skip(start_f) {
                let p = frame[vi];
                sum[0] += p[0];
                sum[1] += p[1];
                sum[2] += p[2];
            }
            let avg = [sum[0] / cnt, sum[1] / cnt, sum[2] / cnt];
            side_of(avg, side_thresh)
        })
        .collect();

    // Correspondence transfer: UV barycentric (when shared_uv_atlas) or 3D closest-surface barycentric.
    let mut weld_infs: Vec<Vec<(usize, f32)>> = Vec::with_capacity(nw);
    let mut weld_target_bind: Vec<[f32; 3]> = Vec::with_capacity(nw);
    let mut weld_target_bone: Vec<usize> = Vec::with_capacity(nw);
    let mut weld_target_raw_bone: Vec<usize> = Vec::with_capacity(nw);
    let mut weld_uv_dist: Vec<f32> = Vec::with_capacity(nw);
    let mut weld_match_err: Vec<f32> = Vec::with_capacity(nw);
    let mut weld_match_tri: Vec<([usize; 3], [f32; 3])> = Vec::with_capacity(nw);

    for (vi, wedges) in welded.vert_to_wedges.iter().enumerate() {
        let p_pc = frame_pts[vi];
        let p_side = pc_side[vi];

        let mut best_cost = f32::INFINITY;
        let mut best_duv = 1.0f32;
        let mut best_tri = [0usize; 3];
        let mut best_bary = [1.0f32, 0.0, 0.0];

        if shared_uv_atlas {
            for &w in wedges {
                let uv = welded.wedge_uvs[w];
                let slot = pc_to_ref_slot
                    .get(&welded.wedge_skin_index[w])
                    .copied()
                    .unwrap_or(welded.wedge_skin_index[w]);
                let tris = ref_tris_by_slot
                    .get(&slot)
                    .filter(|t| !t.is_empty())
                    .unwrap_or(&all_ref_tris);
                for &t in tris {
                    let (bary, duv2) = closest_pt_uv_tri(
                        uv,
                        ref_rig.vertices[t[0]].uv,
                        ref_rig.vertices[t[1]].uv,
                        ref_rig.vertices[t[2]].uv,
                    );
                    let duv = duv2.sqrt();
                    if duv > best_cost {
                        continue;
                    }
                    let q_pc = bary_pos(&ref_pts_pc, t, bary);
                    let d3 = dist3(p_pc, q_pc) / pc_h;
                    let ts =
                        (ref_vert_side[t[0]] + ref_vert_side[t[1]] + ref_vert_side[t[2]]).signum();
                    let side_pen = if p_side != 0 && ts != 0 && p_side != ts {
                        0.35
                    } else {
                        0.0
                    };
                    let cost = duv + 0.55 * d3 + side_pen;
                    if cost.is_finite() && cost < best_cost {
                        best_cost = cost;
                        best_duv = duv;
                        best_tri = t;
                        best_bary = bary;
                    }
                }
            }
        } else if !all_ref_tris.is_empty() {
            for &t in &all_ref_tris {
                let (bary, d3_sq) =
                    closest_pt_3d_tri(p_pc, ref_pts_pc[t[0]], ref_pts_pc[t[1]], ref_pts_pc[t[2]]);
                let d3 = d3_sq.sqrt() / pc_h;
                let ts = (ref_vert_side[t[0]] + ref_vert_side[t[1]] + ref_vert_side[t[2]]).signum();
                let side_pen = if p_side != 0 && ts != 0 && p_side != ts {
                    0.35
                } else {
                    0.0
                };
                let cost = d3 + side_pen;
                if cost.is_finite() && cost < best_cost {
                    best_cost = cost;
                    best_tri = t;
                    best_bary = bary;
                }
            }
        }

        if !best_cost.is_finite() {
            if let Some((qi, d3)) = ref_pts_pc
                .iter()
                .enumerate()
                .map(|(qi, &q)| (qi, dist3(p_pc, q) / pc_h))
                .min_by(|a, b| a.1.total_cmp(&b.1))
            {
                best_tri = [qi, qi, qi];
                best_bary = [1.0, 0.0, 0.0];
                best_cost = d3;
            }
        }

        let tgt_bind = bary_pos(&ref_pts_pc, best_tri, best_bary);
        let mut bone_w: HashMap<usize, f32> = HashMap::new();
        let mut raw_bone_w: HashMap<usize, f32> = HashMap::new();
        for j in 0..3 {
            let bj = best_bary[j];
            if bj <= 1e-6 {
                continue;
            }
            for inf in &ref_rig.vertices[best_tri[j]].influences {
                let bi = inf.bone as usize;
                if bi < n_bones && inf.weight > 0.0 {
                    *raw_bone_w.entry(bi).or_insert(0.0) += bj * inf.weight;
                    let mapped = bone_collapse[bi];
                    *bone_w.entry(mapped).or_insert(0.0) += bj * inf.weight;
                }
            }
        }
        let raw_dom = raw_bone_w
            .into_iter()
            .max_by(|a, b| a.1.total_cmp(&b.1).then_with(|| b.0.cmp(&a.0)))
            .map(|(b, _)| b)
            .unwrap_or(0);

        let infs = normalize_top_k(bone_w, max_inf);
        let dom = infs[0].0;
        weld_infs.push(infs);
        weld_target_bind.push(tgt_bind);
        weld_target_bone.push(dom);
        weld_target_raw_bone.push(raw_dom);
        weld_uv_dist.push(best_duv);
        weld_match_err.push(best_cost);
        weld_match_tri.push((best_tri, best_bary));
    }

    if inpaint {
        inpaint_unreliable_weights(
            welded,
            frame_pts,
            &ref_pts_pc,
            &all_ref_tris,
            &weld_match_tri,
            &weld_uv_dist,
            shared_uv_atlas,
            max_inf,
            &mut weld_infs,
            &mut weld_target_bone,
            &mut weld_target_raw_bone,
        );
    }

    // Save pre-cleanup transferred weights for oracle metrics.
    let oracle_weights = weld_infs.clone();

    Ok(OracleTransfer {
        best_frame,
        ref_bind_pc,
        bone_side,
        bone_dist,
        bone_collapse,
        skin_allowed,
        shared_uv_atlas,
        median_uv_distance,
        weld_infs,
        oracle_weights,
        weld_target_bind,
        weld_target_bone,
        weld_target_raw_bone,
        weld_uv_dist,
        weld_match_err,
    })
}

/// Robust weight transfer (in testing): keep a transferred weight only where
/// the match is trustworthy (a close UV match on a shared atlas, or a close 3D
/// point whose surface faces the same way) and inpaint the rest smoothly over
/// the welded mesh. See [`crate::convert::weight_transfer`].
#[allow(clippy::too_many_arguments)]
fn inpaint_unreliable_weights(
    welded: &WeldedMesh,
    frame_pts: &[[f32; 3]],
    ref_pts_pc: &[[f32; 3]],
    ref_tris: &[[usize; 3]],
    matches: &[([usize; 3], [f32; 3])],
    uv_dist: &[f32],
    shared_uv_atlas: bool,
    max_inf: usize,
    weld_infs: &mut [Vec<(usize, f32)>],
    weld_target_bone: &mut [usize],
    weld_target_raw_bone: &mut [usize],
) {
    use crate::convert::weight_transfer::{inpaint_weights, vertex_normals, SurfaceMesh};
    let opts = crate::convert::weight_transfer::TransferOptions::default();
    let pc_normals = vertex_normals(frame_pts, &welded.triangles);
    let ref_normals = vertex_normals(ref_pts_pc, ref_tris);
    let (lo, hi) = bounds(frame_pts);
    let diag = dist3(lo, hi).max(1e-4);
    let max_dist = opts.max_distance_ratio * diag;
    let min_cos = opts.max_normal_angle_deg.to_radians().cos();
    let known: Vec<Option<Vec<(usize, f32)>>> = (0..weld_infs.len())
        .map(|vi| {
            let (tri, bary) = matches[vi];
            let q = bary_pos(ref_pts_pc, tri, bary);
            let mut n = [0.0f32; 3];
            for k in 0..3 {
                if let Some(rn) = ref_normals.get(tri[k]) {
                    for c in 0..3 {
                        n[c] += bary[k] * rn[c];
                    }
                }
            }
            let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt().max(1e-12);
            let pn = pc_normals[vi];
            let cos = (n[0] * pn[0] + n[1] * pn[1] + n[2] * pn[2]) / len;
            let close_3d = dist3(frame_pts[vi], q) <= max_dist && cos >= min_cos;
            let close_uv = shared_uv_atlas && uv_dist[vi] <= 0.01;
            (close_3d || close_uv).then(|| weld_infs[vi].clone())
        })
        .collect();
    let (filled, _) = inpaint_weights(
        SurfaceMesh {
            positions: frame_pts,
            triangles: &welded.triangles,
        },
        &known,
        weld_infs,
        max_inf,
    );
    for (vi, w) in filled.into_iter().enumerate() {
        if known[vi].is_some() || w.is_empty() {
            continue;
        }
        weld_target_bone[vi] = w[0].0;
        weld_target_raw_bone[vi] = w[0].0;
        weld_infs[vi] = w;
    }
}

/// Transfer `ref_rig`'s skeleton and skin weights onto `welded`, place bind
/// vertices onto `ref_rig`'s upright symmetric bind surface (with Horn
/// placement for non-UV-matched extras), and fit per-frame bone poses directly
/// to `welded.frames`.
pub fn fit_with_reference_rig(
    welded: &WeldedMesh,
    ref_rig: &IrSkeletalMesh,
    opts: &VertexToSkeletalOptions,
) -> Result<RigTransferOutput> {
    let max_inf = opts.max_influences.clamp(1, 8);
    let n_bones = ref_rig.skeleton.bones.len();
    let nw = welded.vert_count();
    let OracleTransfer {
        best_frame,
        ref_bind_pc,
        bone_side,
        bone_dist,
        bone_collapse,
        mut skin_allowed,
        shared_uv_atlas,
        median_uv_distance,
        mut weld_infs,
        oracle_weights,
        weld_target_bind,
        weld_target_bone,
        weld_target_raw_bone,
        weld_uv_dist,
        weld_match_err,
    } = transfer_oracle_correspondence(welded, ref_rig, max_inf, opts.weight_inpainting)?;

    let frame_pts = &welded.frames[best_frame];
    let (pc_lo, pc_hi) = bounds(frame_pts);
    let pc_h = (pc_hi[2] - pc_lo[2]).max(1e-4);

    // Pass A: Heal tiny cross-limb island clusters (<= 8 verts).
    let is_incompat = |b1: usize, b2: usize| -> bool {
        let opp_side = bone_side[b1] != 0 && bone_side[b2] != 0 && bone_side[b1] != bone_side[b2];
        bone_dist[b1][b2] >= 4 || opp_side
    };

    for _ in 0..4 {
        let dom_bone: Vec<usize> = weld_infs.iter().map(|infs| infs[0].0).collect();
        let mut visited = vec![false; nw];
        let mut changed = false;
        for start in 0..nw {
            if visited[start] {
                continue;
            }
            let b0 = dom_bone[start];
            let mut comp = Vec::new();
            let mut q = VecDeque::new();
            visited[start] = true;
            q.push_back(start);
            while let Some(u) = q.pop_front() {
                comp.push(u);
                for &(nb, _) in &welded.adj[u] {
                    if !visited[nb]
                        && !is_incompat(dom_bone[nb], b0)
                        && bone_dist[dom_bone[nb]][b0] <= 1
                    {
                        visited[nb] = true;
                        q.push_back(nb);
                    }
                }
            }
            if comp.len() > 8 {
                continue;
            }
            let mut boundary_nbs = Vec::new();
            for &u in &comp {
                for &(nb, _) in &welded.adj[u] {
                    if !comp.contains(&nb) {
                        boundary_nbs.push(nb);
                    }
                }
            }
            if boundary_nbs.is_empty()
                || !boundary_nbs.iter().any(|&nb| is_incompat(dom_bone[nb], b0))
            {
                continue;
            }
            if let Some(&nb_best) = boundary_nbs.iter().max_by_key(|&&nb| {
                let bn = dom_bone[nb];
                boundary_nbs.iter().filter(|&&m| dom_bone[m] == bn).count()
            }) {
                let new_infs = weld_infs[nb_best].clone();
                for &u in &comp {
                    weld_infs[u] = new_infs.clone();
                }
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    // Enforce pairwise bone compatibility within every vertex's own influence list
    // and ensure only skin-allowed bones remain.
    for infs in &mut weld_infs {
        let mut kept: Vec<(usize, f32)> = Vec::with_capacity(infs.len());
        for &(b, w) in infs.iter() {
            let mapped = if b < n_bones && !skin_allowed[b] {
                bone_collapse[b]
            } else {
                b
            };
            if kept.iter().all(|&(other, _)| !is_incompat(mapped, other)) {
                if let Some(entry) = kept.iter_mut().find(|(ob, _)| *ob == mapped) {
                    entry.1 += w;
                } else {
                    kept.push((mapped, w));
                }
            }
        }
        kept.sort_by(|a, b| b.1.total_cmp(&a.1));
        *infs = normalize_vec(kept);
    }

    // Collapse any non-core leaf/hand/foot/link bone with < 4 dominant vertices
    // (including 0-vert intermediate links like `Neck1` and virtual root `Bip01`)
    // onto an active skinned body bone.
    let mut dom_counts = vec![0usize; n_bones];
    for infs in &weld_infs {
        dom_counts[infs[0].0] += 1;
    }
    let mut sparse_collapse: Vec<usize> = (0..n_bones).collect();
    if n_bones > 1 && dom_counts[0] < 4 {
        if let Some(fb) = (1..n_bones).find(|&b| skin_allowed[b] && dom_counts[b] >= 4) {
            sparse_collapse[0] = fb;
            skin_allowed[0] = false;
        }
    }
    for b in 1..n_bones {
        if !skin_allowed[b] || dom_counts[b] >= 4 {
            continue;
        }
        let nl = ref_rig.skeleton.bones[b].name.to_ascii_lowercase();
        let is_core = nl.contains("pelvis")
            || nl.contains("hips")
            || nl.contains("spine")
            || nl.contains("head")
            || nl.contains("thigh")
            || nl.contains("calf")
            || nl.contains("upperarm")
            || nl.contains("forearm");
        if !is_core || dom_counts[b] == 0 {
            let mut visited = vec![false; n_bones];
            visited[b] = true;
            let mut cur = b;
            let mut target = None;
            while ref_rig.skeleton.bones[cur].parent >= 0 {
                let p = ref_rig.skeleton.bones[cur].parent as usize;
                if p >= n_bones || p == cur || visited[p] {
                    break;
                }
                visited[p] = true;
                if skin_allowed[p] {
                    target = Some(p);
                    break;
                }
                cur = p;
            }
            if let Some(p) = target {
                sparse_collapse[b] = p;
                skin_allowed[b] = false;
            }
        }
    }
    for infs in &mut weld_infs {
        let mut merged: HashMap<usize, f32> = HashMap::new();
        for &(b, w) in infs.iter() {
            let mb = sparse_collapse[b];
            *merged.entry(mb).or_insert(0.0) += w;
        }
        *infs = normalize_top_k(merged, max_inf);
    }

    // Per-bone Horn rigid Procrustes from canonical frame -> ref_rig bind surface.
    let mut bone_procrustes: Vec<Option<Transform3>> = vec![None; n_bones];
    for (b, slot) in bone_procrustes.iter_mut().enumerate() {
        let mut src_p = Vec::new();
        let mut dst_p = Vec::new();
        let mut w_p = Vec::new();
        for u in 0..nw {
            if weld_target_bone[u] != b {
                continue;
            }
            if let Some(&(_, w)) = weld_infs[u].iter().find(|&&(bi, _)| bi == b) {
                if w >= 0.30 {
                    let conf = 1.0 / (weld_match_err[u] + 0.02).powi(2);
                    let raw_boost = if weld_target_raw_bone[u] == b {
                        3.0
                    } else {
                        1.0
                    };
                    src_p.push(frame_pts[u]);
                    dst_p.push(weld_target_bind[u]);
                    w_p.push(w * conf * raw_boost);
                }
            }
        }
        if src_p.len() >= 4 {
            *slot = fit_rigid_horn_opt(&src_p, &dst_p, &w_p);
        }
    }

    let global_src: Vec<[f32; 3]> = frame_pts.to_vec();
    let global_dst: Vec<[f32; 3]> = weld_target_bind.clone();
    let global_w: Vec<f32> = weld_match_err
        .iter()
        .map(|&e| 1.0 / (e + 0.02).powi(2))
        .collect();
    let fallback_rt = fit_rigid_horn_opt(&global_src, &global_dst, &global_w)
        .unwrap_or((MAT3_IDENTITY, [0.0; 3]));

    let mut bone_rt: Vec<Transform3> = Vec::with_capacity(n_bones);
    for b in 0..n_bones {
        if let Some(rt) = bone_procrustes[b] {
            bone_rt.push(rt);
        } else {
            let mut cur = b;
            let mut visited = vec![false; n_bones];
            visited[cur] = true;
            let mut found = None;
            while ref_rig.skeleton.bones[cur].parent >= 0 {
                let p = ref_rig.skeleton.bones[cur].parent as usize;
                if p >= n_bones || p == cur || visited[p] {
                    break;
                }
                visited[p] = true;
                cur = p;
                if let Some(rt) = bone_procrustes[cur] {
                    found = Some(rt);
                    break;
                }
            }
            bone_rt.push(found.unwrap_or(fallback_rt));
        }
    }

    let apply_procrustes = |p0: [f32; 3], infs: &[(usize, f32)]| -> [f32; 3] {
        let mut acc = [0.0f32; 3];
        for &(b, w) in infs {
            let (rb, tb) = &bone_rt[b];
            let tp = mat3_mul_vec(rb, p0);
            acc[0] += w * (tp[0] + tb[0]);
            acc[1] += w * (tp[1] + tb[1]);
            acc[2] += w * (tp[2] + tb[2]);
        }
        acc
    };

    let mut bind_positions: Vec<[f32; 3]> = (0..nw)
        .map(|u| {
            let p_proc = apply_procrustes(frame_pts[u], &weld_infs[u]);
            if shared_uv_atlas
                && weld_uv_dist[u] < 0.035
                && weld_target_bone[u] == weld_infs[u][0].0
            {
                let a = (1.0 - weld_uv_dist[u] / 0.035).clamp(0.0, 1.0);
                let alpha = a * a * (3.0 - 2.0 * a);
                [
                    weld_target_bind[u][0] * alpha + p_proc[0] * (1.0 - alpha),
                    weld_target_bind[u][1] * alpha + p_proc[1] * (1.0 - alpha),
                    weld_target_bind[u][2] * alpha + p_proc[2] * (1.0 - alpha),
                ]
            } else {
                p_proc
            }
        })
        .collect();

    // Pass B: Edge-stretch & incompatibility cleanup on the upright bind surface.
    let frame_edge_len = |u: usize, v: usize| dist3(frame_pts[u], frame_pts[v]);
    for _ in 0..6 {
        let mut changed = false;
        for u in 0..nw {
            if welded.adj[u].is_empty() {
                continue;
            }
            let b_u = weld_infs[u][0].0;
            let edge_err = |pos_u: [f32; 3], bone_u: usize| -> (f32, bool) {
                let mut sum_err = 0.0f32;
                let mut bad = false;
                for &(nb, _) in &welded.adj[u] {
                    let d0 = frame_edge_len(u, nb);
                    let d1 = dist3(pos_u, bind_positions[nb]);
                    let b_nb = weld_infs[nb][0].0;
                    let inc = is_incompat(bone_u, b_nb);
                    sum_err += (d1 - d0).abs()
                        + if inc {
                            15.0 * bone_dist[bone_u][b_nb].max(4) as f32
                        } else {
                            0.0
                        };
                    if d1 > (d0 * 1.50).max(d0 + 0.06 * pc_h) || inc {
                        bad = true;
                    }
                }
                (sum_err, bad)
            };
            let (cur_err, is_bad) = edge_err(bind_positions[u], b_u);
            if !is_bad {
                continue;
            }
            let mut best_err = cur_err;
            #[allow(clippy::type_complexity)]
            let mut best_cand: Option<(Vec<(usize, f32)>, [f32; 3])> = None;
            for &(nb, _) in &welded.adj[u] {
                let cand_infs = &weld_infs[nb];
                let b_c = cand_infs[0].0;
                let cand_pos = apply_procrustes(frame_pts[u], cand_infs);
                let (e, _) = edge_err(cand_pos, b_c);
                if e + 0.25 < best_err {
                    best_err = e;
                    best_cand = Some((cand_infs.clone(), cand_pos));
                }
            }
            if let Some((ci, cp)) = best_cand {
                weld_infs[u] = ci;
                bind_positions[u] = cp;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    // Build initial skeleton copying ref_rig hierarchy (local bind transforms are finalized in `tracks.rs`
    // from `bind_globals`, so keep exact bone names and parent topology).
    let mut skeleton = IrSkeleton::new();
    for b in &ref_rig.skeleton.bones {
        skeleton.add_bone(IrBone::new(b.name.clone(), b.parent));
    }

    // Fit per-frame world bone poses `(R_b[f], t_b[f])` directly to `welded.frames[f]`.
    let bone_poses = fit_initial_bone_poses(
        welded,
        &skeleton,
        &ref_bind_pc,
        &bind_positions,
        &weld_infs,
        opts.rigid_bone_lengths,
    );

    let oracle_joint_names: Vec<String> = skeleton.bones.iter().map(|b| b.name.clone()).collect();
    let oracle_joints_pc = ref_bind_pc.iter().map(|&(_, t)| t).collect();

    let mut out = RigTransferOutput {
        skeleton,
        bind_globals: ref_bind_pc,
        bind_positions,
        bind_frame: best_frame,
        weights: weld_infs,
        bone_poses,
        bone_side,
        bone_dist,
        skin_allowed,
        oracle: RefOracleData {
            oracle_joint_names,
            oracle_joints_pc,
            oracle_weights,
            shared_uv_atlas,
            median_uv_distance,
        },
    };
    if !opts.rigid_bone_lengths {
        prune_unused_leaf_bones(&mut out);
    }
    Ok(out)
}

/// Prune dead unskinned leaf nubs (`Dummy*`, `Toe*`, `Finger*`, `Bone_*_shoulder`)
/// in `HighFidelity` / `Lossless` so `Aux_*` helper bones stay within tight
/// engine bone budgets (`<= 48-50` total bones) without changing active skinning.
pub(crate) fn prune_unused_leaf_bones(rig: &mut RigTransferOutput) {
    let n = rig.skeleton.bones.len();
    if n <= 1 {
        return;
    }
    let mut referenced = vec![false; n];
    for infs in &rig.weights {
        for &(b, w) in infs {
            if w > 0.0 && b < n {
                referenced[b] = true;
            }
        }
    }
    for infs in &rig.oracle.oracle_weights {
        for &(b, w) in infs {
            if w > 0.0 && b < n {
                referenced[b] = true;
            }
        }
    }

    let mut keep = vec![true; n];
    let children = rig.skeleton.child_indices();
    loop {
        let mut changed = false;
        for b in 1..n {
            if !keep[b] {
                continue;
            }
            let nl = rig.skeleton.bones[b].name.to_ascii_lowercase();
            let has_kept_child = children[b].iter().any(|&c| keep[c]);
            if !has_kept_child && !rig.skin_allowed[b] && !referenced[b] && nl != "bone_weapon" {
                keep[b] = false;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    if keep.iter().all(|&k| k) {
        return;
    }

    let mut old_to_new = vec![None; n];
    let mut new_skel = IrSkeleton::new();
    let mut new_bind = Vec::new();
    let mut new_poses = Vec::new();
    let mut new_side = Vec::new();
    let mut new_allowed = Vec::new();
    for (b, bone) in rig.skeleton.bones.iter().enumerate() {
        if !keep[b] {
            continue;
        }
        let new_idx = new_skel.bones.len();
        old_to_new[b] = Some(new_idx);
        let new_parent = if bone.parent >= 0 {
            old_to_new
                .get(bone.parent as usize)
                .and_then(|o| *o)
                .map_or(-1, |p| p as i32)
        } else {
            -1
        };
        new_skel.add_bone(IrBone::new(bone.name.clone(), new_parent));
        new_bind.push(rig.bind_globals[b]);
        new_poses.push(rig.bone_poses[b].clone());
        new_side.push(rig.bone_side[b]);
        new_allowed.push(rig.skin_allowed[b]);
    }

    let remap_infs = |infs: &mut Vec<(usize, f32)>| {
        for (b, _) in infs.iter_mut() {
            if let Some(nb) = old_to_new.get(*b).and_then(|o| *o) {
                *b = nb;
            } else {
                *b = 0;
            }
        }
    };
    for infs in &mut rig.weights {
        remap_infs(infs);
    }
    for infs in &mut rig.oracle.oracle_weights {
        remap_infs(infs);
    }

    rig.bone_dist = skeleton_tree_distances(&new_skel);
    rig.skeleton = new_skel;
    rig.bind_globals = new_bind;
    rig.bone_poses = new_poses;
    rig.bone_side = new_side;
    rig.skin_allowed = new_allowed;
}

/// Fit initial per-frame world bone transforms `bone_poses[b][f]` directly
/// from `bind_positions -> welded.frames[f]` via weighted Horn Procrustes +
/// Pelvis torso-core anchoring + optional hierarchical joint pinning.
pub(crate) fn fit_initial_bone_poses(
    welded: &WeldedMesh,
    skeleton: &IrSkeleton,
    bind_globals: &[Transform3],
    bind_positions: &[[f32; 3]],
    weights: &[Vec<(usize, f32)>],
    rigid_bone_lengths: bool,
) -> Vec<Vec<Transform3>> {
    let n_bones = skeleton.bones.len();
    let f_count = welded.frame_count();
    let mut bone_verts: Vec<Vec<(usize, f32)>> = vec![Vec::new(); n_bones];
    for (u, infs) in weights.iter().enumerate() {
        for &(b, w) in infs {
            if w >= 0.05 && b < n_bones {
                bone_verts[b].push((u, w));
            }
        }
    }

    // Torso core vertices (`Spine*`) used to prevent Pelvis planar flips.
    let mut torso_verts: Vec<(usize, f32)> = Vec::new();
    let is_pelvis: Vec<bool> = skeleton
        .bones
        .iter()
        .map(|b| {
            let nl = b.name.to_ascii_lowercase();
            nl.contains("pelvis") || nl.contains("hips")
        })
        .collect();
    for (b, bone) in skeleton.bones.iter().enumerate() {
        let nl = bone.name.to_ascii_lowercase();
        if nl.contains("spine") {
            for &(u, w) in &bone_verts[b] {
                if w >= 0.25 {
                    torso_verts.push((u, 0.06 * w));
                }
            }
        }
    }

    // Parent-relative local bind translations and rotations.
    let mut bind_local_t = Vec::with_capacity(n_bones);
    let mut bind_local_r = Vec::with_capacity(n_bones);
    for (b, bone) in skeleton.bones.iter().enumerate() {
        if bone.parent >= 0 && (bone.parent as usize) < b {
            let (rp, tp) = bind_globals[bone.parent as usize];
            let (rb, tb) = bind_globals[b];
            let rt_p = mat3_transpose(&rp);
            bind_local_t.push(mat3_mul_vec(&rt_p, sub3(tb, tp)));
            bind_local_r.push(mat3_mul(&rt_p, &rb));
        } else {
            bind_local_t.push(bind_globals[b].1);
            bind_local_r.push(bind_globals[b].0);
        }
    }

    let mut poses = vec![vec![(MAT3_IDENTITY, [0.0f32; 3]); f_count]; n_bones];
    let children = skeleton.child_indices();
    let root_anchor_child: Option<usize> = if n_bones > 1 && bone_verts[0].len() < 3 {
        (1..n_bones).find(|&b| bone_verts[b].len() >= 3)
    } else {
        None
    };

    for (f, dst_pts) in welded.frames.iter().enumerate() {
        // First pass: free Horn Procrustes per bone (gives child joint positions for pinned pass).
        let mut free_poses = vec![(MAT3_IDENTITY, [0.0f32; 3]); n_bones];
        let mut has_free = vec![false; n_bones];
        for b in 0..n_bones {
            let mut src_p = Vec::new();
            let mut dst_p = Vec::new();
            let mut w_p = Vec::new();
            for &(u, w) in &bone_verts[b] {
                src_p.push(bind_positions[u]);
                dst_p.push(dst_pts[u]);
                w_p.push(w * w);
            }
            if is_pelvis[b] && !torso_verts.is_empty() {
                for &(u, aw) in &torso_verts {
                    src_p.push(bind_positions[u]);
                    dst_p.push(dst_pts[u]);
                    w_p.push(aw);
                }
            }
            if src_p.len() >= 3 {
                if let Some((r_skin, t_skin)) = fit_rigid_horn_opt(&src_p, &dst_p, &w_p) {
                    let (rb, tb) = bind_globals[b];
                    let r_pose = mat3_mul(&r_skin, &rb);
                    let r_tb = mat3_mul_vec(&r_skin, tb);
                    let t_pose = [
                        r_tb[0] + t_skin[0],
                        r_tb[1] + t_skin[1],
                        r_tb[2] + t_skin[2],
                    ];
                    free_poses[b] = (r_pose, t_pose);
                    has_free[b] = true;
                    continue;
                }
            }
            let p_idx = skeleton.bones[b].parent;
            if p_idx >= 0 && (p_idx as usize) < b {
                let (rp, tp) = free_poses[p_idx as usize];
                let off = mat3_mul_vec(&rp, bind_local_t[b]);
                free_poses[b] = (
                    mat3_mul(&rp, &bind_local_r[b]),
                    [tp[0] + off[0], tp[1] + off[1], tp[2] + off[2]],
                );
            } else {
                free_poses[b] = bind_globals[b];
            }
        }

        // Virtual root (e.g. `Bip01` with 0 vertices): drive from the first skinned body bone (`Pelvis`).
        if let Some(rc) = root_anchor_child {
            if has_free[rc] {
                let (rc_pose, tc_pose) = free_poses[rc];
                let (r0_b, t0_b) = bind_globals[0];
                let (rc_b, tc_b) = bind_globals[rc];
                let r_0_to_c = mat3_mul(&mat3_transpose(&r0_b), &rc_b);
                let t_0_to_c = mat3_mul_vec(&mat3_transpose(&r0_b), sub3(tc_b, t0_b));
                let r0_pose = mat3_mul(&rc_pose, &mat3_transpose(&r_0_to_c));
                let off = mat3_mul_vec(&r0_pose, t_0_to_c);
                free_poses[0] = (
                    r0_pose,
                    [
                        tc_pose[0] - off[0],
                        tc_pose[1] - off[1],
                        tc_pose[2] - off[2],
                    ],
                );
                has_free[0] = true;
            }
        }

        if !rigid_bone_lengths {
            for b in 0..n_bones {
                poses[b][f] = free_poses[b];
            }
            continue;
        }

        // Hierarchical joint-pinned rotation solve for constant bone lengths.
        for b in 0..n_bones {
            let parent = skeleton.bones[b].parent;
            if parent < 0 || (parent as usize) >= b {
                poses[b][f] = free_poses[b];
                continue;
            }
            let p = parent as usize;
            let (rp, tp) = poses[p][f];
            let off = mat3_mul_vec(&rp, bind_local_t[b]);
            let t_pin = [tp[0] + off[0], tp[1] + off[1], tp[2] + off[2]];
            let r_prior_pose = mat3_mul(&rp, &bind_local_r[b]);
            let (rb, tb) = bind_globals[b];
            let r_prior_skin = mat3_mul(&r_prior_pose, &mat3_transpose(&rb));

            let mut src_p = Vec::new();
            let mut dst_p = Vec::new();
            let mut w_p = Vec::new();
            let mut sum_w2 = 0.0f32;
            for &(u, w) in &bone_verts[b] {
                let ww = w * w;
                src_p.push(bind_positions[u]);
                dst_p.push(dst_pts[u]);
                w_p.push(ww);
                sum_w2 += ww;
            }
            if is_pelvis[b] && !torso_verts.is_empty() {
                for &(u, aw) in &torso_verts {
                    src_p.push(bind_positions[u]);
                    dst_p.push(dst_pts[u]);
                    w_p.push(aw);
                    sum_w2 += aw;
                }
            }
            for &c in &children[b] {
                if has_free[c] {
                    src_p.push(bind_globals[c].1);
                    dst_p.push(free_poses[c].1);
                    w_p.push(0.25 * sum_w2.max(0.1));
                }
            }
            if src_p.is_empty() {
                poses[b][f] = (r_prior_pose, t_pin);
                continue;
            }
            let reg = if bone_verts[b].len() < 3 { 1e-2 } else { 1e-4 };
            let r_skin = fit_rotation_horn_pinned(
                &src_p,
                &dst_p,
                &w_p,
                tb,
                t_pin,
                Some((&r_prior_skin, reg)),
            );
            poses[b][f] = (mat3_mul(&r_skin, &rb), t_pin);
        }
        let _ = skin_deltas;
    }

    poses
}

/// Classify bone lateral side: `-1` = Left, `+1` = Right, `0` = midline.
pub(crate) fn classify_bone_sides(skeleton: &IrSkeleton) -> Vec<i8> {
    skeleton
        .bones
        .iter()
        .map(|b| {
            let nl = b.name.to_ascii_lowercase();
            if nl.contains(" l ")
                || nl.contains("_l_")
                || nl.starts_with("l_")
                || nl.ends_with("_l")
                || nl.contains("left")
            {
                -1
            } else if nl.contains(" r ")
                || nl.contains("_r_")
                || nl.starts_with("r_")
                || nl.ends_with("_r")
                || nl.contains("right")
            {
                1
            } else {
                0
            }
        })
        .collect()
}

/// Shortest unweighted edge path distance between all pairs of bones in `skeleton`.
pub(crate) fn skeleton_tree_distances(skeleton: &IrSkeleton) -> Vec<Vec<usize>> {
    let n = skeleton.bones.len();
    let mut adj = vec![Vec::new(); n];
    for (b, bone) in skeleton.bones.iter().enumerate() {
        if bone.parent >= 0 && (bone.parent as usize) < n && bone.parent as usize != b {
            let p = bone.parent as usize;
            adj[b].push(p);
            adj[p].push(b);
        }
    }
    let mut dist = vec![vec![99usize; n]; n];
    for (src, row) in dist.iter_mut().enumerate() {
        row[src] = 0;
        let mut q = VecDeque::new();
        q.push_back(src);
        while let Some(u) = q.pop_front() {
            let nd = row[u] + 1;
            for &nb in &adj[u] {
                if nd < row[nb] {
                    row[nb] = nd;
                    q.push_back(nb);
                }
            }
        }
    }
    dist
}

/// Collapse leaf/prop bones that have no representation on low-poly meshes:
/// - `Bone_*_shoulder` -> `UpperArm`
/// - `Toe*` -> `Foot`
/// - `Finger*` / `Nub` / `Dummy*` -> `Hand` (or `Forearm` / ancestor)
/// - `Bone_weapon` -> `Hand` / `Forearm` (weightless socket)
///
/// Returns `(collapse_map, skin_allowed)`.
pub(super) fn build_bone_collapse(skeleton: &IrSkeleton) -> (Vec<usize>, Vec<bool>) {
    let n = skeleton.bones.len();
    let find_ci = |needle: &str| -> Option<usize> {
        let nl = needle.to_ascii_lowercase();
        skeleton
            .bones
            .iter()
            .position(|b| b.name.to_ascii_lowercase() == nl)
    };
    let l_upper = find_ci("bip01 l upperarm");
    let r_upper = find_ci("bip01 r upperarm");
    let mut collapse: Vec<usize> = (0..n).collect();
    let mut allowed = vec![true; n];

    let is_dummy_or_leaf = |nl: &str| -> bool {
        nl.contains("finger")
            || nl.contains("nub")
            || nl.starts_with("dummy")
            || nl.contains("dummy")
            || nl.contains("toe")
            || nl.contains("l_shoulder")
            || nl.contains("l shoulder")
            || nl.contains("r_shoulder")
            || nl.contains("r shoulder")
            || nl == "bone_weapon"
    };

    for b in 0..n {
        let nl = skeleton.bones[b].name.to_ascii_lowercase();
        if !is_dummy_or_leaf(&nl) {
            continue;
        }
        allowed[b] = false;
        if nl.contains("l_shoulder") || nl.contains("l shoulder") {
            if let Some(lu) = l_upper {
                collapse[b] = lu;
            }
        } else if nl.contains("r_shoulder") || nl.contains("r shoulder") {
            if let Some(ru) = r_upper {
                collapse[b] = ru;
            }
        } else {
            let mut cur = b;
            let mut visited = vec![false; n];
            visited[cur] = true;
            while skeleton.bones[cur].parent >= 0 {
                let p = skeleton.bones[cur].parent as usize;
                if p >= n || p == cur || visited[p] {
                    break;
                }
                visited[p] = true;
                cur = p;
                let pl = skeleton.bones[cur].name.to_ascii_lowercase();
                if !is_dummy_or_leaf(&pl) {
                    collapse[b] = cur;
                    break;
                }
            }
        }
    }
    (collapse, allowed)
}

#[allow(clippy::too_many_arguments)]
/// Solve the mapping from PC `skin_index` values to reference `skin_index`
/// values by evaluating triangle-level UV + 3D alignment per slot pair, using
/// exact minimum-cost injective matching when `<= 6` slots exist.
fn map_material_slots(
    welded: &WeldedMesh,
    frame_pts: &[[f32; 3]],
    pc_h: f32,
    ref_rig: &IrSkeletalMesh,
    ref_pts: &[[f32; 3]],
    ref_tris_by_slot: &HashMap<i32, Vec<[usize; 3]>>,
    sim_s: f32,
    sim_r: &Mat3,
    sim_t: [f32; 3],
) -> HashMap<i32, i32> {
    let mut mapping = HashMap::new();
    let mut unique_pc: Vec<i32> = welded.wedge_skin_index.clone();
    unique_pc.sort_unstable();
    unique_pc.dedup();
    let mut unique_ref: Vec<i32> = ref_tris_by_slot
        .iter()
        .filter(|(_, tris)| !tris.is_empty())
        .map(|(&sl, _)| sl)
        .collect();
    unique_ref.sort_unstable();

    if unique_ref.len() < 2 || unique_pc.is_empty() {
        for &sl in &unique_pc {
            mapping.insert(sl, unique_ref.first().copied().unwrap_or(sl));
        }
        return mapping;
    }

    let xformed: Vec<[f32; 3]> = ref_pts
        .iter()
        .map(|&p| apply_sim(sim_s, sim_r, sim_t, p))
        .collect();

    let mut cost_mat = vec![vec![f32::INFINITY; unique_ref.len()]; unique_pc.len()];
    for (i, &pc_sl) in unique_pc.iter().enumerate() {
        let wedges: Vec<usize> = welded
            .wedge_skin_index
            .iter()
            .enumerate()
            .filter_map(|(w, &s)| (s == pc_sl).then_some(w))
            .collect();
        if wedges.is_empty() {
            continue;
        }
        let step = (wedges.len() / 64).max(1);
        for (j, &ref_sl) in unique_ref.iter().enumerate() {
            let tris = &ref_tris_by_slot[&ref_sl];
            let mut costs = Vec::with_capacity(wedges.len().div_ceil(step));
            for &w in wedges.iter().step_by(step) {
                let p = frame_pts[welded.wedge_to_vert[w]];
                let uv = welded.wedge_uvs[w];
                let mut best = f32::INFINITY;
                for &t in tris {
                    let (bary, duv2) = closest_pt_uv_tri(
                        uv,
                        ref_rig.vertices[t[0]].uv,
                        ref_rig.vertices[t[1]].uv,
                        ref_rig.vertices[t[2]].uv,
                    );
                    let duv = duv2.sqrt();
                    if duv > best {
                        continue;
                    }
                    let q_pc = bary_pos(&xformed, t, bary);
                    let d3 = dist3(p, q_pc) / pc_h;
                    let c = duv + 0.55 * d3;
                    if c < best {
                        best = c;
                    }
                }
                costs.push(best);
            }
            costs.sort_by(|a, b| a.total_cmp(b));
            if let Some(&med) = costs.get(costs.len() / 2) {
                cost_mat[i][j] = med;
            }
        }
    }

    if unique_pc.len() <= unique_ref.len() && unique_ref.len() <= 6 {
        fn search(
            row: usize,
            unique_pc: &[i32],
            unique_ref: &[i32],
            cost_mat: &[Vec<f32>],
            used: &mut [bool],
            cur: &mut Vec<usize>,
            cur_cost: f32,
            best_cost: &mut f32,
            best_assign: &mut Vec<usize>,
        ) {
            if cur_cost >= *best_cost {
                return;
            }
            if row == unique_pc.len() {
                *best_cost = cur_cost;
                *best_assign = cur.clone();
                return;
            }
            for col in 0..unique_ref.len() {
                if used[col] {
                    continue;
                }
                used[col] = true;
                cur.push(col);
                let id_bonus = if unique_pc[row] == unique_ref[col] {
                    -1e-4
                } else {
                    0.0
                };
                search(
                    row + 1,
                    unique_pc,
                    unique_ref,
                    cost_mat,
                    used,
                    cur,
                    cur_cost + cost_mat[row][col] + id_bonus,
                    best_cost,
                    best_assign,
                );
                cur.pop();
                used[col] = false;
            }
        }
        let mut used = vec![false; unique_ref.len()];
        let mut cur = Vec::with_capacity(unique_pc.len());
        let mut best_cost = f32::INFINITY;
        let mut best_assign = (0..unique_pc.len()).collect();
        search(
            0,
            &unique_pc,
            &unique_ref,
            &cost_mat,
            &mut used,
            &mut cur,
            0.0,
            &mut best_cost,
            &mut best_assign,
        );
        for (i, &pc_sl) in unique_pc.iter().enumerate() {
            mapping.insert(pc_sl, unique_ref[best_assign[i]]);
        }
    } else {
        for (i, &pc_sl) in unique_pc.iter().enumerate() {
            let best_j = (0..unique_ref.len())
                .min_by(|&a, &b| cost_mat[i][a].total_cmp(&cost_mat[i][b]))
                .unwrap_or(0);
            mapping.insert(pc_sl, unique_ref[best_j]);
        }
    }

    mapping
}

fn vertex_skin_slots(mesh: &IrSkeletalMesh) -> Vec<i32> {
    let mut slots = vec![0i32; mesh.vertices.len()];
    for sec in &mesh.sections {
        let skin = usize::try_from(sec.material_index)
            .ok()
            .and_then(|i| mesh.materials.get(i))
            .map_or(sec.material_index, |m| m.skin_index);
        let start = (sec.first_index as usize).min(mesh.indices.len());
        let end = start
            .saturating_add(sec.index_count as usize)
            .min(mesh.indices.len());
        for &idx in &mesh.indices[start..end] {
            if let Some(s) = slots.get_mut(idx as usize) {
                *s = skin;
            }
        }
    }
    slots
}

fn compute_lateral_axis(
    ref_bind_pc: &[Transform3],
    bone_side: &[i8],
    ref_pts_pc: &[[f32; 3]],
) -> ([f32; 3], [f32; 3]) {
    let mut l_acc = [0.0f32; 3];
    let mut r_acc = [0.0f32; 3];
    let (mut l_cnt, mut r_cnt) = (0usize, 0usize);
    for (b, &sd) in bone_side.iter().enumerate() {
        let t = ref_bind_pc[b].1;
        if sd == -1 {
            l_acc[0] += t[0];
            l_acc[1] += t[1];
            l_acc[2] += t[2];
            l_cnt += 1;
        } else if sd == 1 {
            r_acc[0] += t[0];
            r_acc[1] += t[1];
            r_acc[2] += t[2];
            r_cnt += 1;
        }
    }
    if l_cnt > 0 && r_cnt > 0 {
        let lm = [
            l_acc[0] / l_cnt as f32,
            l_acc[1] / l_cnt as f32,
            l_acc[2] / l_cnt as f32,
        ];
        let rm = [
            r_acc[0] / r_cnt as f32,
            r_acc[1] / r_cnt as f32,
            r_acc[2] / r_cnt as f32,
        ];
        let diff = [lm[0] - rm[0], lm[1] - rm[1], 0.0];
        let len = diff[0].hypot(diff[1]);
        if len > 1e-4 {
            let mid = [
                0.5 * (lm[0] + rm[0]),
                0.5 * (lm[1] + rm[1]),
                0.5 * (lm[2] + rm[2]),
            ];
            return (mid, [diff[0] / len, diff[1] / len, 0.0]);
        }
    }
    let (lo, hi) = bounds(ref_pts_pc);
    let mid = [
        0.5 * (lo[0] + hi[0]),
        0.5 * (lo[1] + hi[1]),
        0.5 * (lo[2] + hi[2]),
    ];
    (mid, [1.0, 0.0, 0.0])
}

fn apply_sim(s: f32, r: &Mat3, t: [f32; 3], p: [f32; 3]) -> [f32; 3] {
    let rp = mat3_mul_vec(r, p);
    [s * rp[0] + t[0], s * rp[1] + t[1], s * rp[2] + t[2]]
}

fn bary_pos(pts: &[[f32; 3]], tri: [usize; 3], bary: [f32; 3]) -> [f32; 3] {
    [
        pts[tri[0]][0] * bary[0] + pts[tri[1]][0] * bary[1] + pts[tri[2]][0] * bary[2],
        pts[tri[0]][1] * bary[0] + pts[tri[1]][1] * bary[1] + pts[tri[2]][1] * bary[2],
        pts[tri[0]][2] * bary[0] + pts[tri[1]][2] * bary[1] + pts[tri[2]][2] * bary[2],
    ]
}

fn normalize_top_k(map: HashMap<usize, f32>, k: usize) -> Vec<(usize, f32)> {
    let mut infs: Vec<(usize, f32)> = map.into_iter().filter(|&(_, w)| w > 0.0).collect();
    infs.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    infs.truncate(k);
    normalize_vec(infs)
}

fn normalize_vec(mut infs: Vec<(usize, f32)>) -> Vec<(usize, f32)> {
    let sum: f32 = infs.iter().map(|&(_, w)| w).sum();
    if sum > 1e-6 {
        for (_, w) in &mut infs {
            *w /= sum;
        }
        infs
    } else {
        vec![(0, 1.0)]
    }
}

fn sub3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn validate_skeleton_acyclic(skeleton: &IrSkeleton) -> Result<()> {
    let n = skeleton.bones.len();
    // 0 = unvisited, 1 = visiting, 2 = verified acyclic.
    let mut state = vec![0u8; n];
    for start in 0..n {
        if state[start] == 2 {
            continue;
        }
        let mut cur = start;
        let mut trail = Vec::new();
        loop {
            state[cur] = 1;
            trail.push(cur);
            let p_raw = skeleton.bones[cur].parent;
            if p_raw < 0 {
                break;
            }
            let p = p_raw as usize;
            if p >= n || p == cur {
                return Err(ParseError::InvalidData {
                    offset: 0,
                    message: format!(
                        "reference skeleton bone {cur} ({}) has invalid parent {p_raw}",
                        skeleton.bones[cur].name
                    ),
                });
            }
            if state[p] == 1 {
                return Err(ParseError::InvalidData {
                    offset: 0,
                    message: format!(
                        "reference skeleton contains a parent cycle involving bone {p} ({})",
                        skeleton.bones[p].name
                    ),
                });
            }
            if state[p] == 2 {
                break;
            }
            cur = p;
        }
        for node in trail {
            state[node] = 2;
        }
    }
    Ok(())
}
