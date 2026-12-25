// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Mode B1: Re-skin a source skeletal mesh onto a target skeleton `T` via
//! spatial-hash seam welding, landmark Horn similarity calibration, per-bone
//! pinned-joint bind-pose alignment (preserving local limb thickness), and
//! L/R-guarded N-to-K weight folding.

use std::collections::{BTreeMap, HashMap};

use crate::convert::vertex_to_skeletal::procrustes::{
    fit_rotation_horn_pinned, fit_similarity_horn_opt, mat3_mul, mat3_mul_vec, Transform3,
    MAT3_IDENTITY,
};
use crate::convert::vertex_to_skeletal::weld::WeldedMesh;
use crate::error::{ParseError, Result};
use crate::ir::{IrInfluence, IrSkeletalMesh, IrSkeleton, IrVertex};
use crate::mixer::rig::CanonicalBone;

use super::collapse::{build_collapse_map, BodySide, BoneCollapseMap};
use super::convention::{
    detect_convention, eval_world_bind_transforms, safe_topo_order, swing_rotation_mat3, vec3_add,
    vec3_dot, vec3_len, vec3_normalize, vec3_scale, vec3_sub, SkeletonConvention,
};

/// Options controlling Mode B1 mesh re-skinning onto a target skeleton.
#[derive(Debug, Clone)]
pub struct RebindOptions {
    /// Maximum skin bone influences per vertex (4 for UT2004, up to 8 for glTF/UE4+).
    pub max_influences: usize,
    /// Optional explicit output standing height (UU); `None` uses Horn landmark scale.
    pub target_height: Option<f32>,
    /// Optional explicit floor Z coordinate (UU); `None` keeps landmark-aligned Z.
    pub target_floor_z: Option<f32>,
    /// Spatial-hash weld radius (UU) for synchronizing UV/material seam wedges.
    pub weld_eps: f32,
    /// Zero out cross-hemisphere weight leaks on Left/Right limb vertices.
    pub enforce_lr_guard: bool,
}

impl Default for RebindOptions {
    fn default() -> Self {
        Self {
            max_influences: 4,
            target_height: None,
            target_floor_z: None,
            weld_eps: 1e-4,
            enforce_lr_guard: true,
        }
    }
}

/// Output of Mode B1 re-skinning onto a target skeleton.
#[derive(Debug, Clone)]
pub struct RebindResult {
    /// Rebound mesh bound to the target skeleton with seam-synchronized weights.
    pub mesh: IrSkeletalMesh,
    /// Uniform global scale factor applied from source to target space.
    pub scale_applied: f32,
    /// Global XY yaw rotation (radians) applied during landmark alignment.
    pub yaw_applied_rad: f32,
    /// Number of multi-wedge seam groups (`>= 2` wedges sharing bind position).
    pub seam_groups: usize,
    /// Number of extra source bones folded many-to-one onto target bones.
    pub folded_bones: usize,
}

/// Re-skin `src_mesh` (auto-detecting its [`SkeletonConvention`]) onto
/// `dst_skel` (stored under `dst_conv`).
pub fn rebind_mesh_to_skeleton(
    src_mesh: &IrSkeletalMesh,
    dst_skel: &IrSkeleton,
    dst_conv: SkeletonConvention,
    opts: &RebindOptions,
) -> Result<RebindResult> {
    let src_conv = detect_convention(src_mesh, &src_mesh.skeleton);
    rebind_mesh_with_conventions(
        src_mesh,
        &src_mesh.skeleton,
        src_conv,
        dst_skel,
        dst_conv,
        opts,
    )
}

/// Re-skin `src_mesh` (with explicit `src_skel` and `src_conv`) onto
/// `dst_skel` (with `dst_conv`).
pub fn rebind_mesh_with_conventions(
    src_mesh: &IrSkeletalMesh,
    src_skel: &IrSkeleton,
    src_conv: SkeletonConvention,
    dst_skel: &IrSkeleton,
    dst_conv: SkeletonConvention,
    opts: &RebindOptions,
) -> Result<RebindResult> {
    if src_mesh.vertices.is_empty() {
        return Err(ParseError::InvalidData {
            offset: 0,
            message: format!("{}: mesh has no vertices to rebind", src_mesh.name),
        });
    }
    if dst_skel.bones.is_empty() {
        return Err(ParseError::InvalidData {
            offset: 0,
            message: format!("{}: target skeleton has no bones", src_mesh.name),
        });
    }
    for (wi, v) in src_mesh.vertices.iter().enumerate() {
        if !v.position.iter().all(|x| x.is_finite()) || !v.normal.iter().all(|x| x.is_finite()) {
            return Err(ParseError::InvalidData {
                offset: 0,
                message: format!("{}: vertex {wi} has non-finite coordinates", src_mesh.name),
            });
        }
    }

    // Stage (a): Seam-weld source vertices so wedges sharing bind position share exact weights.
    let weld_groups = build_bind_weld_groups(src_mesh, opts.weld_eps)?;
    let seam_groups = weld_groups.iter().filter(|g| g.len() > 1).count();

    // Stage (b): Landmark correspondence & global Horn similarity alignment.
    let collapse = build_collapse_map(src_skel, dst_skel);
    let src_bind = eval_world_bind_transforms(src_skel, src_conv);
    let dst_bind = eval_world_bind_transforms(dst_skel, dst_conv);

    let (scale_applied, r_align, t_align) = solve_global_alignment(
        src_mesh, src_skel, &src_bind, dst_skel, &dst_bind, &collapse, opts,
    );
    let yaw_applied_rad = r_align[1][0].atan2(r_align[0][0]);

    let src_bind_aligned: Vec<_> = src_bind
        .iter()
        .map(|&(rb, tb)| {
            let r_w = crate::convert::vertex_to_skeletal::procrustes::mat3_mul(&r_align, &rb);
            let t_w = vec3_add(
                vec3_scale(mat3_mul_vec(&r_align, tb), scale_applied),
                t_align,
            );
            (r_w, t_w)
        })
        .collect();

    // Stage (c): Per-target-bone pinned-joint rigid/swing alignment from aligned source bind
    // pose into `dst_skel`'s bind pose (preserving cross-section thickness).
    let bone_xforms =
        build_target_bone_deforms(src_skel, &src_bind_aligned, dst_skel, &dst_bind, &collapse);

    // Stage (d): Fold influences through `BoneCollapseMap`, enforce L/R hemisphere guard,
    // prune to `max_influences`, renormalize, deform bind vertices, and sync seams.
    let max_inf = opts.max_influences.clamp(1, 8);
    let fallback_bone = collapse
        .dst_rig
        .landmarks
        .get(&CanonicalBone::Pelvis)
        .copied()
        .unwrap_or(0);

    let mut pre_infs: Vec<Vec<IrInfluence>> = Vec::with_capacity(weld_groups.len());
    let mut avg_aligned: Vec<[f32; 3]> = Vec::with_capacity(weld_groups.len());
    let mut group_of_vert = vec![0usize; src_mesh.vertices.len()];

    for (gi, wedges) in weld_groups.iter().enumerate() {
        for &wi in wedges {
            group_of_vert[wi] = gi;
        }
        // Pool raw influences across all wedges in the weld group so seams cannot diverge,
        // then normalize to sum=1.0 before the L/R hemisphere guard so seam multiplicity
        // never shifts absolute weight thresholds.
        let mut pooled: BTreeMap<usize, f32> = BTreeMap::new();
        for &wi in wedges {
            for inf in &src_mesh.vertices[wi].influences {
                let sb = inf.bone as usize;
                if sb < src_skel.bones.len() && inf.weight.is_finite() && inf.weight > 0.0 {
                    let db = collapse.src_to_dst[sb];
                    *pooled.entry(db).or_insert(0.0) += inf.weight;
                }
            }
        }
        let final_infs = finalize_group_influences(
            pooled,
            &collapse.dst_side,
            dst_skel,
            max_inf,
            opts.enforce_lr_guard,
        )
        .unwrap_or_else(|| {
            vec![IrInfluence {
                bone: fallback_bone as u32,
                weight: 1.0,
            }]
        });
        pre_infs.push(final_infs);

        // Use average aligned position across the group (identical within weld_eps)
        // so all wedges in the group land on the exact same post-rebind coordinate.
        let mut avg_p = [0.0f32; 3];
        for &wi in wedges {
            let p_al = vec3_add(
                vec3_scale(
                    mat3_mul_vec(&r_align, src_mesh.vertices[wi].position),
                    scale_applied,
                ),
                t_align,
            );
            avg_p = vec3_add(avg_p, p_al);
        }
        avg_aligned.push(vec3_scale(avg_p, 1.0 / wedges.len() as f32));
    }

    // Lightly smooth abrupt joint-boundary weight jumps across edges for all
    // Mode B1 rebound meshes while preserving seam synchronization, L/R isolation,
    // Head/Neck rigidity, and 4-influence renormalization.
    let dst_head_idx = collapse
        .dst_rig
        .landmarks
        .get(&CanonicalBone::Head)
        .copied();
    let dst_neck_idx = collapse
        .dst_rig
        .landmarks
        .get(&CanonicalBone::Neck)
        .copied();
    smooth_rebound_group_weights(
        &mut pre_infs,
        &avg_aligned,
        &src_mesh.indices,
        &group_of_vert,
        dst_skel,
        &dst_bind,
        dst_head_idx,
        dst_neck_idx,
        &collapse.dst_side,
        max_inf,
        opts.enforce_lr_guard,
    );

    let mut out_mesh = IrSkeletalMesh::new(src_mesh.name.clone());
    out_mesh.vertices = src_mesh.vertices.clone();
    out_mesh.indices = src_mesh.indices.clone();
    // Rotation would make placeholder normals look like authored normals.
    out_mesh.ensure_smooth_normals();
    let out_verts = &mut out_mesh.vertices;
    for ((wedges, avg_p), final_infs) in weld_groups.iter().zip(&avg_aligned).zip(&pre_infs) {
        let mut new_p = [0.0f32; 3];
        let mut rot_mix = [[0.0f32; 3]; 3];
        for inf in final_infs {
            let db = inf.bone as usize;
            let xf = &bone_xforms[db];
            let dp = xf.apply(*avg_p);
            new_p = vec3_add(new_p, vec3_scale(dp, inf.weight));
            for (mix_row, xf_row) in rot_mix.iter_mut().zip(&xf.rot) {
                for (m_cell, &x_cell) in mix_row.iter_mut().zip(xf_row) {
                    *m_cell += inf.weight * x_cell;
                }
            }
        }

        for &wi in wedges {
            let orig = &out_verts[wi];
            let n_al = mat3_mul_vec(&r_align, orig.normal);
            let n_rot = mat3_mul_vec(&rot_mix, n_al);
            let new_n = vec3_normalize(n_rot)
                .or_else(|| vec3_normalize(n_al))
                .unwrap_or([0.0, 0.0, 1.0]);

            out_verts[wi] = IrVertex {
                position: new_p,
                normal: new_n,
                uv: orig.uv,
                influences: final_infs.clone(),
            };
        }
    }

    if let Some(fz) = opts.target_floor_z.filter(|z| z.is_finite()) {
        let min_z = out_verts
            .iter()
            .map(|v| v.position[2])
            .fold(f32::INFINITY, f32::min);
        if min_z.is_finite() {
            let dz = fz - min_z;
            if dz.abs() > 1e-6 {
                for v in out_verts {
                    v.position[2] += dz;
                }
            }
        }
    }

    out_mesh.sections = src_mesh.sections.clone();
    out_mesh.materials = src_mesh.materials.clone();
    out_mesh.skeleton = dst_skel.clone();
    out_mesh.sockets = src_mesh
        .sockets
        .iter()
        .map(|s| {
            let mut ns = s.clone();
            if let Some(&db) = collapse.src_to_dst.get(s.bone as usize) {
                ns.bone = db as u32;
            } else {
                ns.bone = fallback_bone as u32;
            }
            ns.translation = vec3_scale(ns.translation, scale_applied);
            ns
        })
        .collect();

    Ok(RebindResult {
        mesh: out_mesh,
        scale_applied,
        yaw_applied_rad,
        seam_groups,
        folded_bones: collapse.folded_bone_count(),
    })
}

pub(crate) fn build_bind_weld_groups(
    mesh: &IrSkeletalMesh,
    weld_eps: f32,
) -> Result<Vec<Vec<usize>>> {
    if !weld_eps.is_finite() {
        return Err(ParseError::InvalidData {
            offset: 0,
            message: format!("{}: non-finite weld_eps", mesh.name),
        });
    }
    if (weld_eps - 1e-4).abs() <= 1e-7 && mesh.morph_targets.is_empty() {
        let welded = WeldedMesh::from_mesh(mesh)?;
        return Ok(welded.vert_to_wedges);
    }

    let eps = weld_eps.max(1e-7);
    let eps_sq = eps * eps;
    let bucket = (eps * 5.0).max(1e-6);
    let mut groups: Vec<Vec<usize>> = Vec::new();
    let mut grid: HashMap<(i64, i64, i64), Vec<usize>> =
        HashMap::with_capacity(mesh.vertices.len());

    for (w, v) in mesh.vertices.iter().enumerate() {
        let p = v.position;
        if !p.iter().all(|x| x.is_finite()) {
            return Err(ParseError::InvalidData {
                offset: 0,
                message: format!("{}: vertex {w} has non-finite position", mesh.name),
            });
        }
        let cell = (
            (p[0] / bucket).floor() as i64,
            (p[1] / bucket).floor() as i64,
            (p[2] / bucket).floor() as i64,
        );
        let mut matched = None;
        'search: for dx in -1i64..=1 {
            let Some(nx) = cell.0.checked_add(dx) else {
                continue;
            };
            for dy in -1i64..=1 {
                let Some(ny) = cell.1.checked_add(dy) else {
                    continue;
                };
                for dz in -1i64..=1 {
                    let Some(nz) = cell.2.checked_add(dz) else {
                        continue;
                    };
                    let Some(cands) = grid.get(&(nx, ny, nz)) else {
                        continue;
                    };
                    for &gi in cands {
                        let rep = mesh.vertices[groups[gi][0]].position;
                        let d = vec3_sub(p, rep);
                        if vec3_dot(d, d) <= eps_sq {
                            matched = Some(gi);
                            break 'search;
                        }
                    }
                }
            }
        }
        if let Some(gi) = matched {
            groups[gi].push(w);
        } else {
            let gi = groups.len();
            groups.push(vec![w]);
            grid.entry(cell).or_default().push(gi);
        }
    }
    Ok(groups)
}

fn solve_global_alignment(
    src_mesh: &IrSkeletalMesh,
    src_skel: &IrSkeleton,
    src_bind: &[([[f32; 3]; 3], [f32; 3])],
    dst_skel: &IrSkeleton,
    dst_bind: &[([[f32; 3]; 3], [f32; 3])],
    collapse: &BoneCollapseMap,
    opts: &RebindOptions,
) -> (f32, [[f32; 3]; 3], [f32; 3]) {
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
        if si >= src_bind.len() || di >= dst_bind.len() {
            continue;
        }
        let sp = src_bind[si].1;
        let dp = dst_bind[di].1;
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
        all_src.push(sp);
        all_dst.push(dp);
        all_w.push(w);
        if !is_distal {
            core_src.push(sp);
            core_dst.push(dp);
            core_w.push(w);
        }
    }

    // Fallback to exact name matches if < 3 canonical pairs exist (e.g. non-humanoid props).
    if all_src.len() < 3 {
        for (sb, b) in src_skel.bones.iter().enumerate() {
            if let Some(db) = dst_skel
                .bones
                .iter()
                .position(|db| db.name.eq_ignore_ascii_case(&b.name))
            {
                all_src.push(src_bind[sb].1);
                all_dst.push(dst_bind[db].1);
                all_w.push(1.0);
            }
        }
    }

    let (fit_src, fit_dst, fit_w) = if core_src.len() >= 4 {
        (&core_src, &core_dst, &core_w)
    } else {
        (&all_src, &all_dst, &all_w)
    };

    let (mut s_est, r_est, mut t_est) = fit_similarity_horn_opt(fit_src, fit_dst, fit_w)
        .unwrap_or_else(|| {
            let src_pts: Vec<_> = src_mesh.vertices.iter().map(|v| v.position).collect();
            let (slo, shi) = crate::convert::vertex_to_skeletal::weld::bounds(&src_pts);
            let dst_pts: Vec<_> = dst_bind.iter().map(|&(_, t)| t).collect();
            let (dlo, dhi) = crate::convert::vertex_to_skeletal::weld::bounds(&dst_pts);
            let sh = (shi[2] - slo[2]).max(1e-4);
            let dh = (dhi[2] - dlo[2]).max(1e-4);
            let s = if dh > 1e-3 && sh > 1e-3 { dh / sh } else { 1.0 };
            let sc = [0.5 * (slo[0] + shi[0]), 0.5 * (slo[1] + shi[1]), slo[2]];
            let dc = [0.5 * (dlo[0] + dhi[0]), 0.5 * (dlo[1] + dhi[1]), dlo[2]];
            (
                s,
                MAT3_IDENTITY,
                [dc[0] - s * sc[0], dc[1] - s * sc[1], dc[2] - s * sc[2]],
            )
        });

    if !s_est.is_finite() || s_est <= 1e-5 {
        s_est = 1.0;
    }

    let mut rot_min_z = f32::INFINITY;
    let mut rot_max_z = f32::NEG_INFINITY;
    for v in &src_mesh.vertices {
        let z = mat3_mul_vec(&r_est, v.position)[2];
        rot_min_z = rot_min_z.min(z);
        rot_max_z = rot_max_z.max(z);
    }
    let rot_h = (rot_max_z - rot_min_z).max(1e-4);

    if let Some(th) = opts.target_height {
        if th.is_finite() && th > 1e-4 {
            s_est = th / rot_h;
            if !fit_src.is_empty() {
                let wsum: f32 = fit_w.iter().sum::<f32>().max(1e-6);
                let mut pbar = [0.0f32; 3];
                let mut qbar = [0.0f32; 3];
                for ((&p, &q), &w) in fit_src.iter().zip(fit_dst).zip(fit_w) {
                    pbar = vec3_add(pbar, vec3_scale(p, w / wsum));
                    qbar = vec3_add(qbar, vec3_scale(q, w / wsum));
                }
                let rp = mat3_mul_vec(&r_est, pbar);
                t_est = vec3_sub(qbar, vec3_scale(rp, s_est));
            }
        }
    }

    (s_est, r_est, t_est)
}

#[derive(Clone, Copy)]
struct BoneDeform {
    p_src: [f32; 3],
    p_dst: [f32; 3],
    rot: [[f32; 3]; 3],
    seg_axis_dst: Option<[f32; 3]>,
    len_src: f32,
    stretch: f32,
}

impl BoneDeform {
    fn apply(&self, p_aligned: [f32; 3]) -> [f32; 3] {
        let rel = mat3_mul_vec(&self.rot, vec3_sub(p_aligned, self.p_src));
        if let Some(u_dst) = self.seg_axis_dst {
            let along = vec3_dot(rel, u_dst);
            let shift = if along <= 0.0 {
                0.0
            } else {
                along.min(self.len_src) * (self.stretch - 1.0)
            };
            vec3_add(self.p_dst, vec3_add(rel, vec3_scale(u_dst, shift)))
        } else {
            vec3_add(self.p_dst, rel)
        }
    }
}

fn build_target_bone_deforms(
    src_skel: &IrSkeleton,
    src_bind_aligned: &[([[f32; 3]; 3], [f32; 3])],
    dst_skel: &IrSkeleton,
    dst_bind: &[([[f32; 3]; 3], [f32; 3])],
    collapse: &BoneCollapseMap,
) -> Vec<BoneDeform> {
    let n_dst = dst_skel.bones.len();
    let (dst_order, dst_parents) = safe_topo_order(dst_skel);
    let dst_children = dst_skel.child_indices();

    // Pick a primary source bone representing each target bone `db`.
    let mut dst_to_primary_src: Vec<Option<usize>> = vec![None; n_dst];
    for (db, slot) in dst_to_primary_src.iter_mut().enumerate() {
        if let Some(c) = collapse.dst_canonical[db] {
            if let Some(&sb) = collapse.src_rig.landmarks.get(&c) {
                *slot = Some(sb);
                continue;
            }
        }
        let d_name = dst_skel.bones[db].name.trim();
        if let Some(sb) = src_skel
            .bones
            .iter()
            .position(|b| b.name.trim().eq_ignore_ascii_case(d_name))
        {
            *slot = Some(sb);
            continue;
        }
        *slot = collapse.src_to_dst.iter().position(|&d| d == db);
    }

    let mut deforms = vec![
        BoneDeform {
            p_src: [0.0; 3],
            p_dst: [0.0; 3],
            rot: MAT3_IDENTITY,
            seg_axis_dst: None,
            len_src: 0.0,
            stretch: 1.0,
        };
        n_dst
    ];

    for &db in &dst_order {
        let Some(sb) = dst_to_primary_src[db] else {
            // Unmatched target bone inherits its parent deformation cleanly.
            if let Some(p) = dst_parents[db] {
                deforms[db] = deforms[p];
            } else {
                deforms[db].p_src = dst_bind[db].1;
                deforms[db].p_dst = dst_bind[db].1;
            }
            continue;
        };

        let p_src = src_bind_aligned[sb].1;
        let p_dst = dst_bind[db].1;

        let mut fit_src = Vec::new();
        let mut fit_dst = Vec::new();
        let mut fit_w = Vec::new();
        let mut primary_seg: Option<(usize, usize)> = None;

        // Primary canonical aim child (e.g. UpperArm -> Forearm, Thigh -> Calf).
        if let Some(c) = collapse.dst_canonical[db] {
            if let Some(child_c) = c.aim_child() {
                if let (Some(&sc), Some(&dc)) = (
                    collapse.src_rig.landmarks.get(&child_c),
                    collapse.dst_rig.landmarks.get(&child_c),
                ) {
                    fit_src.push(src_bind_aligned[sc].1);
                    fit_dst.push(dst_bind[dc].1);
                    fit_w.push(4.0);
                    primary_seg = Some((sc, dc));
                }
            }

            // Multi-child torso stabilizers for Pelvis and Chest.
            let extra_children: &[CanonicalBone] = match c {
                CanonicalBone::Pelvis => &[
                    CanonicalBone::LeftThigh,
                    CanonicalBone::RightThigh,
                    CanonicalBone::Spine,
                ],
                CanonicalBone::Chest => &[
                    CanonicalBone::LeftClavicle,
                    CanonicalBone::RightClavicle,
                    CanonicalBone::Neck,
                ],
                _ => &[],
            };
            for &ec in extra_children {
                if let (Some(&sc), Some(&dc)) = (
                    collapse.src_rig.landmarks.get(&ec),
                    collapse.dst_rig.landmarks.get(&ec),
                ) {
                    fit_src.push(src_bind_aligned[sc].1);
                    fit_dst.push(dst_bind[dc].1);
                    fit_w.push(1.5);
                }
            }
        }

        // Fall back to direct matched child bones if no canonical aim child existed.
        if fit_src.is_empty() {
            for &dc in &dst_children[db] {
                if collapse.dst_twist[dc].is_some() {
                    continue;
                }
                if let Some(sc) = dst_to_primary_src[dc] {
                    if sc != sb {
                        let ls = vec3_len(vec3_sub(src_bind_aligned[sc].1, p_src));
                        let ld = vec3_len(vec3_sub(dst_bind[dc].1, p_dst));
                        if ls > 1e-4 && ld > 1e-4 {
                            fit_src.push(src_bind_aligned[sc].1);
                            fit_dst.push(dst_bind[dc].1);
                            fit_w.push(2.0);
                            if primary_seg.is_none() {
                                primary_seg = Some((sc, dc));
                            }
                        }
                    }
                }
            }
        }

        let rot = if fit_src.len() == 1 {
            let parent_prior = dst_parents[db]
                .map(|p| deforms[p].rot)
                .unwrap_or(MAT3_IDENTITY);
            let u_s = vec3_normalize(vec3_sub(fit_src[0], p_src));
            let u_d = vec3_normalize(vec3_sub(fit_dst[0], p_dst));
            match (u_s, u_d) {
                (Some(us), Some(ud)) => {
                    let rotated_us = mat3_mul_vec(&parent_prior, us);
                    mat3_mul(&swing_rotation_mat3(rotated_us, ud), &parent_prior)
                }
                _ => parent_prior,
            }
        } else if !fit_src.is_empty() {
            let parent_prior = dst_parents[db]
                .map(|p| deforms[p].rot)
                .unwrap_or(MAT3_IDENTITY);
            fit_rotation_horn_pinned(
                &fit_src,
                &fit_dst,
                &fit_w,
                p_src,
                p_dst,
                Some((&parent_prior, 1e-3)),
            )
        } else if let Some(p) = dst_parents[db] {
            // Leaf bones (Head, Hand, Toe) inherit their parent limb's swing cleanly
            // so hands/feet follow A-pose -> T-pose arm/leg swings without wrist kinks.
            deforms[p].rot
        } else {
            MAT3_IDENTITY
        };

        // Preserve local cross-section thickness: only allow bounded axial length
        // adjustment along single-segment limbs when both lengths are well-defined.
        let is_torso_hub = matches!(
            collapse.dst_canonical[db],
            Some(CanonicalBone::Pelvis | CanonicalBone::Chest)
        );
        let (seg_axis_dst, len_src, stretch) = if !is_torso_hub {
            if let Some((sc, dc)) = primary_seg {
                let d_src = vec3_sub(src_bind_aligned[sc].1, p_src);
                let d_dst = vec3_sub(dst_bind[dc].1, p_dst);
                let ls = vec3_len(d_src);
                let ld = vec3_len(d_dst);
                if ls > 1e-3 && ld > 1e-3 {
                    let u_dst = vec3_normalize(d_dst);
                    let st = (ld / ls).clamp(0.75, 1.35);
                    (u_dst, ls, st)
                } else {
                    (None, 0.0, 1.0)
                }
            } else {
                (None, 0.0, 1.0)
            }
        } else {
            (None, 0.0, 1.0)
        };

        deforms[db] = BoneDeform {
            p_src,
            p_dst,
            rot,
            seg_axis_dst,
            len_src,
            stretch,
        };
    }

    deforms
}

pub(crate) fn apply_lr_hemisphere_guard(
    weights: &mut BTreeMap<usize, f32>,
    dst_side: &[BodySide],
    skel: Option<&IrSkeleton>,
) {
    let mut entries: Vec<(usize, f32)> = weights
        .iter()
        .filter(|(_, w)| w.is_finite() && **w > 0.0)
        .map(|(&b, &w)| (b, w))
        .collect();
    entries.sort_by_key(|&(b, _)| b);

    let mut left_w = 0.0f32;
    let mut right_w = 0.0f32;
    let mut dom_bone: Option<(usize, f32)> = None;
    let mut dom_l: Option<(usize, f32)> = None;
    let mut dom_r: Option<(usize, f32)> = None;

    for &(b, w) in &entries {
        match dst_side.get(b).copied().unwrap_or(BodySide::Center) {
            BodySide::Left => {
                left_w += w;
                if dom_l.is_none_or(|(_, bw)| w > bw) {
                    dom_l = Some((b, w));
                }
            }
            BodySide::Right => {
                right_w += w;
                if dom_r.is_none_or(|(_, bw)| w > bw) {
                    dom_r = Some((b, w));
                }
            }
            BodySide::Center => {}
        }
        if dom_bone.is_none_or(|(_, bw)| w > bw) {
            dom_bone = Some((b, w));
        }
    }

    let dom_side = dom_bone
        .and_then(|(b, _)| dst_side.get(b).copied())
        .unwrap_or(BodySide::Center);

    // Balanced bilateral midline vertex that would fail L/R cross-limb gates
    // (either L/R-dominant or >0.5 on one side): fold L/R onto common `Center`
    // ancestor (`Pelvis`/`Spine2`). Preserve already-clean Center-dominant symmetric blends.
    let triggers_lr_conflict = dom_side != BodySide::Center || left_w > 0.5 || right_w > 0.5;
    if triggers_lr_conflict
        && left_w > 0.15
        && right_w > 0.15
        && left_w.min(right_w) >= 0.45 * left_w.max(right_w)
    {
        if let (Some(sk), Some((lb, _)), Some((rb, _))) = (skel, dom_l, dom_r) {
            let l_ancs = super::convention::safe_ancestors(sk, lb);
            let r_ancs = super::convention::safe_ancestors(sk, rb);
            let center_anc = l_ancs
                .iter()
                .copied()
                .find(|&a| {
                    dst_side.get(a).copied().unwrap_or(BodySide::Center) == BodySide::Center
                        && r_ancs.contains(&a)
                })
                .or_else(|| {
                    l_ancs.iter().copied().find(|&a| {
                        dst_side.get(a).copied().unwrap_or(BodySide::Center) == BodySide::Center
                    })
                });
            if let Some(ca) = center_anc {
                weights.retain(|&b, _| {
                    dst_side.get(b).copied().unwrap_or(BodySide::Center) == BodySide::Center
                });
                *weights.entry(ca).or_insert(0.0) += left_w + right_w;
                return;
            }
        }
    }

    let keep_side = match dom_side {
        BodySide::Left => Some(BodySide::Left),
        BodySide::Right => Some(BodySide::Right),
        BodySide::Center => {
            if left_w > 0.5 || (left_w > 0.05 && left_w > 2.0 * right_w) {
                Some(BodySide::Left)
            } else if right_w > 0.5 || (right_w > 0.05 && right_w > 2.0 * left_w) {
                Some(BodySide::Right)
            } else {
                None
            }
        }
    };

    if let Some(keep) = keep_side {
        weights.retain(|&b, _| {
            let sd = dst_side.get(b).copied().unwrap_or(BodySide::Center);
            sd == BodySide::Center || sd == keep
        });
    } else if left_w > 0.0 && right_w > 0.0 && dom_side != BodySide::Center {
        weights.retain(|&b, _| {
            dst_side.get(b).copied().unwrap_or(BodySide::Center) == BodySide::Center
        });
    }
}

fn normalize_weight_map(weights: &mut BTreeMap<usize, f32>) {
    let sum: f32 = weights
        .values()
        .copied()
        .filter(|w| w.is_finite() && *w > 0.0)
        .sum();
    if sum > 1e-6 && sum.is_finite() {
        for w in weights.values_mut() {
            *w /= sum;
        }
    }
}

fn bones_within_tree_distance(
    parents: &[Option<usize>],
    a: usize,
    b: usize,
    max_dist: usize,
) -> bool {
    if a == b {
        return true;
    }
    let mut anc_a = [(0usize, 0usize); 16];
    let mut len_a = 0usize;
    let mut cur = Some(a);
    let mut d = 0usize;
    while let Some(node) = cur {
        if len_a < anc_a.len() {
            anc_a[len_a] = (node, d);
            len_a += 1;
        }
        if d >= max_dist {
            break;
        }
        cur = parents.get(node).copied().flatten();
        d += 1;
    }

    let mut cur_b = Some(b);
    let mut db = 0usize;
    while let Some(node) = cur_b {
        for &(na, da) in &anc_a[..len_a] {
            if na == node && da + db <= max_dist {
                return true;
            }
        }
        if db >= max_dist {
            break;
        }
        cur_b = parents.get(node).copied().flatten();
        db += 1;
    }
    false
}

/// Normalize, apply L/R hemisphere guard, prune to `max_inf`, renormalize,
/// and re-apply the L/R guard post-prune so truncation can never reintroduce
/// cross-limb imbalance.
fn finalize_group_influences(
    mut weights: BTreeMap<usize, f32>,
    dst_side: &[BodySide],
    skel: &IrSkeleton,
    max_inf: usize,
    enforce_lr_guard: bool,
) -> Option<Vec<IrInfluence>> {
    normalize_weight_map(&mut weights);
    if enforce_lr_guard {
        apply_lr_hemisphere_guard(&mut weights, dst_side, Some(skel));
    }
    let prune_and_norm = |map: &BTreeMap<usize, f32>| -> Vec<(usize, f32)> {
        let mut pruned: Vec<(usize, f32)> = map
            .iter()
            .filter(|(_, w)| w.is_finite() && **w > 1e-6)
            .map(|(&b, &w)| (b, w))
            .collect();
        pruned.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        pruned.truncate(max_inf);
        let sum: f32 = pruned.iter().map(|&(_, w)| w).sum();
        if sum > 1e-6 && sum.is_finite() {
            for (_, w) in &mut pruned {
                *w /= sum;
            }
        } else {
            pruned.clear();
        }
        pruned
    };

    let mut pruned = prune_and_norm(&weights);
    if pruned.is_empty() {
        return None;
    }
    if enforce_lr_guard {
        let mut post_map: BTreeMap<usize, f32> = pruned.iter().copied().collect();
        apply_lr_hemisphere_guard(&mut post_map, dst_side, Some(skel));
        if post_map.len() != pruned.len() {
            pruned = prune_and_norm(&post_map);
            if pruned.is_empty() {
                return None;
            }
        }
    }
    Some(
        pruned
            .into_iter()
            .map(|(bone, weight)| IrInfluence {
                bone: bone as u32,
                weight,
            })
            .collect(),
    )
}

#[allow(clippy::too_many_arguments)]
fn smooth_rebound_group_weights(
    group_infs: &mut [Vec<IrInfluence>],
    group_pos: &[[f32; 3]],
    indices: &[u32],
    group_of_vert: &[usize],
    dst_skel: &IrSkeleton,
    dst_bind: &[Transform3],
    head_idx: Option<usize>,
    neck_idx: Option<usize>,
    dst_side: &[BodySide],
    max_inf: usize,
    enforce_lr_guard: bool,
) {
    let ng = group_infs.len();
    if ng < 4 || indices.len() < 3 {
        return;
    }
    let z_lo = group_pos.iter().map(|p| p[2]).fold(f32::INFINITY, f32::min);
    let z_hi = group_pos
        .iter()
        .map(|p| p[2])
        .fold(f32::NEG_INFINITY, f32::max);
    let height = (z_hi - z_lo).max(1.0);

    let n_verts = group_of_vert.len();
    let mut raw_edges: Vec<(usize, usize, f32)> = Vec::with_capacity(indices.len());
    let mut edge_lens = Vec::with_capacity(indices.len());
    for tri in indices.as_chunks::<3>().0 {
        let [a, b, c] = [tri[0] as usize, tri[1] as usize, tri[2] as usize];
        if a.max(b).max(c) >= n_verts {
            continue;
        }
        let (ga, gb, gc) = (group_of_vert[a], group_of_vert[b], group_of_vert[c]);
        for (u, v) in [(ga, gb), (gb, gc), (gc, ga)] {
            if u == v {
                continue;
            }
            let d = vec3_len(vec3_sub(group_pos[u], group_pos[v]));
            if d > 1e-6 && d.is_finite() {
                raw_edges.push((u, v, d));
                edge_lens.push(d);
            }
        }
    }
    if edge_lens.is_empty() {
        return;
    }
    edge_lens.sort_by(|a, b| a.total_cmp(b));
    let median_edge = edge_lens[edge_lens.len() / 2];
    let max_edge_len = (3.5 * median_edge).clamp(0.03 * height, 0.16 * height);
    let min_inv_denom = (0.01 * height).max(0.25);

    let mut adj: Vec<Vec<(usize, f32)>> = vec![Vec::new(); ng];
    for (u, v, d) in raw_edges {
        if d <= max_edge_len {
            let w = 1.0 / d.max(min_inv_denom);
            adj[u].push((v, w));
            adj[v].push((u, w));
        }
    }
    for nbs in &mut adj {
        nbs.sort_unstable_by_key(|&(nb, _)| nb);
        nbs.dedup_by_key(|x| x.0);
    }

    let (_, dst_parents) = safe_topo_order(dst_skel);
    let head_z = head_idx.and_then(|h| dst_bind.get(h).map(|x| x.1[2]));
    let is_rigid_crown = |g: usize, infs: &[IrInfluence]| -> bool {
        if let (Some(hi), Some(hz)) = (head_idx, head_z) {
            if infs.len() == 1 && infs[0].bone as usize == hi && group_pos[g][2] >= hz {
                return true;
            }
        }
        if let (Some(ni), Some(hz)) = (neck_idx, head_z) {
            if infs.len() == 1 && infs[0].bone as usize == ni && group_pos[g][2] >= hz {
                return true;
            }
        }
        false
    };
    let is_rigid_pair = |a: usize, b: usize| bones_within_tree_distance(&dst_parents, a, b, 5);

    // Smooth only crease jumps (`max_l1 >= 0.20`) across compatible neighbors.
    // On coarse meshes this triggers strictly on bone boundaries; on dense
    // multi-bone meshes it spreads abrupt 59-bone collapse seams cleanly across
    // 2-3 rings without over-blurring rigid interiors.
    for _iter in 0..5 {
        let prev = group_infs.to_vec();
        for g in 0..ng {
            if adj[g].is_empty() || prev[g].is_empty() || is_rigid_crown(g, &prev[g]) {
                continue;
            }
            let dom = prev[g][0].bone as usize;
            let dom_sd = dst_side.get(dom).copied().unwrap_or(BodySide::Center);

            let mut compat_nbs: Vec<(usize, f32)> = Vec::new();
            let mut total_w = 0.0f32;
            let mut max_l1 = 0.0f32;
            for &(nb, w_edge) in &adj[g] {
                if prev[nb].is_empty() || is_rigid_crown(nb, &prev[nb]) {
                    continue;
                }
                let nb_dom = prev[nb][0].bone as usize;
                let nb_sd = dst_side.get(nb_dom).copied().unwrap_or(BodySide::Center);
                if enforce_lr_guard && !super::collapse::sides_compatible(dom_sd, nb_sd) {
                    continue;
                }
                if !is_rigid_pair(dom, nb_dom) {
                    continue;
                }
                let mut diff = 0.0f32;
                for inf in &prev[g] {
                    let nw = prev[nb]
                        .iter()
                        .find(|j| j.bone == inf.bone)
                        .map_or(0.0, |j| j.weight);
                    diff += (inf.weight - nw).abs();
                }
                for inf in &prev[nb] {
                    if !prev[g].iter().any(|j| j.bone == inf.bone) {
                        diff += inf.weight;
                    }
                }
                max_l1 = max_l1.max(diff);
                compat_nbs.push((nb, w_edge));
                total_w += w_edge;
            }
            if compat_nbs.is_empty() || total_w <= 1e-6 || max_l1 < 0.20 {
                continue;
            }

            let alpha = 0.38f32;
            let mut mixed: BTreeMap<usize, f32> = BTreeMap::new();
            for inf in &prev[g] {
                *mixed.entry(inf.bone as usize).or_insert(0.0) += (1.0 - alpha) * inf.weight;
            }
            for (nb, w_edge) in compat_nbs {
                let nb_share = alpha * (w_edge / total_w);
                for inf in &prev[nb] {
                    let b = inf.bone as usize;
                    let sd = dst_side.get(b).copied().unwrap_or(BodySide::Center);
                    if !enforce_lr_guard
                        || dom_sd == BodySide::Center
                        || super::collapse::sides_compatible(dom_sd, sd)
                    {
                        *mixed.entry(b).or_insert(0.0) += nb_share * inf.weight;
                    }
                }
            }
            if let Some(final_infs) =
                finalize_group_influences(mixed, dst_side, dst_skel, max_inf, enforce_lr_guard)
            {
                group_infs[g] = final_infs;
            }
        }
    }
}

/// Average bind-pose vertex positions across seam-weld groups (`weld_eps`) in
/// place so split UV/normal wedges agree to `0.0` UU without altering topology.
/// Returns the number of multi-wedge seam groups welded.
pub fn weld_mesh_seam_positions(mesh: &mut IrSkeletalMesh, weld_eps: f32) -> Result<usize> {
    if mesh.vertices.is_empty() {
        return Ok(0);
    }
    let weld_groups = build_bind_weld_groups(mesh, weld_eps)?;
    let mut welded = 0usize;
    for wedges in &weld_groups {
        if wedges.len() <= 1 {
            continue;
        }
        let mut sum = [0.0f64; 3];
        for &wi in wedges {
            let p = mesh.vertices[wi].position;
            sum[0] += p[0] as f64;
            sum[1] += p[1] as f64;
            sum[2] += p[2] as f64;
        }
        let inv = 1.0 / wedges.len() as f64;
        let avg = [
            (sum[0] * inv) as f32,
            (sum[1] * inv) as f32,
            (sum[2] * inv) as f32,
        ];
        for &wi in wedges {
            mesh.vertices[wi].position = avg;
        }
        welded += 1;
    }
    Ok(welded)
}

/// Enforce seam-synchronized bone weights (`weld_eps`) and strict L/R hemisphere
/// isolation in-place on `mesh` without deforming bind-pose vertex positions.
pub fn sanitize_mesh_seams_and_lr(
    mesh: &mut IrSkeletalMesh,
    max_influences: usize,
    weld_eps: f32,
    enforce_lr_guard: bool,
) -> Result<usize> {
    if mesh.vertices.is_empty() || mesh.skeleton.bones.is_empty() {
        return Ok(0);
    }
    let n_bones = mesh.skeleton.bones.len();
    let max_inf = max_influences.clamp(1, 8);
    let weld_groups = build_bind_weld_groups(mesh, weld_eps)?;
    let seam_groups = weld_groups.iter().filter(|g| g.len() > 1).count();
    let bone_side: Vec<BodySide> = mesh
        .skeleton
        .bones
        .iter()
        .map(|b| super::collapse::classify_body_side(&b.name))
        .collect();
    let fallback_bone = super::collapse::build_collapse_map(&mesh.skeleton, &mesh.skeleton)
        .dst_rig
        .landmarks
        .get(&CanonicalBone::Pelvis)
        .copied()
        .unwrap_or(0);
    let skel_snap = mesh.skeleton.clone();

    for wedges in &weld_groups {
        let mut pooled: BTreeMap<usize, f32> = BTreeMap::new();
        for &wi in wedges {
            for inf in &mesh.vertices[wi].influences {
                let b = inf.bone as usize;
                if b < n_bones && inf.weight.is_finite() && inf.weight > 0.0 {
                    *pooled.entry(b).or_insert(0.0) += inf.weight;
                }
            }
        }
        let final_infs =
            finalize_group_influences(pooled, &bone_side, &skel_snap, max_inf, enforce_lr_guard)
                .unwrap_or_else(|| {
                    vec![IrInfluence {
                        bone: fallback_bone as u32,
                        weight: 1.0,
                    }]
                });
        for &wi in wedges {
            mesh.vertices[wi].influences = final_infs.clone();
        }
    }
    Ok(seam_groups)
}
