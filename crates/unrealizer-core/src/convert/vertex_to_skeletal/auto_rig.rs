// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Mode 2: Blind Automatic Vertex-to-Skeletal Rigging (no reference rig needed).
//!
//! Auto-detects mesh archetype ([`AutoArchetype::Biped`] vs
//! [`AutoArchetype::General`]) from welded bind-frame geometry and all-frame
//! motion, then initializes either:
//! - **Path A (PS2-Calibrated Biped)**: 25/26-bone UT2004/PS2-compatible
//!   `Bip01` hierarchy with topological armpit BFS barrier, geodesic-seeded limb
//!   subdivision refined via all-frame Horn Procrustes + Potts trajectory
//!   clustering, solved relative-motion joint centers, and bilateral L/R symmetry.
//! - **Path B (General Creature / Prop)**: trajectory-based rigid motion
//!   clustering (farthest-error seeding + alternating weighted Horn Procrustes)
//!   and a minimum-spanning kinematic tree (MST) weighted by mesh adjacency and
//!   joint-center residual.

use std::cmp::Ordering;
// Ordered maps and sets only: hash order changes per run and so would the rig.
use std::collections::{BTreeMap, BTreeSet, BinaryHeap, VecDeque};

use crate::error::{ParseError, Result};
use crate::ir::{IrBone, IrSkeleton};

use super::procrustes::{
    fit_rigid_horn_opt, mat3_mul, mat3_mul_vec, mat3_transpose, solve_joint_center_with_prior,
    Transform3, MAT3_IDENTITY,
};
use super::ref_fit::{
    classify_bone_sides, fit_initial_bone_poses, prune_unused_leaf_bones, skeleton_tree_distances,
    RefOracleData, RigTransferOutput,
};
use super::weld::{bounds, dist3, ranked_canonical_frames, WeldedMesh};
use super::VertexToSkeletalOptions;

/// Automatically detected skeletal archetype for blind vertex-to-skeletal rigging.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutoArchetype {
    /// Upright bilaterally symmetric humanoid biped (`Bip01` 25/26-bone rig).
    Biped,
    /// Arbitrary creature, quadruped, multi-limb, or articulated prop (MST rig).
    General,
}

#[derive(Debug, Clone, Copy)]
struct BipedAxes {
    center: [f32; 3],
    z0: f32,
    z_crown: f32,
    h_scale: f32,
    /// Unit XY vector pointing forward (`+X` on standard UE pawn meshes).
    fwd_axis: [f32; 3],
    /// Unit XY vector pointing Left (`-Y` when facing `+X` in Unreal IR).
    lat_axis: [f32; 3],
    sym_err: f32,
}

/// Detect whether `welded` is an upright bilateral [`AutoArchetype::Biped`]
/// or a [`AutoArchetype::General`] creature/prop, and return `(archetype, bind_frame)`.
pub fn detect_archetype(welded: &WeldedMesh) -> (AutoArchetype, usize) {
    let bind_frame = pick_biped_bind_frame(welded);
    let arch = if is_upright_biped(welded, bind_frame) {
        AutoArchetype::Biped
    } else {
        AutoArchetype::General
    };
    (arch, bind_frame)
}

/// Refine canonical bind-frame choice from top 8 `ranked_canonical_frames` candidates by
/// penalizing asymmetric leg strides, uneven foot heights, high-velocity attack frames,
/// and twisted/diagonal torso poses.
fn pick_biped_bind_frame(welded: &WeldedMesh) -> usize {
    let ranked = ranked_canonical_frames(welded);
    if ranked.len() <= 1 || welded.vert_count() < 16 {
        return ranked.first().map(|&(f, _)| f).unwrap_or(0);
    }

    let nw = welded.vert_count();
    let f_count = welded.frame_count();
    let mut best_f = ranked[0].0;
    let mut best_sc = f32::INFINITY;
    for &(f, base_sc) in ranked.iter().take(8) {
        let pts = &welded.frames[f];
        let (lo, hi) = bounds(pts);
        let h = (hi[2] - lo[2]).max(1e-4);

        let mut cx = 0.0f32;
        let mut cy = 0.0f32;
        let mut cn = 0usize;
        for p in pts {
            let zf = (p[2] - lo[2]) / h;
            if (0.15..=0.90).contains(&zf) {
                cx += p[0];
                cy += p[1];
                cn += 1;
            }
        }
        if cn == 0 {
            for p in pts {
                cx += p[0];
                cy += p[1];
            }
            cn = nw;
        }
        cx /= cn as f32;
        cy /= cn as f32;
        let (lat_ax, merr) = sweep_mirror_plane(pts, [cx, cy], h);
        let fwd_ax = [lat_ax[1], -lat_ax[0], 0.0];

        let mut lf_sum = 0.0f32;
        let mut lf_n = 0usize;
        let mut rf_sum = 0.0f32;
        let mut rf_n = 0usize;
        let mut l_min_z = f32::INFINITY;
        let mut r_min_z = f32::INFINITY;
        let mut lo_r2 = 0.0f32;
        let mut lo_n = 0usize;
        for &p in pts {
            let zf = (p[2] - lo[2]) / h;
            if zf <= 0.36 {
                let rel = [p[0] - cx, p[1] - cy, 0.0];
                let lat = dot3(rel, lat_ax);
                let fp = dot3(rel, fwd_ax);
                lo_r2 += rel[0] * rel[0] + rel[1] * rel[1];
                lo_n += 1;
                if lat > 0.02 * h {
                    lf_sum += fp;
                    lf_n += 1;
                    l_min_z = l_min_z.min(p[2]);
                } else if lat < -0.02 * h {
                    rf_sum += fp;
                    rf_n += 1;
                    r_min_z = r_min_z.min(p[2]);
                }
            }
        }
        let stride_asym = if lf_n >= 4 && rf_n >= 4 {
            (lf_sum / lf_n as f32 - rf_sum / rf_n as f32).abs() / h
        } else {
            0.25
        };
        let foot_z_asym = if l_min_z.is_finite() && r_min_z.is_finite() {
            (l_min_z - r_min_z).abs() / h
        } else {
            0.25
        };
        let lo_xy_rms = (lo_r2 / lo_n.max(1) as f32).sqrt() / h;
        let vel = if f_count >= 24 {
            let step = (nw / 64).max(1);
            let pair_rms = |other: usize| -> f32 {
                let mut s = 0.0f32;
                let mut cnt = 0usize;
                for u in (0..nw).step_by(step) {
                    let d = dist3(pts[u], welded.frames[other][u]);
                    s += d * d;
                    cnt += 1;
                }
                (s / cnt.max(1) as f32).sqrt() / h
            };
            match (
                (f > 0).then(|| pair_rms(f - 1)),
                (f + 1 < f_count).then(|| pair_rms(f + 1)),
            ) {
                (Some(a), Some(b)) => a.min(b),
                (Some(a), None) | (None, Some(a)) => a,
                (None, None) => 0.0,
            }
            .min(0.12)
        } else {
            0.0
        };
        // Require BOTH legs to exist as two separate connected components below 0.28 H
        // (rejecting single-leg lunges like `TSkM Thrust[6]` where mirror rotation slices 1 calf),
        // and penalize high foot asymmetry (`SGirl Taunt1[12]`).
        let low_set: BTreeSet<usize> = (0..nw)
            .filter(|&u| (pts[u][2] - lo[2]) / h <= 0.28)
            .collect();
        let mut leg_comps: Vec<(usize, f32, f32)> = Vec::new();
        let mut vis = BTreeSet::new();
        for &s in &low_set {
            if !vis.insert(s) {
                continue;
            }
            let mut q = VecDeque::new();
            q.push_back(s);
            let mut cnt = 0usize;
            let mut lat_sum = 0.0f32;
            let mut min_z = f32::INFINITY;
            while let Some(u) = q.pop_front() {
                cnt += 1;
                lat_sum += dot3([pts[u][0] - cx, pts[u][1] - cy, 0.0], lat_ax);
                min_z = min_z.min(pts[u][2]);
                for &(nb, _) in &welded.adj[u] {
                    if low_set.contains(&nb) && vis.insert(nb) {
                        q.push_back(nb);
                    }
                }
            }
            if cnt >= 6 {
                leg_comps.push((cnt, lat_sum / cnt as f32, min_z));
            }
        }
        leg_comps.sort_by_key(|c| std::cmp::Reverse(c.0));
        let (two_leg_pen, comp_foot_asym) = if leg_comps.len() >= 2 {
            let sep = (leg_comps[0].1 - leg_comps[1].1).abs() / h;
            let fz = (leg_comps[0].2 - leg_comps[1].2).abs() / h;
            (if sep >= 0.065 { 0.0 } else { 0.50 }, fz)
        } else {
            (0.60, 0.25)
        };
        let sc = base_sc
            + 4.0 * (merr / h)
            + 3.0 * stride_asym
            + 5.0 * foot_z_asym.max(comp_foot_asym)
            + two_leg_pen
            + 1.8 * lo_xy_rms
            + 2.5 * vel;
        if sc < best_sc {
            best_sc = sc;
            best_f = f;
        }
    }
    best_f
}

fn is_upright_biped(welded: &WeldedMesh, bind_frame: usize) -> bool {
    let pts = &welded.frames[bind_frame];
    let nw = welded.vert_count();
    if nw < 48 || welded.triangles.len() < 24 {
        return false;
    }

    let (lo, hi) = bounds(pts);
    let z0 = lo[2];
    let h = (hi[2] - z0).max(1e-4);
    let dx = hi[0] - lo[0];
    let dy = hi[1] - lo[1];

    // Reject horizontal quadruped barrels (e.g. `TCowMesh`) and non-upright props.
    if h <= dx.max(dy) * 1.12 || is_quadruped_barrel(pts, lo, hi, z0, h) {
        return false;
    }

    let Some(axes) = find_biped_axes(welded, bind_frame) else {
        return false;
    };
    if axes.sym_err > 0.085 * axes.h_scale {
        return false;
    }

    // Verify two distinct lower leg clusters, torso mass, and head mass.
    let mut left_legs = Vec::new();
    let mut right_legs = Vec::new();
    let mut torso_cnt = 0usize;
    let mut head_cnt = 0usize;
    for &p in pts {
        let zf = (p[2] - z0) / axes.h_scale;
        let lat = dot3(sub3(p, axes.center), axes.lat_axis);
        if (0.02..=0.40).contains(&zf) {
            if lat > 0.02 * axes.h_scale {
                left_legs.push(lat);
            } else if lat < -0.02 * axes.h_scale {
                right_legs.push(lat);
            }
        } else if (0.50..=0.84).contains(&zf) {
            torso_cnt += 1;
        } else if p[2] >= axes.z_crown - 0.14 * axes.h_scale {
            head_cnt += 1;
        }
    }
    if left_legs.len() < 6 || right_legs.len() < 6 || torso_cnt < 12 || head_cnt < 4 {
        return false;
    }
    left_legs.sort_by(|a, b| a.total_cmp(b));
    right_legs.sort_by(|a, b| a.total_cmp(b));
    let leg_sep = left_legs[left_legs.len() / 2] - right_legs[right_legs.len() / 2];
    if leg_sep < 0.075 * axes.h_scale {
        return false;
    }

    // Reject 4-armed multi-limb creatures (`TNali`) and articulated-tail bipeds (`SkaarjTrooper`).
    !has_four_arms(welded, bind_frame, &axes) && !has_articulated_tail(welded, bind_frame, &axes)
}

/// Automatically build a complete initial skeletal rig, weights, and per-frame
/// transforms from `welded` without any reference skeleton.
pub fn fit_automatic(
    welded: &WeldedMesh,
    opts: &VertexToSkeletalOptions,
) -> Result<RigTransferOutput> {
    if welded.vert_count() == 0 || welded.frame_count() == 0 {
        return Err(ParseError::InvalidData {
            offset: 0,
            message: "welded mesh has no vertices or frames".into(),
        });
    }
    let (archetype, bind_frame) = detect_archetype(welded);
    match archetype {
        AutoArchetype::Biped => fit_biped(welded, bind_frame, opts),
        AutoArchetype::General => fit_general(welded, bind_frame, opts),
    }
}

// ============================================================================
// Archetype & Axis Detection Helpers
// ============================================================================

fn is_quadruped_barrel(pts: &[[f32; 3]], lo: [f32; 3], hi: [f32; 3], z0: f32, h: f32) -> bool {
    let x_span = hi[0] - lo[0];
    let y_span = hi[1] - lo[1];
    if x_span.min(y_span) < 0.65 * h {
        return false;
    }
    let mut bx_lo = f32::INFINITY;
    let mut bx_hi = f32::NEG_INFINITY;
    let mut by_lo = f32::INFINITY;
    let mut by_hi = f32::NEG_INFINITY;
    let cx = 0.5 * (lo[0] + hi[0]);
    let cy = 0.5 * (lo[1] + hi[1]);
    let mut low_mid = 0usize;
    for p in pts {
        if p[2] >= z0 + 0.24 * h && p[2] <= z0 + 0.52 * h {
            bx_lo = bx_lo.min(p[0]);
            bx_hi = bx_hi.max(p[0]);
            by_lo = by_lo.min(p[1]);
            by_hi = by_hi.max(p[1]);
            if p[2] <= z0 + 0.48 * h && (p[0] - cx).abs() < 0.22 * h && (p[1] - cy).abs() < 0.22 * h
            {
                low_mid += 1;
            }
        }
    }
    let band_min = (bx_hi - bx_lo).min(by_hi - by_lo);
    let band_max = (bx_hi - bx_lo).max(by_hi - by_lo);
    band_max >= 0.60 * h && band_min >= 0.35 * h && low_mid >= 12
}

fn sweep_mirror_plane(pts: &[[f32; 3]], center_xy: [f32; 2], h_ref: f32) -> ([f32; 3], f32) {
    sweep_mirror_plane_guided(pts, center_xy, h_ref, None)
}

/// Sweep `0..180` deg in 5-deg steps (plus `+-6` deg 1-deg refinement) minimizing a
/// blend of 80%-trimmed mirror error and capped mirror error, optionally preferring
/// planes whose normal aligns with lower-body two-leg separation (`leg_sep_dir`).
fn sweep_mirror_plane_guided(
    pts: &[[f32; 3]],
    center_xy: [f32; 2],
    h_ref: f32,
    leg_sep_dir: Option<[f32; 2]>,
) -> ([f32; 3], f32) {
    let nw = pts.len();
    let stride = (nw / 128).max(1);
    let cap = 0.14 * h_ref;
    let mirror_score = |normal: [f32; 3]| -> (f32, f32) {
        let mut errs = Vec::with_capacity(nw.div_ceil(stride));
        let mut capped_sum = 0.0f32;
        for p in pts.iter().step_by(stride) {
            let d = (p[0] - center_xy[0]) * normal[0] + (p[1] - center_xy[1]) * normal[1];
            let mp = [p[0] - 2.0 * d * normal[0], p[1] - 2.0 * d * normal[1], p[2]];
            let best_d2 = pts
                .iter()
                .map(|q| {
                    let ex = mp[0] - q[0];
                    let ey = mp[1] - q[1];
                    let ez = mp[2] - q[2];
                    ex * ex + ey * ey + ez * ez
                })
                .fold(f32::INFINITY, f32::min);
            let e = best_d2.sqrt();
            errs.push(e);
            capped_sum += e.min(cap);
        }
        errs.sort_by(|a, b| a.total_cmp(b));
        let take = ((errs.len() * 4) / 5).max(1);
        let trim = errs[..take].iter().sum::<f32>() / take as f32;
        let capped = capped_sum / errs.len().max(1) as f32;
        let leg_pen = if let Some(ld) = leg_sep_dir {
            let align = (normal[0] * ld[0] + normal[1] * ld[1]).abs();
            if align < 0.55 {
                0.08 * h_ref * (0.55 - align)
            } else {
                0.0
            }
        } else {
            0.0
        };
        (0.92 * trim + 0.08 * capped + leg_pen, trim)
    };

    let mut best_ang_deg = 90.0f32;
    let mut best_score = f32::INFINITY;
    let mut best_trim = f32::INFINITY;
    for step in 0..36 {
        let ang_deg = step as f32 * 5.0;
        let rad = ang_deg.to_radians();
        let n = [rad.cos(), rad.sin(), 0.0];
        let (sc, tr) = mirror_score(n);
        if sc < best_score {
            best_score = sc;
            best_trim = tr;
            best_ang_deg = ang_deg;
        }
    }

    let coarse = best_ang_deg;
    for delta in -6..=6 {
        let ang = (coarse + delta as f32).to_radians();
        let n = [ang.cos(), ang.sin(), 0.0];
        let (sc, tr) = mirror_score(n);
        if sc < best_score {
            best_score = sc;
            best_trim = tr;
            best_ang_deg = coarse + delta as f32;
        }
    }
    let rad = best_ang_deg.to_radians();
    ([rad.cos(), rad.sin(), 0.0], best_trim)
}

/// Resolve whether `tmp_fwd` (`+X` vs `-X`) points forward using consensus across:
/// (1) flat-footed sole-vs-ankle (`<= 0.07 H` vs `0.08..0.15 H`, avoiding forward-bent knees),
/// (2) all-frame anterior hand/arm extension relative to the torso spine in torso-local frame.
fn resolve_fwd_sign(
    welded: &WeldedMesh,
    bind_frame: usize,
    lat_axis: [f32; 3],
    mid_xy: [f32; 2],
    tmp_fwd: [f32; 3],
    h_raw: f32,
) -> f32 {
    let f_count = welded.frame_count();
    let stride = (f_count / 96).max(1);

    let max_h = (0..f_count)
        .step_by(stride)
        .map(|f| welded.height_at(f))
        .fold(h_raw, f32::max);

    // 1. Upright symmetric-foot sole (0..0.075 H) vs ankle (0.085..0.16 H) — avoids
    //    crouched/swimming frames (`flo[2]` lower than Breath `floor_z`) and knee crouch.
    let mut sole_frames: Vec<usize> = ranked_canonical_frames(welded)
        .iter()
        .take(24)
        .map(|&(f, _)| f)
        .collect();
    if !sole_frames.contains(&bind_frame) {
        sole_frames.insert(0, bind_frame);
    }
    let mut sole_deltas = Vec::new();
    for f in sole_frames {
        let fpts = &welded.frames[f];
        let (flo, fhi) = bounds(fpts);
        let fh = (fhi[2] - flo[2]).max(1e-4);
        if fh < 0.84 * max_h {
            continue;
        }
        let mut sole_f = 0.0f32;
        let mut sole_n = 0usize;
        let mut ank_f = 0.0f32;
        let mut ank_n = 0usize;
        let mut l_f = 0.0f32;
        let mut l_n = 0usize;
        let mut r_f = 0.0f32;
        let mut r_n = 0usize;
        for &p in fpts {
            let zf = (p[2] - flo[2]) / fh;
            let rel = [p[0] - mid_xy[0], p[1] - mid_xy[1], 0.0];
            let fp = dot3(rel, tmp_fwd);
            let lat = dot3(rel, lat_axis);
            if zf <= 0.075 {
                sole_f += fp;
                sole_n += 1;
                if lat >= 0.0 {
                    l_f += fp;
                    l_n += 1;
                } else {
                    r_f += fp;
                    r_n += 1;
                }
            } else if (0.085..=0.16).contains(&zf) {
                ank_f += fp;
                ank_n += 1;
            }
        }
        if sole_n >= 4 && ank_n >= 3 && l_n >= 2 && r_n >= 2 {
            let lr_gap = (l_f / l_n as f32 - r_f / r_n as f32).abs();
            if lr_gap <= 0.12 * fh {
                sole_deltas.push(sole_f / sole_n as f32 - ank_f / ank_n as f32);
            }
        }
    }

    // 2. Torso-relative anterior reach of outer moving limbs (`|lat| >= 0.13 H`), excluding rigid backpacks.
    let pts0 = &welded.frames[bind_frame];
    let (lo0, _) = bounds(pts0);
    let torso_idx: Vec<usize> = (0..pts0.len())
        .filter(|&u| {
            let zf = (pts0[u][2] - lo0[2]) / h_raw;
            let rel = [pts0[u][0] - mid_xy[0], pts0[u][1] - mid_xy[1], 0.0];
            (0.55..=0.82).contains(&zf) && dot3(rel, lat_axis).abs() <= 0.10 * h_raw
        })
        .collect();
    let arm_idx: Vec<usize> = (0..pts0.len())
        .filter(|&u| {
            let zf = (pts0[u][2] - lo0[2]) / h_raw;
            let rel = [pts0[u][0] - mid_xy[0], pts0[u][1] - mid_xy[1], 0.0];
            (0.45..=0.78).contains(&zf) && dot3(rel, lat_axis).abs() >= 0.13 * h_raw
        })
        .collect();
    let mut arm_fwd_sum = 0.0f32;
    let mut arm_fwd_cnt = 0usize;
    if torso_idx.len() >= 8 && arm_idx.len() >= 6 {
        let torso_src: Vec<[f32; 3]> = torso_idx.iter().map(|&u| pts0[u]).collect();
        let tw = vec![1.0f32; torso_src.len()];
        let torso_mean0 = mean_pts(&torso_src);
        for f in (0..f_count).step_by((f_count / 48).max(1)) {
            let torso_dst: Vec<[f32; 3]> = torso_idx.iter().map(|&u| welded.frames[f][u]).collect();
            let Some((r_t, t_t)) = fit_rigid_horn_opt(&torso_src, &torso_dst, &tw) else {
                continue;
            };
            let rt = mat3_transpose(&r_t);
            let mut sum_f = 0.0f32;
            for &u in &arm_idx {
                let pf = welded.frames[f][u];
                let p_loc = mat3_mul_vec(&rt, sub3(pf, t_t));
                sum_f += dot3(sub3(p_loc, torso_mean0), tmp_fwd);
            }
            arm_fwd_sum += sum_f / arm_idx.len() as f32;
            arm_fwd_cnt += 1;
        }
    }

    if sole_deltas.len() >= 8 {
        sole_deltas.sort_by(|a, b| a.total_cmp(b));
        let med = sole_deltas[sole_deltas.len() / 2];
        if med.abs() > 0.008 * h_raw {
            return med.signum();
        }
    }
    let mut score = 0.0f32;
    if !sole_deltas.is_empty() {
        sole_deltas.sort_by(|a, b| a.total_cmp(b));
        let med = sole_deltas[sole_deltas.len() / 2];
        if med.abs() > 0.004 * h_raw {
            score += (med / h_raw) * 2.5;
        }
    }
    if arm_fwd_cnt > 0 {
        let mean_af = arm_fwd_sum / arm_fwd_cnt as f32;
        if mean_af.abs() > 0.008 * h_raw {
            score += (mean_af / h_raw) * 1.2;
        }
    }
    if score.abs() > 0.01 {
        return score.signum();
    }

    // Fallback onto bind frame sole/ankle.
    let mut sole_f = 0.0f32;
    let mut sole_n = 0usize;
    let mut ank_f = 0.0f32;
    let mut ank_n = 0usize;
    for &p in pts0 {
        let zf = (p[2] - lo0[2]) / h_raw;
        let fp = dot3([p[0] - mid_xy[0], p[1] - mid_xy[1], 0.0], tmp_fwd);
        if zf <= 0.075 {
            sole_f += fp;
            sole_n += 1;
        } else if (0.085..=0.16).contains(&zf) {
            ank_f += fp;
            ank_n += 1;
        }
    }
    let fd = if sole_n > 0 && ank_n > 0 {
        sole_f / sole_n as f32 - ank_f / ank_n as f32
    } else {
        0.0
    };
    if fd.abs() > 0.004 * h_raw {
        fd.signum()
    } else if tmp_fwd[0] >= 0.0 {
        1.0
    } else {
        -1.0
    }
}

/// Estimate skull crown Z above torso, rejecting thin dorsal antennas/spikes (`< 6` verts
/// detached above the solid cranium, such as UT99 `Commando`).
fn estimate_skull_top(
    pts: &[[f32; 3]],
    center: [f32; 3],
    lat_axis: [f32; 3],
    fwd_axis: [f32; 3],
    z0: f32,
    h_raw: f32,
) -> f32 {
    let mut head_zs: Vec<f32> = pts
        .iter()
        .filter(|&&p| {
            let rel = [p[0] - center[0], p[1] - center[1], 0.0];
            dot3(rel, lat_axis).abs() <= 0.095 * h_raw
                && dot3(rel, fwd_axis).abs() <= 0.13 * h_raw
                && (p[2] - z0) >= 0.70 * h_raw
        })
        .map(|p| p[2])
        .collect();
    if head_zs.len() < 8 {
        return z0 + h_raw;
    }
    head_zs.sort_by(|a, b| a.total_cmp(b));
    let n = head_zs.len();
    let max_z = head_zs[n - 1];
    let z_90 = head_zs[(n * 9) / 10];
    // If < 8 vertices spike more than 0.045 H above the dense top-10% skull cap, clip them.
    let spike_cnt = head_zs
        .iter()
        .filter(|&&z| z > z_90 + 0.045 * h_raw)
        .count();
    let top = if spike_cnt > 0 && spike_cnt < 8 {
        head_zs[n - 1 - spike_cnt]
    } else {
        max_z
    };
    top.clamp(z0 + 0.84 * h_raw, z0 + h_raw)
}

fn find_biped_axes(welded: &WeldedMesh, bind_frame: usize) -> Option<BipedAxes> {
    let pts = &welded.frames[bind_frame];
    let nw = pts.len();
    if nw < 12 {
        return None;
    }
    let (lo, hi) = bounds(pts);
    let z0 = lo[2];
    let h_raw = (hi[2] - z0).max(1e-4);

    // Core XY center over torso + upper legs (`0.20..0.90 H`) resists arm-wave shift.
    let mut cx = 0.0f32;
    let mut cy = 0.0f32;
    let mut cn = 0usize;
    for p in pts {
        let zf = (p[2] - z0) / h_raw;
        if (0.20..=0.90).contains(&zf) {
            cx += p[0];
            cy += p[1];
            cn += 1;
        }
    }
    if cn == 0 {
        for p in pts {
            cx += p[0];
            cy += p[1];
        }
        cn = nw;
    }
    cx /= cn as f32;
    cy /= cn as f32;

    // Extract lower-body two-leg separation direction so symmetric coronal planes
    // (`TSkM` wide stance) never masquerade as the sagittal L/R mirror plane.
    let low_set: BTreeSet<usize> = (0..nw)
        .filter(|&u| (pts[u][2] - z0) / h_raw <= 0.34)
        .collect();
    let mut leg_comps: Vec<(usize, [f32; 2])> = Vec::new();
    let mut vis = BTreeSet::new();
    for &s in &low_set {
        if !vis.insert(s) {
            continue;
        }
        let mut q = VecDeque::new();
        q.push_back(s);
        let mut cnt = 0usize;
        let mut sx = 0.0f32;
        let mut sy = 0.0f32;
        while let Some(u) = q.pop_front() {
            cnt += 1;
            sx += pts[u][0];
            sy += pts[u][1];
            for &(nb, _) in &welded.adj[u] {
                if low_set.contains(&nb) && vis.insert(nb) {
                    q.push_back(nb);
                }
            }
        }
        if cnt >= 8 {
            leg_comps.push((cnt, [sx / cnt as f32, sy / cnt as f32]));
        }
    }
    leg_comps.sort_by_key(|c| std::cmp::Reverse(c.0));
    let leg_sep_dir = if leg_comps.len() >= 2 {
        let d = [
            leg_comps[0].1[0] - leg_comps[1].1[0],
            leg_comps[0].1[1] - leg_comps[1].1[1],
        ];
        let l = d[0].hypot(d[1]);
        (l >= 0.06 * h_raw).then_some([d[0] / l, d[1] / l])
    } else {
        None
    };

    let (best_norm, _) = sweep_mirror_plane_guided(pts, [cx, cy], h_raw, leg_sep_dir);
    let tmp_fwd = [best_norm[1], -best_norm[0], 0.0];

    // Refine midline lateral & forward center from legs + skull (resists asymmetric torso packs/arms).
    let mut core_lats = Vec::new();
    let mut core_fwds = Vec::new();
    for p in pts {
        let zf = (p[2] - z0) / h_raw;
        if (0.04..=0.45).contains(&zf) || zf >= 0.84 {
            let rel = [p[0] - cx, p[1] - cy, 0.0];
            core_lats.push(dot3(rel, best_norm));
            core_fwds.push(dot3(rel, tmp_fwd));
        }
    }
    if core_lats.len() < 12 {
        for p in pts {
            let zf = (p[2] - z0) / h_raw;
            if (0.50..=0.94).contains(&zf) {
                let rel = [p[0] - cx, p[1] - cy, 0.0];
                let l = dot3(rel, best_norm);
                if l.abs() <= 0.14 * h_raw {
                    core_lats.push(l);
                    core_fwds.push(dot3(rel, tmp_fwd));
                }
            }
        }
    }
    let (mid_x, mid_y) = if !core_lats.is_empty() {
        core_lats.sort_by(|a, b| a.total_cmp(b));
        core_fwds.sort_by(|a, b| a.total_cmp(b));
        let ml = core_lats[core_lats.len() / 2];
        let mf = core_fwds[core_fwds.len() / 2];
        (
            cx + ml * best_norm[0] + mf * tmp_fwd[0],
            cy + ml * best_norm[1] + mf * tmp_fwd[1],
        )
    } else {
        (cx, cy)
    };
    let center = [mid_x, mid_y, z0];

    let fwd_sign = resolve_fwd_sign(
        welded,
        bind_frame,
        best_norm,
        [mid_x, mid_y],
        tmp_fwd,
        h_raw,
    );
    let fwd_axis = [tmp_fwd[0] * fwd_sign, tmp_fwd[1] * fwd_sign, 0.0];
    // Unreal left-handed Z-up: Left = (-Y when facing +X) = [fwd.y, -fwd.x, 0].
    let lat_axis = [fwd_axis[1], -fwd_axis[0], 0.0];
    let (_, sym_err) = sweep_mirror_plane(pts, [mid_x, mid_y], h_raw);

    let z_crown = estimate_skull_top(pts, center, lat_axis, fwd_axis, z0, h_raw);
    let h_scale = (z_crown - z0).clamp(0.84 * h_raw, h_raw);

    Some(BipedAxes {
        center,
        z0,
        z_crown,
        h_scale,
        fwd_axis,
        lat_axis,
        sym_err,
    })
}

/// Bottom-up sublevel Union-Find height where the two main legs (`>= 12` verts each)
/// first merge into one torso pelvis component.
fn reeb_crotch_height(welded: &WeldedMesh, pts: &[[f32; 3]], z0: f32, h_raw: f32) -> Option<f32> {
    let nw = pts.len();
    let mut order: Vec<usize> = (0..nw).collect();
    order.sort_by(|&a, &b| pts[a][2].total_cmp(&pts[b][2]));
    let mut uf: Vec<usize> = (0..nw).collect();
    let mut sz = vec![1usize; nw];
    let mut active = vec![false; nw];

    fn uf_find(uf: &mut [usize], mut x: usize) -> usize {
        while uf[x] != x {
            uf[x] = uf[uf[x]];
            x = uf[x];
        }
        x
    }

    for &u in &order {
        active[u] = true;
        for &(nb, _) in &welded.adj[u] {
            if !active[nb] {
                continue;
            }
            let ra = uf_find(&mut uf, u);
            let rb = uf_find(&mut uf, nb);
            if ra != rb {
                if sz[ra] >= 12 && sz[rb] >= 12 && (pts[u][2] - z0) >= 0.30 * h_raw {
                    return Some(pts[u][2]);
                }
                if sz[ra] >= sz[rb] {
                    uf[rb] = ra;
                    sz[ra] += sz[rb];
                } else {
                    uf[ra] = rb;
                    sz[rb] += sz[ra];
                }
            }
        }
    }
    None
}

/// Detect 4-armed creatures (`TNali`) either on `bind_frame` or on an ultra-symmetric
/// upright frame (`sym_err <= 0.010 H`) by counting exterior arm components
/// (`r > 0.135 H`) and bimodal lateral reach profiles on both sides.
fn has_four_arms(welded: &WeldedMesh, bind_frame: usize, axes: &BipedAxes) -> bool {
    let mut check_frames = vec![bind_frame];
    let ranked = ranked_canonical_frames(welded);
    for &(f, _) in ranked.iter().take(24) {
        if f != bind_frame && !check_frames.contains(&f) {
            check_frames.push(f);
            if check_frames.len() >= 4 {
                break;
            }
        }
    }

    for (fi, &f) in check_frames.iter().enumerate() {
        let pts = &welded.frames[f];
        let (lo, hi) = bounds(pts);
        let h_raw = (hi[2] - lo[2]).max(1e-4);
        if h_raw < 0.80 * axes.h_scale {
            continue;
        }
        let mut cx = 0.0f32;
        let mut cy = 0.0f32;
        for p in pts {
            cx += p[0];
            cy += p[1];
        }
        cx /= pts.len().max(1) as f32;
        cy /= pts.len().max(1) as f32;
        let (lat_ax, merr) = sweep_mirror_plane(pts, [cx, cy], h_raw);
        if fi > 0 && merr > 0.010 * h_raw {
            continue;
        }
        let fwd_ax = [lat_ax[1], -lat_ax[0], 0.0];

        // Topological exterior arm components (`>= 10` verts, `|mean_lat| >= 0.095 H`).
        let ext: BTreeSet<usize> = (0..pts.len())
            .filter(|&u| {
                let zf = (pts[u][2] - lo[2]) / h_raw;
                let rel = [pts[u][0] - cx, pts[u][1] - cy, 0.0];
                let lat = dot3(rel, lat_ax);
                let fwd = dot3(rel, fwd_ax);
                (0.40..=0.88).contains(&zf) && lat.hypot(fwd) > 0.135 * h_raw
            })
            .collect();
        let mut vis = BTreeSet::new();
        let mut l_cnt = 0usize;
        let mut r_cnt = 0usize;
        for &u in &ext {
            if !vis.insert(u) {
                continue;
            }
            let mut q = VecDeque::new();
            q.push_back(u);
            let mut cnt = 0usize;
            let mut lat_sum = 0.0f32;
            while let Some(v) = q.pop_front() {
                cnt += 1;
                lat_sum += (pts[v][0] - cx) * lat_ax[0] + (pts[v][1] - cy) * lat_ax[1];
                for &(nb, _) in &welded.adj[v] {
                    if ext.contains(&nb) && vis.insert(nb) {
                        q.push_back(nb);
                    }
                }
            }
            if cnt >= 10 {
                let mean_lat = lat_sum / cnt as f32;
                if mean_lat > 0.095 * h_raw {
                    l_cnt += 1;
                } else if mean_lat < -0.095 * h_raw {
                    r_cnt += 1;
                }
            }
        }
        if l_cnt >= 2 && r_cnt >= 2 {
            return true;
        }

        if fi == 0 || merr <= 0.010 * h_raw {
            let check_side = |side: f32| -> bool {
                let points: Vec<(f32, f32)> = pts
                    .iter()
                    .filter_map(|&p| {
                        let lat = ((p[0] - cx) * lat_ax[0] + (p[1] - cy) * lat_ax[1]) * side;
                        let zf = (p[2] - lo[2]) / h_raw;
                        (lat > 0.12 * h_raw && (0.38..=0.88).contains(&zf)).then_some((p[2], lat))
                    })
                    .collect();
                if points.len() < 16 {
                    return false;
                }
                let bin_h = 0.04 * h_raw;
                let z_min = points.iter().map(|p| p.0).fold(f32::INFINITY, f32::min);
                let nbins = points
                    .iter()
                    .map(|p| ((p.0 - z_min) / bin_h) as usize)
                    .max()
                    .unwrap_or(0)
                    + 1;
                let mut reach = vec![0.0f32; nbins];
                let mut count = vec![0usize; nbins];
                for &(z, lat) in &points {
                    let b = ((z - z_min) / bin_h) as usize;
                    reach[b] = reach[b].max(lat);
                    count[b] += 1;
                }
                for i in 1..nbins.saturating_sub(1) {
                    let above = reach[i + 1..].iter().copied().fold(0.0, f32::max);
                    let below = reach[..i].iter().copied().fold(0.0, f32::max);
                    let n_above: usize = count[i + 1..].iter().sum();
                    let n_below: usize = count[..i].iter().sum();
                    if n_above >= 8 && n_below >= 8 && reach[i] <= 0.72 * above.min(below) {
                        return true;
                    }
                }
                false
            };
            if check_side(1.0) && check_side(-1.0) {
                return true;
            }
        }
    }
    false
}

/// Detect creatures with an independently articulated tail (`SkaarjTrooper`) by checking
/// midline posterior appendages behind the pelvis spine across sampled frames.
fn has_articulated_tail(welded: &WeldedMesh, bind_frame: usize, axes: &BipedAxes) -> bool {
    let pts = &welded.frames[bind_frame];
    let h = axes.h_scale;
    if welded.frame_count() < 4 {
        return false;
    }

    // Use overall body XY center (`0.10..=0.90 H`) rather than forward-tilted head (`axes.center`)
    // or shin/tail-biased slice medians so `TSkM`'s pelvis sits near 0.0 while `SkaarjTrooper`'s
    // tail (`-0.22 H`) triggers cleanly.
    let body_fwds: Vec<f32> = pts
        .iter()
        .filter_map(|&p| {
            let rel = sub3(p, axes.center);
            let zf = (p[2] - axes.z0) / h;
            let lat = dot3(rel, axes.lat_axis).abs();
            ((0.10..=0.90).contains(&zf) && lat < 0.14 * h).then(|| dot3(rel, axes.fwd_axis))
        })
        .collect();
    if body_fwds.len() < 8 {
        return false;
    }
    let pel_mid_fwd = body_fwds.iter().sum::<f32>() / body_fwds.len() as f32;

    // Upper torso (`0.58..=0.84 H`) strictly above tail root so tail vertices never bias torso.
    let torso_idx: Vec<usize> = (0..pts.len())
        .filter(|&u| {
            let rel = sub3(pts[u], axes.center);
            let lat = dot3(rel, axes.lat_axis).abs();
            let fwd = dot3(rel, axes.fwd_axis) - pel_mid_fwd;
            let zf = (pts[u][2] - axes.z0) / h;
            lat < 0.18 * h && fwd > -0.20 * h && (0.58..=0.84).contains(&zf)
        })
        .collect();
    if torso_idx.len() < 8 {
        return false;
    }

    let mut torso_fwds: Vec<f32> = torso_idx
        .iter()
        .map(|&u| dot3(sub3(pts[u], axes.center), axes.fwd_axis) - pel_mid_fwd)
        .collect();
    torso_fwds.sort_by(|a, b| a.total_cmp(b));
    let torso_med = torso_fwds[torso_fwds.len() / 2];

    // Strict sagittal midline (`|lat| < 0.08 H`) at pelvic/tail height (`0.26..=0.56 H`)
    // protruding cleanly behind body midline (`fwd < -0.190 H && fwd < torso_med - 0.175 H`)
    // AND extending sharply past its mesh neighborhood (`nb_gap >= 0.095 H`):
    // catches `SkaarjTrooper` tail tip (`-0.24 H`, `nb_gap=0.153`, moving 0.55 H) while
    // keeping armored biped pelvic plates (`TSkM` `nb_gap <= 0.066`) as `Biped`.
    let tail_cands: Vec<usize> = (0..pts.len())
        .filter(|&u| {
            let rel = sub3(pts[u], axes.center);
            let fwd = dot3(rel, axes.fwd_axis) - pel_mid_fwd;
            let lat = dot3(rel, axes.lat_axis).abs();
            let zf = (pts[u][2] - axes.z0) / h;
            if lat >= 0.08 * h
                || !(0.26..=0.56).contains(&zf)
                || fwd >= -0.190 * h
                || fwd >= torso_med - 0.175 * h
            {
                return false;
            }
            let max_nb_fwd = welded.adj[u]
                .iter()
                .map(|&(nb, _)| dot3(sub3(pts[nb], axes.center), axes.fwd_axis) - pel_mid_fwd)
                .fold(f32::NEG_INFINITY, f32::max);
            (max_nb_fwd - fwd) >= 0.095 * h
        })
        .collect();
    if tail_cands.is_empty() {
        return false;
    }

    let torso_src: Vec<[f32; 3]> = torso_idx.iter().map(|&u| pts[u]).collect();
    let tail_src: Vec<[f32; 3]> = tail_cands.iter().map(|&u| pts[u]).collect();
    let tw = vec![1.0f32; torso_src.len()];
    let step = (welded.frame_count() / 64).max(1);
    let mut high_disp_frames = 0usize;
    for f in (0..welded.frame_count()).step_by(step) {
        let torso_dst: Vec<[f32; 3]> = torso_idx.iter().map(|&u| welded.frames[f][u]).collect();
        let Some((rt, tt)) = fit_rigid_horn_opt(&torso_src, &torso_dst, &tw) else {
            continue;
        };
        let mut max_d = 0.0f32;
        let mut sse = 0.0f32;
        for (&u, &p0) in tail_cands.iter().zip(&tail_src) {
            let pred = add3(mat3_mul_vec(&rt, p0), tt);
            let d = dist3(pred, welded.frames[f][u]);
            max_d = max_d.max(d);
            sse += d * d;
        }
        let rms = (sse / tail_cands.len() as f32).sqrt();
        if rms > 0.065 * h || max_d > 0.11 * h {
            high_disp_frames += 1;
        }
    }
    high_disp_frames >= 3
}

// ============================================================================
// Path A: PS2-Calibrated Biped Auto-Rigger
// ============================================================================

const BIPED_BONE_DEFS: &[(&str, i32)] = &[
    ("Bip01", -1),            // 0
    ("Bip01 Pelvis", 0),      // 1
    ("Bip01 Spine", 1),       // 2
    ("Bip01 Spine1", 2),      // 3
    ("Bip01 Spine2", 3),      // 4
    ("Bip01 Neck", 4),        // 5
    ("Bip01 Head", 5),        // 6
    ("Bip01 L Clavicle", 4),  // 7
    ("Bip01 L UpperArm", 7),  // 8
    ("Bip01 L Forearm", 8),   // 9
    ("Bip01 L Hand", 9),      // 10
    ("Bip01 L Finger0", 10),  // 11
    ("Bip01 R Clavicle", 4),  // 12
    ("Bip01 R UpperArm", 12), // 13
    ("Bip01 R Forearm", 13),  // 14
    ("Bip01 R Hand", 14),     // 15
    ("Bip01 R Finger0", 15),  // 16
    ("Bip01 L Thigh", 1),     // 17
    ("Bip01 L Calf", 17),     // 18
    ("Bip01 L Foot", 18),     // 19
    ("Bip01 L Toe0", 19),     // 20
    ("Bip01 R Thigh", 1),     // 21
    ("Bip01 R Calf", 21),     // 22
    ("Bip01 R Foot", 22),     // 23
    ("Bip01 R Toe0", 23),     // 24
];

const B_ROOT: usize = 0;
const B_PELVIS: usize = 1;
const B_SPINE: usize = 2;
const B_SPINE1: usize = 3;
const B_SPINE2: usize = 4;
const B_NECK: usize = 5;
const B_HEAD: usize = 6;
const B_LCLAV: usize = 7;
const B_LUARM: usize = 8;
const B_LFARM: usize = 9;
const B_LHAND: usize = 10;
const B_LFING: usize = 11;
const B_RCLAV: usize = 12;
const B_RUARM: usize = 13;
const B_RFARM: usize = 14;
const B_RHAND: usize = 15;
const B_RFING: usize = 16;
const B_LTHIGH: usize = 17;
const B_LCALF: usize = 18;
const B_LFOOT: usize = 19;
const B_LTOE: usize = 20;
const B_RTHIGH: usize = 21;
const B_RCALF: usize = 22;
const B_RFOOT: usize = 23;
const B_RTOE: usize = 24;

const DRIVING_BONES: [usize; 18] = [
    B_PELVIS, B_SPINE, B_SPINE1, B_SPINE2, B_NECK, B_HEAD, B_LUARM, B_LFARM, B_LHAND, B_RUARM,
    B_RFARM, B_RHAND, B_LTHIGH, B_LCALF, B_LFOOT, B_RTHIGH, B_RCALF, B_RFOOT,
];

const REG_CORE: u8 = 0;
const REG_HEAD: u8 = 1;
const REG_LARM: u8 = 2;
const REG_RARM: u8 = 3;
const REG_LLEG: u8 = 4;
const REG_RLEG: u8 = 5;

fn macro_region_of_bone(b: usize) -> u8 {
    match b {
        B_NECK | B_HEAD => REG_HEAD,
        B_LCLAV | B_LUARM | B_LFARM | B_LHAND | B_LFING => REG_LARM,
        B_RCLAV | B_RUARM | B_RFARM | B_RHAND | B_RFING => REG_RARM,
        B_LTHIGH | B_LCALF | B_LFOOT | B_LTOE => REG_LLEG,
        B_RTHIGH | B_RCALF | B_RFOOT | B_RTOE => REG_RLEG,
        _ => REG_CORE,
    }
}

struct BipedLandmarks {
    z_shoulder: f32,
    z_hip_est: f32,
    sh_hw: f32,
    hip_lat_mid: f32,
    region_of: Vec<u8>,
}

fn fit_biped(
    welded: &WeldedMesh,
    bind_frame: usize,
    opts: &VertexToSkeletalOptions,
) -> Result<RigTransferOutput> {
    let nw = welded.vert_count();
    let f_count = welded.frame_count();
    let pts = &welded.frames[bind_frame];
    let axes = find_biped_axes(welded, bind_frame).ok_or_else(|| ParseError::InvalidData {
        offset: 0,
        message: "failed to extract bilateral biped axes".into(),
    })?;
    let h = axes.h_scale;

    // Motion-first cluster discovery (identical to Path B's exact <0.5 UU trajectory
    // segmentation!) avoids single-frame Z/lat slicing failures on backpacks, raised
    // Taunt1 arms, and TreadLg pointed toes.
    let raw_labels = discover_rigid_clusters(welded, pts, h, 22);
    let (mut label, mut lm) = label_motion_clusters_as_biped(welded, pts, &axes, &raw_labels);

    // Ensure every major anatomical limb/head cluster has >= 4 vertices and clean boundaries.
    refine_biped_clusters(welded, pts, &axes, &mut lm, &mut label);

    lm.region_of = label.iter().map(|&b| macro_region_of_bone(b)).collect();
    let (full_fits, full_fit_rms) = fit_cluster_full_frames(welded, pts, &label, &lm.region_of);
    let j_pos =
        solve_biped_joint_centers(welded, pts, &axes, &lm, &label, &full_fits, &full_fit_rms);

    let (skeleton, bind_globals, weights) =
        build_biped_skeleton_and_weights(welded, pts, &axes, &label, &j_pos);

    let bind_positions = pts.to_vec();
    let bone_side = classify_bone_sides(&skeleton);
    let bone_dist = skeleton_tree_distances(&skeleton);
    let n_bones = skeleton.bones.len();
    let mut skin_allowed = vec![true; n_bones];
    for b in [B_ROOT, B_LCLAV, B_RCLAV, B_LFING, B_RFING, B_LTOE, B_RTOE] {
        skin_allowed[b] = false;
    }
    for b in [B_SPINE, B_SPINE1, B_NECK] {
        if label.iter().filter(|&&l| l == b).count() < 3 {
            skin_allowed[b] = false;
        }
    }

    // Keep spine links with >= 3 vertices skinnable; if Spine/Spine1 received 0 vertices
    // because Torso stayed as 1 rigid Chest + 1 Pelvis cluster, collapse only for pose fitting
    // while keeping canonical 25-bone hierarchy intact.
    let bone_poses = fit_initial_bone_poses(
        welded,
        &skeleton,
        &bind_globals,
        &bind_positions,
        &weights,
        opts.rigid_bone_lengths,
    );
    let _ = (nw, f_count);

    let mut out = RigTransferOutput {
        skeleton,
        bind_globals,
        bind_positions,
        bind_frame,
        weights,
        bone_poses,
        bone_side,
        bone_dist,
        skin_allowed,
        oracle: RefOracleData {
            oracle_joint_names: Vec::new(),
            oracle_joints_pc: Vec::new(),
            oracle_weights: Vec::new(),
            shared_uv_atlas: false,
            median_uv_distance: 1.0,
        },
    };
    if !opts.rigid_bone_lengths {
        prune_unused_leaf_bones(&mut out);
    }
    Ok(out)
}

/// Map motion-discovered rigid clusters onto the 18 driving `Bip01` bones using a
/// cluster-level kinematic MST + Reeb lower-body topology + proximal-socket geodesic
/// ordering, keeping forward weapon-holding arms/hands and raised Taunt1 arms intact.
fn label_motion_clusters_as_biped(
    welded: &WeldedMesh,
    pts: &[[f32; 3]],
    axes: &BipedAxes,
    raw_labels: &[usize],
) -> (Vec<usize>, BipedLandmarks) {
    let nw = pts.len();
    let f_count = welded.frame_count();
    let h = axes.h_scale;
    let lat_of = |p: [f32; 3]| dot3(sub3(p, axes.center), axes.lat_axis);
    let fwd_of = |p: [f32; 3]| dot3(sub3(p, axes.center), axes.fwd_axis);

    let k = raw_labels.iter().copied().max().unwrap_or(0) + 1;
    let mut c_verts = vec![Vec::<usize>::new(); k];
    for (u, &c) in raw_labels.iter().enumerate() {
        c_verts[c].push(u);
    }
    let centroids: Vec<[f32; 3]> = c_verts
        .iter()
        .map(|vs| mean_pts(&vs.iter().map(|&u| pts[u]).collect::<Vec<_>>()))
        .collect();

    // Baseline landmarks for macro bounds & fallback splitting.
    let mut sh_lats: Vec<f32> = pts
        .iter()
        .filter(|p| {
            let dz = axes.z_crown - p[2];
            dz >= 0.08 * h && dz <= 0.22 * h
        })
        .map(|&p| lat_of(p).abs())
        .collect();
    sh_lats.sort_by(|a, b| a.total_cmp(b));
    let sh_span = sh_lats
        .get((sh_lats.len() * 9) / 10)
        .copied()
        .unwrap_or(0.16 * h);
    let sh_hw = (0.68 * sh_span).clamp(0.075 * h, 0.135 * h);
    let z_shoulder = axes.z_crown - 0.135 * h;
    let z_crotch_opt = reeb_crotch_height(welded, pts, axes.z0, h);
    let mut z_hip_est =
        (axes.z_crown - 0.385 * h).clamp(axes.z_crown - 0.44 * h, axes.z_crown - 0.33 * h);
    if let Some(zc) = z_crotch_opt {
        let z_from_c = zc + 0.045 * h;
        if (z_from_c - z_hip_est).abs() <= 0.16 * h && z_from_c >= axes.z0 + 0.38 * h {
            z_hip_est = 0.35 * z_hip_est + 0.65 * z_from_c;
        }
    }

    // Reeb leg tubes strictly below crotch merge height so L/R thighs stay separated up to pelvis crease.
    let z_leg_cut = z_crotch_opt.map_or(z_hip_est - 0.03 * h, |zc| zc - 0.25);
    let reeb_leg_side = classify_leg_tubes_reeb(welded, pts, axes, z_leg_cut);
    let mut l_leg_lats = Vec::new();
    let mut r_leg_lats = Vec::new();
    for (u, &s) in reeb_leg_side.iter().enumerate() {
        if s == 1 {
            l_leg_lats.push(lat_of(pts[u]));
        } else if s == -1 {
            r_leg_lats.push(lat_of(pts[u]));
        }
    }
    let hip_lat_mid = if !l_leg_lats.is_empty() && !r_leg_lats.is_empty() {
        let ml = l_leg_lats.iter().sum::<f32>() / l_leg_lats.len() as f32;
        let mr = r_leg_lats.iter().sum::<f32>() / r_leg_lats.len() as f32;
        0.5 * (ml + mr)
    } else {
        0.0
    };
    let is_bilateral_hip = |c: usize| -> bool {
        if c_verts[c].len() < 8 {
            return false;
        }
        if (lat_of(centroids[c]) - hip_lat_mid).abs() >= 0.045 * h {
            return false;
        }
        let l_cnt = c_verts[c]
            .iter()
            .filter(|&&u| lat_of(pts[u]) - hip_lat_mid > 0.02 * h)
            .count();
        let r_cnt = c_verts[c]
            .iter()
            .filter(|&&u| lat_of(pts[u]) - hip_lat_mid < -0.02 * h)
            .count();
        l_cnt >= 4 && r_cnt >= 4 && l_cnt.min(r_cnt) * 5 >= c_verts[c].len()
    };

    // Compute cluster adjacency, shared edge counts, and boundary points.
    let mut c_adj = vec![BTreeSet::<usize>::new(); k];
    let mut shared_edges = vec![vec![0usize; k]; k];
    let mut boundary_pts = vec![vec![Vec::<[f32; 3]>::new(); k]; k];
    for &(u, v) in &welded.edges {
        let cu = raw_labels[u];
        let cv = raw_labels[v];
        if cu != cv {
            c_adj[cu].insert(cv);
            c_adj[cv].insert(cu);
            shared_edges[cu][cv] += 1;
            shared_edges[cv][cu] += 1;
            boundary_pts[cu][cv].push(pts[u]);
            boundary_pts[cu][cv].push(pts[v]);
            boundary_pts[cv][cu].push(pts[u]);
            boundary_pts[cv][cu].push(pts[v]);
        }
    }

    // Sample cluster rigid transforms for joint-residual MST & chest-relative rigidity scoring.
    let sample_step = (f_count / 64).max(1);
    let sample_frames: Vec<usize> = (0..f_count).step_by(sample_step).collect();
    let mut c_xfs: Vec<Vec<Transform3>> = Vec::with_capacity(k);
    let mut c_rms: Vec<Vec<f32>> = Vec::with_capacity(k);
    for vs in &c_verts {
        if vs.len() < 3 {
            c_xfs.push(vec![(MAT3_IDENTITY, [0.0; 3]); sample_frames.len()]);
            c_rms.push(vec![0.0; sample_frames.len()]);
            continue;
        }
        let src_p: Vec<[f32; 3]> = vs.iter().map(|&u| pts[u]).collect();
        let w_p = vec![1.0f32; src_p.len()];
        let mut xfs = Vec::with_capacity(sample_frames.len());
        let mut rms = Vec::with_capacity(sample_frames.len());
        for &f in &sample_frames {
            let dst_p: Vec<[f32; 3]> = vs.iter().map(|&u| welded.frames[f][u]).collect();
            let xf = fit_rigid_horn_opt(&src_p, &dst_p, &w_p).unwrap_or((MAT3_IDENTITY, [0.0; 3]));
            let mut sse = 0.0f32;
            for (&p0, &p1) in src_p.iter().zip(&dst_p) {
                let pred = add3(mat3_mul_vec(&xf.0, p0), xf.1);
                let d = dist3(pred, p1);
                sse += d * d;
            }
            rms.push((sse / src_p.len().max(1) as f32).sqrt());
            xfs.push(xf);
        }
        c_xfs.push(xfs);
        c_rms.push(rms);
    }

    // Step 1: Identify clear Head, Reeb Leg, and Chest-Core anchor clusters.
    const C_UNASSIGNED: u8 = 255;
    let mut c_reg = vec![C_UNASSIGNED; k];
    for c in 0..k {
        if c_verts[c].is_empty() {
            continue;
        }
        let l_tube = c_verts[c]
            .iter()
            .filter(|&&u| reeb_leg_side[u] == 1)
            .count();
        let r_tube = c_verts[c]
            .iter()
            .filter(|&&u| reeb_leg_side[u] == -1)
            .count();
        if l_tube > r_tube && l_tube * 3 >= c_verts[c].len() {
            c_reg[c] = REG_LLEG;
            continue;
        }
        if r_tube > l_tube && r_tube * 3 >= c_verts[c].len() {
            c_reg[c] = REG_RLEG;
            continue;
        }
        let cent = centroids[c];
        let lat = lat_of(cent);
        let z_top = c_verts[c]
            .iter()
            .map(|&u| pts[u][2])
            .fold(f32::NEG_INFINITY, f32::max);
        let z_bot = c_verts[c]
            .iter()
            .map(|&u| pts[u][2])
            .fold(f32::INFINITY, f32::min);
        if cent[2] >= z_shoulder + 0.025 * h && lat.abs() < 0.095 * h {
            c_reg[c] = REG_HEAD;
        } else if z_top <= z_hip_est - 0.02 * h
            && z_bot < z_hip_est - 0.08 * h
            && !is_bilateral_hip(c)
        {
            c_reg[c] = if lat - hip_lat_mid >= 0.0 {
                REG_LLEG
            } else {
                REG_RLEG
            };
        }
    }

    // Chest anchor (`c_chest`): prioritize true midline upper-torso (`|lat| <= 0.06 H`, `|fwd| <= 0.06 H`)
    // so an off-center Forearm (`Soldier c04`) is never picked over Chest (`c00`).
    let c_chest = (0..k)
        .filter(|&c| {
            !c_verts[c].is_empty()
                && c_reg[c] == C_UNASSIGNED
                && centroids[c][2] >= axes.z0 + 0.58 * h
                && centroids[c][2] <= axes.z_crown - 0.05 * h
                && lat_of(centroids[c]).abs() <= 0.06 * h
                && fwd_of(centroids[c]) <= 0.065 * h
        })
        .max_by(|&a, &b| {
            let sc = |c: usize| -> f32 {
                c_verts[c].len() as f32
                    - 250.0 * (lat_of(centroids[c]).abs() / h)
                    - 80.0 * (fwd_of(centroids[c]).abs() / h)
            };
            sc(a).total_cmp(&sc(b))
        })
        .or_else(|| {
            (0..k)
                .filter(|&c| !c_verts[c].is_empty() && c_reg[c] == C_UNASSIGNED)
                .min_by(|&a, &b| {
                    lat_of(centroids[a])
                        .abs()
                        .total_cmp(&lat_of(centroids[b]).abs())
                })
        })
        .unwrap_or(0);

    // Measure each cluster's RMS deviation relative to `c_chest` rigid motion.
    let mut rel_chest_err = vec![0.0f32; k];
    for (c, vs) in c_verts.iter().enumerate() {
        if vs.is_empty() || c == c_chest || sample_frames.is_empty() {
            continue;
        }
        let mut errs = Vec::with_capacity(sample_frames.len());
        for (si, &f) in sample_frames.iter().enumerate() {
            let (rc, tc) = c_xfs[c_chest][si];
            let mut sse = 0.0f32;
            for &u in vs {
                let pred = add3(mat3_mul_vec(&rc, pts[u]), tc);
                let d = dist3(pred, welded.frames[f][u]);
                sse += d * d;
            }
            errs.push((sse / vs.len() as f32).sqrt());
        }
        errs.sort_by(|a, b| a.total_cmp(b));
        rel_chest_err[c] = errs[(errs.len() * 8) / 10];
    }

    // Mark strict midline torso/pelvis/backpack clusters as `REG_CORE` (excluding anterior weapon hands & lateral arms).
    let mut is_core_rigid = vec![false; k];
    is_core_rigid[c_chest] = true;
    c_reg[c_chest] = REG_CORE;
    for (c, &cent) in centroids.iter().enumerate() {
        if c_verts[c].is_empty() || c_reg[c] != C_UNASSIGNED {
            continue;
        }
        let lat = lat_of(cent).abs();
        let fwd = fwd_of(cent);
        let zf = (cent[2] - axes.z0) / h;
        let is_core_torso = zf >= 0.48
            && cent[2] <= axes.z_crown - 0.04 * h
            && lat < 0.065 * h
            && fwd <= 0.065 * h
            && rel_chest_err[c] <= 0.055 * h;
        // Also allow lower midline pelvis (`lat < 0.032 H` above `z_hip_est - 0.08 H`) if it didn't bend into a single thigh.
        let is_mid_pelvis = cent[2] >= z_hip_est - 0.08 * h
            && cent[2] <= z_shoulder - 0.05 * h
            && lat < 0.032 * h
            && fwd <= 0.055 * h
            && rel_chest_err[c] <= 0.085 * h;
        if is_core_torso || is_mid_pelvis {
            is_core_rigid[c] = true;
            c_reg[c] = REG_CORE;
        }
    }

    // Step 2: Build cluster kinematic MST rooted at `c_chest` so weapon-holding hands (`fwd > +0.07 H`, `lat ~ 0`)
    // wire cleanly onto `Forearm -> UpperArm` and upper thighs (`Soldier c11`, `Commando c18`) wire onto `Legs`.
    let mut edge_w = vec![vec![f32::INFINITY; k]; k];
    let rms_cut = 0.055 * h;
    for a in 0..k {
        if c_verts[a].is_empty() {
            continue;
        }
        for b in (a + 1)..k {
            if c_verts[b].is_empty() {
                continue;
            }
            let se = shared_edges[a][b];
            let c_prior = if se > 0 {
                mean_pts(&boundary_pts[a][b])
            } else {
                lerp3(centroids[a], centroids[b], 0.5)
            };
            let mut d_min = 0.0f32;
            if se == 0 {
                d_min = f32::INFINITY;
                for &ua in &c_verts[a] {
                    for &ub in &c_verts[b] {
                        d_min = d_min.min(dist3(pts[ua], pts[ub]));
                    }
                }
            }
            let mut max_rel_cos = 0.0f32;
            let mut filt_a = Vec::new();
            let mut filt_b = Vec::new();
            for si in 0..sample_frames.len() {
                if c_rms[a][si] > rms_cut || c_rms[b][si] > rms_cut {
                    continue;
                }
                let rel = mat3_mul(&mat3_transpose(&c_xfs[a][si].0), &c_xfs[b][si].0);
                let tr = ((rel[0][0] + rel[1][1] + rel[2][2]) - 1.0) * 0.5;
                max_rel_cos = max_rel_cos.max(1.0 - tr.clamp(-1.0, 1.0));
                filt_a.push(c_xfs[a][si]);
                filt_b.push(c_xfs[b][si]);
            }
            let jnt_res = if filt_a.len() >= 3 && max_rel_cos >= 0.025 {
                let raw_j = solve_joint_center_with_prior(&filt_a, &filt_b, Some(c_prior));
                let drift = dist3(raw_j, c_prior);
                let c_sol = if drift.is_finite() && drift <= 0.16 * h {
                    raw_j
                } else {
                    c_prior
                };
                let sse: f64 = filt_a
                    .iter()
                    .zip(&filt_b)
                    .map(|(xa, xb)| {
                        let pa = add3(mat3_mul_vec(&xa.0, c_sol), xa.1);
                        let pb = add3(mat3_mul_vec(&xb.0, c_sol), xb.1);
                        let d = sub3(pa, pb);
                        (d[0] as f64).powi(2) + (d[1] as f64).powi(2) + (d[2] as f64).powi(2)
                    })
                    .sum();
                (sse / filt_a.len() as f64).sqrt() as f32
            } else {
                0.0
            };

            let leg_cross = (c_reg[a] == REG_LLEG && c_reg[b] == REG_RLEG)
                || (c_reg[a] == REG_RLEG && c_reg[b] == REG_LLEG);
            let mut w = if se > 0 {
                (jnt_res / h - 0.005 * (se.min(20) as f32 / 20.0)).max(0.0)
            } else {
                1.0 + d_min / h + 0.5 * (jnt_res / h)
            };
            if leg_cross {
                w += 4.0;
            }
            // Keep opposite lateral limbs apart at the chest/pelvis unless already connected distally.
            let la = lat_of(centroids[a]);
            let lb = lat_of(centroids[b]);
            if (la * lb < -0.008 * h * h) && !is_core_rigid[a] && !is_core_rigid[b] {
                w += 0.25;
            }
            edge_w[a][b] = w;
            edge_w[b][a] = w;
        }
    }

    let mut in_tree = vec![false; k];
    let mut mst_parent = vec![None::<usize>; k];
    let mut mst_children = vec![Vec::<usize>::new(); k];
    let mut mst_order = Vec::with_capacity(k);
    in_tree[c_chest] = true;
    mst_order.push(c_chest);
    for _ in 1..k {
        let mut best_u = c_chest;
        let mut best_v = None;
        let mut best_w = f32::INFINITY;
        for u in 0..k {
            if !in_tree[u] {
                continue;
            }
            for v in 0..k {
                if !in_tree[v] && !c_verts[v].is_empty() && edge_w[u][v] < best_w {
                    best_w = edge_w[u][v];
                    best_u = u;
                    best_v = Some(v);
                }
            }
        }
        let Some(v) = best_v else { break };
        in_tree[v] = true;
        mst_parent[v] = Some(best_u);
        mst_children[best_u].push(v);
        mst_order.push(v);
    }

    // Mark bifurcation parents serving both LLEG and RLEG subtrees so no leg swallows the pelvis.
    let mut sub_has_lleg: Vec<bool> = (0..k).map(|c| c_reg[c] == REG_LLEG).collect();
    let mut sub_has_rleg: Vec<bool> = (0..k).map(|c| c_reg[c] == REG_RLEG).collect();
    for &c in mst_order.iter().rev() {
        if let Some(p) = mst_parent[c] {
            sub_has_lleg[p] |= sub_has_lleg[c];
            sub_has_rleg[p] |= sub_has_rleg[c];
        }
    }

    // Propagate LLEG/RLEG upward cleanly to proximal Thigh clusters above crotch (`Soldier c11`, `Commando c18`)
    // when those clusters are non-core, non-bilateral, and strictly single-leg.
    for &c in mst_order.iter().rev() {
        if c == c_chest {
            continue;
        }
        if matches!(c_reg[c], REG_LLEG | REG_RLEG) {
            let mut cur = mst_parent[c];
            while let Some(p) = cur {
                if p == c_chest
                    || is_core_rigid[p]
                    || c_reg[p] != C_UNASSIGNED
                    || is_bilateral_hip(p)
                    || (sub_has_lleg[p] && sub_has_rleg[p])
                {
                    break;
                }
                let p_cent = centroids[p];
                let hlat = lat_of(p_cent) - hip_lat_mid;
                let same_side = if c_reg[c] == REG_LLEG {
                    hlat > -0.015 * h
                } else {
                    hlat < 0.015 * h
                };
                if same_side
                    && p_cent[2] <= z_hip_est + 0.055 * h
                    && p_cent[2] < z_shoulder - 0.12 * h
                {
                    c_reg[p] = c_reg[c];
                    cur = mst_parent[p];
                } else {
                    break;
                }
            }
        }
    }

    // Walk MST top-down from `c_chest`: assign Head, Left/Right Arm subtrees (preserving anterior
    // weapon-holding hands!), and any remaining legs/core clusters.
    for &c in &mst_order {
        if c == c_chest || c_reg[c] != C_UNASSIGNED {
            continue;
        }
        if is_bilateral_hip(c) || (sub_has_lleg[c] && sub_has_rleg[c]) {
            c_reg[c] = REG_CORE;
            continue;
        }
        let p = mst_parent[c].unwrap_or(c_chest);
        if matches!(c_reg[p], REG_LARM | REG_RARM | REG_HEAD) {
            c_reg[c] = c_reg[p];
            continue;
        }
        if matches!(c_reg[p], REG_LLEG | REG_RLEG) {
            let cent = centroids[c];
            let hlat = lat_of(cent) - hip_lat_mid;
            let same_side = if c_reg[p] == REG_LLEG {
                hlat > -0.015 * h
            } else {
                hlat < 0.015 * h
            };
            if same_side && cent[2] <= z_hip_est + 0.035 * h && cent[2] < z_shoulder - 0.12 * h {
                c_reg[c] = c_reg[p];
                continue;
            }
        }
        let cent = centroids[c];
        let lat = lat_of(cent);
        let hlat = lat - hip_lat_mid;
        let fwd = fwd_of(cent);
        if cent[2] >= z_shoulder + 0.025 * h && lat.abs() < 0.095 * h {
            c_reg[c] = REG_HEAD;
        } else if cent[2] >= z_hip_est + 0.035 * h && cent[2] <= axes.z_crown - 0.04 * h {
            // Branch leaving Core onto an Arm (`|lat| >= 0.05 H`) or an independent moving anterior Hand (`fwd > 0.06 H`).
            if lat.abs() >= 0.048 * h {
                c_reg[c] = if lat >= 0.0 { REG_LARM } else { REG_RARM };
            } else if fwd > 0.055 * h && rel_chest_err[c] > 0.040 * h {
                // Midline forward weapon hand: snap to whichever arm side has lower edge weight.
                let best_l = (0..k)
                    .filter(|&o| c_reg[o] == REG_LARM)
                    .map(|o| edge_w[c][o])
                    .fold(f32::INFINITY, f32::min);
                let best_r = (0..k)
                    .filter(|&o| c_reg[o] == REG_RARM)
                    .map(|o| edge_w[c][o])
                    .fold(f32::INFINITY, f32::min);
                c_reg[c] = if best_l < best_r {
                    REG_LARM
                } else if best_r < best_l {
                    REG_RARM
                } else if lat >= 0.0 {
                    REG_LARM
                } else {
                    REG_RARM
                };
            } else if lat.abs() < 0.048 * h && fwd <= 0.055 * h {
                c_reg[c] = REG_CORE;
            } else {
                c_reg[c] = if lat >= 0.0 { REG_LARM } else { REG_RARM };
            }
        } else if cent[2] <= z_hip_est + 0.025 * h {
            let l_nbs = c_adj[c].iter().filter(|&&nb| c_reg[nb] == REG_LLEG).count();
            let r_nbs = c_adj[c].iter().filter(|&&nb| c_reg[nb] == REG_RLEG).count();
            if l_nbs > 0 && r_nbs > 0 && hlat.abs() < 0.045 * h {
                c_reg[c] = REG_CORE;
            } else if l_nbs > r_nbs && hlat > -0.02 * h {
                c_reg[c] = REG_LLEG;
            } else if r_nbs > l_nbs && hlat < 0.02 * h {
                c_reg[c] = REG_RLEG;
            } else if hlat.abs() >= 0.04 * h {
                c_reg[c] = if hlat >= 0.0 { REG_LLEG } else { REG_RLEG };
            } else {
                c_reg[c] = REG_CORE;
            }
        } else {
            c_reg[c] = REG_CORE;
        }
    }

    // Reassign any remaining unassigned clusters cleanly.
    for slot in c_reg.iter_mut().take(k) {
        if *slot == C_UNASSIGNED {
            *slot = REG_CORE;
        }
    }

    let mut region_of = vec![REG_CORE; nw];
    for (u, &c) in raw_labels.iter().enumerate() {
        region_of[u] = c_reg[c];
        // Separated leg tube vertices below crotch cannot stay merged with Pelvis/Core.
        if region_of[u] == REG_CORE && reeb_leg_side[u] != 0 && pts[u][2] <= z_leg_cut {
            region_of[u] = if reeb_leg_side[u] > 0 {
                REG_LLEG
            } else {
                REG_RLEG
            };
        }
        // Detach opposite-hemisphere hip/crotch spill from single-leg clusters above leg cut.
        if pts[u][2] >= z_leg_cut - 0.04 * h {
            let hlat = lat_of(pts[u]) - hip_lat_mid;
            if (region_of[u] == REG_LLEG && hlat < -0.025 * h)
                || (region_of[u] == REG_RLEG && hlat > 0.025 * h)
            {
                region_of[u] = REG_CORE;
            }
        }
    }

    let mut label = vec![B_PELVIS; nw];

    // Step 3: Assign Core clusters (`Pelvis` -> `Spine` -> `Spine1` -> `Spine2`).
    let core_verts: Vec<usize> = (0..nw).filter(|&u| region_of[u] == REG_CORE).collect();
    let mut core_by_cluster: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for &u in &core_verts {
        core_by_cluster.entry(raw_labels[u]).or_default().push(u);
    }
    let mut core_clusters: Vec<(f32, Vec<usize>)> = core_by_cluster
        .into_values()
        .map(|vs| {
            let mz = mean_pts(&vs.iter().map(|&u| pts[u]).collect::<Vec<_>>())[2];
            (mz, vs)
        })
        .collect();
    core_clusters.sort_by(|a, b| a.0.total_cmp(&b.0));
    let n_core = core_clusters.len();
    if n_core >= 2 {
        let z_chest_cut = z_shoulder - 0.15 * h;
        let low_count = core_clusters
            .iter()
            .take(n_core - 1)
            .filter(|(mz, _)| *mz < z_chest_cut)
            .count()
            .max(1);
        for (idx, (_, vs)) in core_clusters.iter().enumerate() {
            let b = if idx >= low_count {
                B_SPINE2
            } else if idx == 0 {
                B_PELVIS
            } else if idx * 2 < low_count {
                B_SPINE
            } else {
                B_SPINE1
            };
            for &u in vs {
                label[u] = b;
            }
        }
        let pel_vs = &core_clusters[0].1;
        if low_count == 1 && pel_vs.len() >= 16 {
            let mut by_z = pel_vs.clone();
            by_z.sort_by(|&a, &b| pts[a][2].total_cmp(&pts[b][2]));
            let half = by_z.len() / 2;
            for &u in &by_z[half..] {
                label[u] = B_SPINE1;
            }
        }
    } else if n_core == 1 {
        let vs = &core_clusters[0].1;
        let torso_span = (z_shoulder - z_hip_est).max(0.12 * h);
        for &u in vs {
            let tt = (pts[u][2] - z_hip_est) / torso_span;
            label[u] = if tt >= 0.44 {
                B_SPINE2
            } else if tt >= 0.25 {
                B_SPINE1
            } else if tt >= 0.14 {
                B_SPINE
            } else {
                B_PELVIS
            };
        }
    }

    // Step 4: Assign Head clusters (`B_HEAD`, optional `B_NECK`).
    let mut head_clusters: Vec<usize> = (0..k).filter(|&c| c_reg[c] == REG_HEAD).collect();
    if head_clusters.is_empty() {
        for (u, &p) in pts.iter().enumerate() {
            if region_of[u] == REG_CORE
                && p[2] >= z_shoulder + 0.025 * h
                && lat_of(p).abs() < 0.095 * h
            {
                region_of[u] = REG_HEAD;
                label[u] = B_HEAD;
            }
        }
    } else {
        head_clusters.sort_by(|&a, &b| centroids[a][2].total_cmp(&centroids[b][2]));
        let top_hc = *head_clusters.last().unwrap();
        for &c in &head_clusters {
            let b = if head_clusters.len() >= 2
                && c != top_hc
                && centroids[c][2] < z_shoulder + 0.06 * h
            {
                B_NECK
            } else {
                B_HEAD
            };
            for &u in &c_verts[c] {
                label[u] = b;
            }
        }
    }

    // Step 5: Assign each Limb Region using proximal-socket geodesic arc length + compact
    // rigid-motion cluster preservation (`UpperArm->Forearm->Hand`, `Thigh->Calf->Foot`).
    let side_of_reg = |reg: u8| -> f32 {
        match reg {
            REG_LARM | REG_LLEG => 1.0,
            _ => -1.0,
        }
    };
    let mut assign_limb_uniform = |reg: u8, bones: [usize; 3], is_arm: bool, splits: [f32; 2]| {
        let ordered = limb_geodesic_order(
            welded,
            pts,
            axes,
            &region_of,
            reg,
            side_of_reg(reg),
            sh_hw,
            z_shoulder,
            z_hip_est,
            is_arm,
        );
        if ordered.is_empty() {
            return;
        }
        for &(u, t) in &ordered {
            label[u] = if t < splits[0] {
                bones[0]
            } else if t < splits[1] {
                bones[1]
            } else {
                bones[2]
            };
        }

        // Preserve exact rigid-motion cluster segments ordered along proximal->distal geodesic `t`.
        let mut by_c: BTreeMap<usize, Vec<(usize, f32)>> = BTreeMap::new();
        for &(u, t) in &ordered {
            by_c.entry(raw_labels[u]).or_default().push((u, t));
        }
        if by_c.len() >= 2 {
            let mut compact_cs: Vec<(f32, Vec<(usize, f32)>)> = Vec::new();
            for vs in by_c.into_values() {
                let t_min = vs.iter().map(|p| p.1).fold(1.0f32, f32::min);
                let t_max = vs.iter().map(|p| p.1).fold(0.0f32, f32::max);
                let t_mean = vs.iter().map(|p| p.1).sum::<f32>() / vs.len() as f32;
                if vs.len() >= 3 && t_max - t_min <= 0.52 {
                    compact_cs.push((t_mean, vs));
                }
            }
            compact_cs.sort_by(|a, b| a.0.total_cmp(&b.0));
            let nc = compact_cs.len();
            if nc >= 3 {
                for (ci, (t_mean, vs)) in compact_cs.into_iter().enumerate() {
                    let b = if ci == 0 {
                        bones[0]
                    } else if ci + 1 == nc {
                        bones[2]
                    } else if t_mean < splits[0] * 0.7 {
                        bones[0]
                    } else if t_mean > 0.85 {
                        bones[2]
                    } else {
                        bones[1]
                    };
                    for (u, _) in vs {
                        label[u] = b;
                    }
                }
            } else {
                for (t_mean, vs) in compact_cs {
                    let b = if t_mean < splits[0] {
                        bones[0]
                    } else if t_mean < splits[1] {
                        bones[1]
                    } else {
                        bones[2]
                    };
                    for (u, _) in vs {
                        label[u] = b;
                    }
                }
            }
        }

        // Guarantee non-empty contiguous support (>= 4 verts when limb has >= 12 verts) on Prox, Mid, Dist.
        let n = ordered.len();
        let min_seg = (n / 3).clamp(1, 4);
        let cnt = |b: usize, lbl: &[usize]| ordered.iter().filter(|&&(u, _)| lbl[u] == b).count();
        if cnt(bones[0], &label) < min_seg {
            for &(u, _) in ordered.iter().take(min_seg) {
                label[u] = bones[0];
            }
        }
        if cnt(bones[2], &label) < min_seg {
            for &(u, _) in ordered.iter().rev().take(min_seg) {
                label[u] = bones[2];
            }
        }
        if cnt(bones[1], &label) < min_seg && n >= 3 * min_seg {
            let mid_start = (n / 2).saturating_sub(min_seg / 2);
            for &(u, _) in &ordered[mid_start..(mid_start + min_seg).min(n)] {
                label[u] = bones[1];
            }
        }
    };

    assign_limb_uniform(REG_LARM, [B_LUARM, B_LFARM, B_LHAND], true, [0.35, 0.74]);
    assign_limb_uniform(REG_RARM, [B_RUARM, B_RFARM, B_RHAND], true, [0.35, 0.74]);
    assign_limb_uniform(REG_LLEG, [B_LTHIGH, B_LCALF, B_LFOOT], false, [0.35, 0.72]);
    assign_limb_uniform(REG_RLEG, [B_RTHIGH, B_RCALF, B_RFOOT], false, [0.35, 0.72]);

    let lm = BipedLandmarks {
        z_shoulder,
        z_hip_est,
        sh_hw,
        hip_lat_mid,
        region_of,
    };
    (label, lm)
}

/// Separate Left (`+1`) and Right (`-1`) leg tubes cleanly by connected components
/// strictly below crotch height `z_cut` (never slicing across centered/crossed feet).
fn classify_leg_tubes_reeb(
    welded: &WeldedMesh,
    pts: &[[f32; 3]],
    axes: &BipedAxes,
    z_cut: f32,
) -> Vec<i8> {
    let nw = pts.len();
    let lat_of = |p: [f32; 3]| dot3(sub3(p, axes.center), axes.lat_axis);
    let below: BTreeSet<usize> = (0..nw).filter(|&u| pts[u][2] <= z_cut).collect();
    let mut comps: Vec<Vec<usize>> = Vec::new();
    let mut vis = BTreeSet::new();
    for &s in &below {
        if !vis.insert(s) {
            continue;
        }
        let mut comp = Vec::new();
        let mut q = VecDeque::new();
        comp.push(s);
        q.push_back(s);
        while let Some(u) = q.pop_front() {
            for &(nb, _) in &welded.adj[u] {
                if below.contains(&nb) && vis.insert(nb) {
                    comp.push(nb);
                    q.push_back(nb);
                }
            }
        }
        if comp.len() >= 8 {
            comps.push(comp);
        }
    }
    let mut out = vec![0i8; nw];
    if comps.len() >= 2 {
        comps.sort_by_key(|c| std::cmp::Reverse(c.len()));
        let mean_lat =
            |vs: &[usize]| vs.iter().map(|&u| lat_of(pts[u])).sum::<f32>() / vs.len() as f32;
        let la = mean_lat(&comps[0]);
        let lb = mean_lat(&comps[1]);
        if (la - lb).abs() >= 0.05 * axes.h_scale {
            let mid = 0.5 * (la + lb);
            for comp in &comps {
                let ml = mean_lat(comp) - mid;
                let side = if ml > 0.015 * axes.h_scale {
                    1
                } else if ml < -0.015 * axes.h_scale {
                    -1
                } else {
                    0
                };
                if side != 0 {
                    for &u in comp {
                        out[u] = side;
                    }
                }
            }
        }
    }
    out
}

/// Compute normalized geodesic distance `t in [0, 1]` from proximal shoulder/hip
/// attachment across one limb region, snapping detached pads to nearest main vertex.
#[allow(clippy::too_many_arguments)]
fn limb_geodesic_order(
    welded: &WeldedMesh,
    pts: &[[f32; 3]],
    axes: &BipedAxes,
    region_of: &[u8],
    reg: u8,
    side: f32,
    sh_hw: f32,
    z_shoulder: f32,
    z_hip_est: f32,
    is_arm: bool,
) -> Vec<(usize, f32)> {
    let verts: Vec<usize> = (0..pts.len()).filter(|&u| region_of[u] == reg).collect();
    if verts.is_empty() {
        return Vec::new();
    }
    let vert_set: BTreeSet<usize> = verts.iter().copied().collect();
    let main_set = largest_subgraph_component(welded, &vert_set);

    // Anchor proximal root near the true shoulder/hip joint socket (with mesh-core seam bonus)
    // so raised arms (e.g. `Taunt1`) never invert `UpperArm <-> Hand`.
    let anchor = if is_arm {
        [
            axes.center[0] + side * sh_hw * axes.lat_axis[0],
            axes.center[1] + side * sh_hw * axes.lat_axis[1],
            z_shoulder,
        ]
    } else {
        [
            axes.center[0] + side * 0.06 * axes.h_scale * axes.lat_axis[0],
            axes.center[1] + side * 0.06 * axes.h_scale * axes.lat_axis[1],
            z_hip_est,
        ]
    };

    let root_v = *main_set
        .iter()
        .min_by(|&&a, &&b| {
            let score = |u: usize| -> f32 {
                let adj_core = welded.adj[u]
                    .iter()
                    .any(|&(nb, _)| region_of[nb] == REG_CORE);
                let seam_pen = if adj_core { 0.0 } else { 0.10 * axes.h_scale };
                dist3(pts[u], anchor) + seam_pen
            };
            score(a).total_cmp(&score(b))
        })
        .unwrap();

    let d_geo = subgraph_dijkstra(welded, &main_set, root_v);
    let mut max_d = d_geo
        .iter()
        .filter_map(|(_, &d)| d.is_finite().then_some(d))
        .fold(0.0f32, f32::max);
    if max_d < 1e-4 {
        max_d = main_set
            .iter()
            .map(|&u| dist3(pts[u], pts[root_v]))
            .fold(1e-4, f32::max);
    }

    let mut t_map: BTreeMap<usize, f32> = BTreeMap::new();
    for &u in &main_set {
        let d = d_geo
            .get(&u)
            .copied()
            .filter(|x| x.is_finite())
            .unwrap_or_else(|| dist3(pts[u], pts[root_v]));
        t_map.insert(u, (d / max_d).clamp(0.0, 1.0));
    }
    if main_set.len() < verts.len() {
        for &u in &verts {
            if main_set.contains(&u) {
                continue;
            }
            let t = main_set
                .iter()
                .min_by(|&&a, &&b| dist3(pts[u], pts[a]).total_cmp(&dist3(pts[u], pts[b])))
                .and_then(|&n| t_map.get(&n).copied())
                .unwrap_or(0.0);
            t_map.insert(u, t);
        }
    }

    let mut ordered: Vec<(usize, f32)> = verts.into_iter().map(|u| (u, t_map[&u])).collect();
    ordered.sort_by(|a, b| a.1.total_cmp(&b.1));
    ordered
}

/// Refine rigid limb & torso clusters across sampled frames via iterative Horn
/// Procrustes + Potts connectivity-smoothed trajectory reassignment. Keeps strict
/// cross-limb separation (`LARM`, `RARM`, `LLEG`, `RLEG`), while allowing boundary
/// adjustments across `Pelvis <-> L/R Thigh`, `Spine2 <-> UpperArm`, and `Head <-> Spine2`.
fn refine_biped_clusters(
    welded: &WeldedMesh,
    pts: &[[f32; 3]],
    axes: &BipedAxes,
    lm: &mut BipedLandmarks,
    label: &mut Vec<usize>,
) {
    let nw = pts.len();
    let f_count = welded.frame_count();
    let h = axes.h_scale;
    let sample_step = (f_count / 120).max(1);
    let sample_frames: Vec<usize> = (0..f_count).step_by(sample_step).collect();
    let skull_locked: Vec<bool> = (0..nw)
        .map(|u| lm.region_of[u] == REG_HEAD && pts[u][2] >= axes.z_crown - 0.08 * h)
        .collect();
    let potts_s2 = (0.014 * h).powi(2);

    let lat_of = |p: [f32; 3]| dot3(sub3(p, axes.center), axes.lat_axis);

    let mut cluster_fits: BTreeMap<usize, Vec<Transform3>> = BTreeMap::new();
    for iter in 0..10 {
        cluster_fits.clear();
        let core_all: Vec<usize> = (0..nw).filter(|&u| lm.region_of[u] == REG_CORE).collect();

        for &b in &DRIVING_BONES {
            let mut idx: Vec<usize> = (0..nw).filter(|&u| label[u] == b).collect();
            if b == B_PELVIS && idx.len() < 6 {
                let ps: Vec<usize> = (0..nw)
                    .filter(|&u| label[u] == B_PELVIS || label[u] == B_SPINE)
                    .collect();
                if ps.len() >= 6 {
                    idx = ps;
                } else if core_all.len() >= 6 {
                    idx = core_all.clone();
                }
            }
            if idx.len() < 4 {
                continue;
            }
            let src_p: Vec<[f32; 3]> = idx.iter().map(|&u| pts[u]).collect();
            let w_p = vec![1.0f32; src_p.len()];
            let xfs: Vec<Transform3> = sample_frames
                .iter()
                .map(|&f| {
                    let dst_p: Vec<[f32; 3]> = idx.iter().map(|&u| welded.frames[f][u]).collect();
                    fit_rigid_horn_opt(&src_p, &dst_p, &w_p).unwrap_or((MAT3_IDENTITY, [0.0; 3]))
                })
                .collect();
            cluster_fits.insert(b, xfs);
        }

        if iter == 9 {
            break;
        }

        let mut errs_by_bone: BTreeMap<usize, Vec<f32>> = BTreeMap::new();
        for (&b, xfs) in &cluster_fits {
            let mut ev = vec![f32::INFINITY; nw];
            for (u, p0) in pts.iter().enumerate() {
                if !biped_bone_allowed_for_vert(
                    b,
                    u,
                    pts[u],
                    lat_of(pts[u]),
                    lm.region_of[u],
                    lm,
                    h,
                ) {
                    continue;
                }
                let mut sse = 0.0f64;
                for (si, &f) in sample_frames.iter().enumerate() {
                    let pred = add3(mat3_mul_vec(&xfs[si].0, *p0), xfs[si].1);
                    let d = dist3(pred, welded.frames[f][u]) as f64;
                    sse += d * d;
                }
                ev[u] = (sse / sample_frames.len().max(1) as f64).sqrt() as f32;
            }
            errs_by_bone.insert(b, ev);
        }

        let mut next_label = label.clone();
        for u in 0..nw {
            if skull_locked[u] {
                next_label[u] = B_HEAD;
                continue;
            }
            let deg = welded.adj[u].len().max(1) as f32;
            let mut best_b = label[u];
            let mut best_cost = f32::INFINITY;
            for &b in &DRIVING_BONES {
                let Some(ev) = errs_by_bone.get(&b) else {
                    continue;
                };
                if !ev[u].is_finite() {
                    continue;
                }
                let diff_frac = if welded.adj[u].is_empty() {
                    0.0
                } else {
                    let same = welded.adj[u]
                        .iter()
                        .filter(|&&(nb, _)| label[nb] == b)
                        .count() as f32;
                    1.0 - same / deg
                };
                let cost = ev[u] * ev[u] + potts_s2 * diff_frac;
                if cost < best_cost {
                    best_cost = cost;
                    best_b = b;
                }
            }
            next_label[u] = best_b;
        }

        // Preserve minimum cluster support (>= 4 verts, or all if limb ended up with 3).
        for &b in &DRIVING_BONES {
            let prev_cnt = label.iter().filter(|&&l| l == b).count();
            let req = prev_cnt.min(4);
            let new_cnt = next_label.iter().filter(|&&l| l == b).count();
            if req >= 3 && new_cnt < req {
                if let Some(ev) = errs_by_bone.get(&b) {
                    let mut keep: Vec<usize> = (0..nw).filter(|&u| label[u] == b).collect();
                    keep.sort_by(|&a, &c| ev[a].total_cmp(&ev[c]));
                    for &u in keep.iter().take(req) {
                        next_label[u] = b;
                    }
                }
            }
        }

        // Update macro `region_of` cleanly so `Pelvis <-> Thigh` or `Head <-> Spine2` moves stick.
        for (u, &nl) in next_label.iter().enumerate().take(nw) {
            lm.region_of[u] = macro_region_of_bone(nl);
        }

        if next_label == *label {
            break;
        }
        *label = next_label;
    }

    // Smooth isolated single-vertex cluster speckles inside each macro region without emptying any bone.
    let mut b_counts = [0usize; 32];
    for &b in label.iter() {
        if b < b_counts.len() {
            b_counts[b] += 1;
        }
    }
    let mut cleaned = label.clone();
    for u in 0..nw {
        if welded.adj[u].is_empty() {
            continue;
        }
        let bu = label[u];
        if bu < b_counts.len() && b_counts[bu] <= 4 {
            continue;
        }
        let reg = lm.region_of[u];
        let same = welded.adj[u]
            .iter()
            .filter(|&&(nb, _)| label[nb] == bu)
            .count();
        if same == 0 {
            if let Some(&(nb, _)) = welded.adj[u]
                .iter()
                .find(|&&(nb, _)| lm.region_of[nb] == reg && label[nb] != bu)
            {
                let b_nb = label[nb];
                if bu < b_counts.len() {
                    b_counts[bu] -= 1;
                }
                if b_nb < b_counts.len() {
                    b_counts[b_nb] += 1;
                }
                cleaned[u] = b_nb;
            }
        }
    }
    *label = cleaned;
}

fn biped_bone_allowed_for_vert(
    b: usize,
    _u: usize,
    p: [f32; 3],
    lat: f32,
    reg: u8,
    lm: &BipedLandmarks,
    h: f32,
) -> bool {
    let b_reg = macro_region_of_bone(b);
    if b_reg == reg {
        return true;
    }
    match reg {
        REG_CORE => {
            let hlat = lat - lm.hip_lat_mid;
            (b == B_LTHIGH && hlat > 0.012 * h && p[2] <= lm.z_hip_est + 0.035 * h)
                || (b == B_RTHIGH && hlat < -0.012 * h && p[2] <= lm.z_hip_est + 0.035 * h)
                || (b == B_HEAD && p[2] >= lm.z_shoulder + 0.01 * h && lat.abs() < 0.095 * h)
                || (b == B_LUARM
                    && lat > 0.075 * h
                    && p[2] >= lm.z_hip_est + 0.02 * h
                    && p[2] <= lm.z_shoulder + 0.04 * h)
                || (b == B_RUARM
                    && lat < -0.075 * h
                    && p[2] >= lm.z_hip_est + 0.02 * h
                    && p[2] <= lm.z_shoulder + 0.04 * h)
                || (b == B_LFARM
                    && lat > 0.085 * h
                    && p[2] >= lm.z_hip_est - 0.04 * h
                    && p[2] <= lm.z_shoulder)
                || (b == B_RFARM
                    && lat < -0.085 * h
                    && p[2] >= lm.z_hip_est - 0.04 * h
                    && p[2] <= lm.z_shoulder)
                || (b == B_LHAND
                    && lat > 0.095 * h
                    && p[2] >= lm.z_hip_est - 0.14 * h
                    && p[2] <= lm.z_shoulder)
                || (b == B_RHAND
                    && lat < -0.095 * h
                    && p[2] >= lm.z_hip_est - 0.14 * h
                    && p[2] <= lm.z_shoulder)
        }
        REG_LLEG | REG_RLEG => b == B_PELVIS && p[2] >= lm.z_hip_est - 0.065 * h,
        REG_LARM | REG_RARM => {
            b == B_SPINE2 && lat.abs() <= 1.05 * lm.sh_hw && p[2] >= lm.z_shoulder - 0.08 * h
        }
        REG_HEAD => matches!(b, B_SPINE2 | B_NECK | B_HEAD) && p[2] <= lm.z_shoulder + 0.06 * h,
        _ => false,
    }
}

fn fit_cluster_full_frames(
    welded: &WeldedMesh,
    pts: &[[f32; 3]],
    label: &[usize],
    region_of: &[u8],
) -> (BTreeMap<usize, Vec<Transform3>>, BTreeMap<usize, Vec<f32>>) {
    let nw = pts.len();
    let f_count = welded.frame_count();
    let mut full_fits = BTreeMap::new();
    let mut full_fit_rms = BTreeMap::new();

    for &b in &DRIVING_BONES {
        let idx: Vec<usize> = if b == B_PELVIS {
            let mut ps: Vec<usize> = (0..nw)
                .filter(|&u| label[u] == B_PELVIS || label[u] == B_SPINE)
                .collect();
            if ps.len() < 6 {
                ps = (0..nw).filter(|&u| region_of[u] == REG_CORE).collect();
            }
            ps
        } else {
            (0..nw).filter(|&u| label[u] == b).collect()
        };
        if idx.len() < 4 {
            continue;
        }
        let src_p: Vec<[f32; 3]> = idx.iter().map(|&u| pts[u]).collect();
        let w_p = vec![1.0f32; src_p.len()];
        let mut xfs = Vec::with_capacity(f_count);
        let mut rms = Vec::with_capacity(f_count);
        for frame in &welded.frames {
            let dst_p: Vec<[f32; 3]> = idx.iter().map(|&u| frame[u]).collect();
            let xf = fit_rigid_horn_opt(&src_p, &dst_p, &w_p).unwrap_or((MAT3_IDENTITY, [0.0; 3]));
            let mut sse = 0.0f32;
            for (&p0, &p1) in src_p.iter().zip(&dst_p) {
                let pred = add3(mat3_mul_vec(&xf.0, p0), xf.1);
                let d = dist3(pred, p1);
                sse += d * d;
            }
            rms.push((sse / src_p.len() as f32).sqrt());
            xfs.push(xf);
        }
        full_fits.insert(b, xfs);
        full_fit_rms.insert(b, rms);
    }
    (full_fits, full_fit_rms)
}

fn solve_biped_joint_centers(
    welded: &WeldedMesh,
    pts: &[[f32; 3]],
    axes: &BipedAxes,
    lm: &BipedLandmarks,
    label: &[usize],
    full_fits: &BTreeMap<usize, Vec<Transform3>>,
    full_fit_rms: &BTreeMap<usize, Vec<f32>>,
) -> Vec<[f32; 3]> {
    let nw = pts.len();
    let f_count = welded.frame_count();
    let h = axes.h_scale;
    let lat_of = |p: [f32; 3]| dot3(sub3(p, axes.center), axes.lat_axis);
    let fwd_of = |p: [f32; 3]| dot3(sub3(p, axes.center), axes.fwd_axis);

    let pt_at = |lat: f32, fwd: f32, z: f32| -> [f32; 3] {
        [
            axes.center[0] + lat * axes.lat_axis[0] + fwd * axes.fwd_axis[0],
            axes.center[1] + lat * axes.lat_axis[1] + fwd * axes.fwd_axis[1],
            z,
        ]
    };

    // Baseline anatomical priors around `z_hip_est` and `z_shoulder`.
    let mut j_pos = vec![[0.0f32; 3]; BIPED_BONE_DEFS.len()];
    j_pos[B_PELVIS] = pt_at(0.0, 0.0, lm.z_hip_est);
    j_pos[B_ROOT] = j_pos[B_PELVIS];
    j_pos[B_NECK] = pt_at(
        0.0,
        0.0,
        (lm.z_shoulder + 0.022 * h).min(axes.z_crown - 0.08 * h),
    );
    j_pos[B_HEAD] = pt_at(
        0.0,
        0.0,
        (lm.z_shoulder + 0.055 * h).min(axes.z_crown - 0.06 * h),
    );
    j_pos[B_SPINE] = lerp3(j_pos[B_PELVIS], j_pos[B_NECK], 0.23);
    j_pos[B_SPINE1] = lerp3(j_pos[B_PELVIS], j_pos[B_NECK], 0.285);
    j_pos[B_SPINE2] = lerp3(j_pos[B_PELVIS], j_pos[B_NECK], 0.638);

    j_pos[B_LCLAV] = pt_at(0.025 * h, 0.0, j_pos[B_NECK][2]);
    j_pos[B_LUARM] = pt_at(lm.sh_hw, 0.0, lm.z_shoulder);
    j_pos[B_LFARM] = pt_at(lm.sh_hw * 1.35, 0.01 * h, lm.z_shoulder - 0.13 * h);
    j_pos[B_LHAND] = pt_at(lm.sh_hw * 1.7, 0.0, lm.z_shoulder - 0.26 * h);
    j_pos[B_LFING] = pt_at(lm.sh_hw * 1.8, 0.0, lm.z_shoulder - 0.31 * h);

    j_pos[B_RCLAV] = pt_at(-0.025 * h, 0.0, j_pos[B_NECK][2]);
    j_pos[B_RUARM] = pt_at(-lm.sh_hw, 0.0, lm.z_shoulder);
    j_pos[B_RFARM] = pt_at(-lm.sh_hw * 1.35, 0.01 * h, lm.z_shoulder - 0.13 * h);
    j_pos[B_RHAND] = pt_at(-lm.sh_hw * 1.7, 0.0, lm.z_shoulder - 0.26 * h);
    j_pos[B_RFING] = pt_at(-lm.sh_hw * 1.8, 0.0, lm.z_shoulder - 0.31 * h);

    let z_knee_est = lm.z_hip_est - 0.23 * h;
    let z_ankle_est = lm.z_hip_est - 0.44 * h;
    j_pos[B_LTHIGH] = pt_at(0.062 * h, 0.0, lm.z_hip_est);
    j_pos[B_LCALF] = pt_at(0.105 * h, 0.0, z_knee_est);
    j_pos[B_LFOOT] = pt_at(0.14 * h, -0.03 * h, z_ankle_est);
    j_pos[B_LTOE] = pt_at(0.14 * h, 0.05 * h, axes.z0 + 0.008 * h);

    j_pos[B_RTHIGH] = pt_at(-0.062 * h, 0.0, lm.z_hip_est);
    j_pos[B_RCALF] = pt_at(-0.105 * h, 0.0, z_knee_est);
    j_pos[B_RFOOT] = pt_at(-0.14 * h, -0.03 * h, z_ankle_est);
    j_pos[B_RTOE] = pt_at(-0.14 * h, 0.05 * h, axes.z0 + 0.008 * h);

    // Refine limb joint priors directly from refined cluster boundary rings.
    for (p, c) in [
        (B_LUARM, B_LFARM),
        (B_LFARM, B_LHAND),
        (B_RUARM, B_RFARM),
        (B_RFARM, B_RHAND),
        (B_LTHIGH, B_LCALF),
        (B_LCALF, B_LFOOT),
        (B_RTHIGH, B_RCALF),
        (B_RCALF, B_RFOOT),
    ] {
        if let Some(bc) = boundary_center(welded, pts, label, p, c) {
            j_pos[c] = bc;
        }
    }

    for (uarm, side) in [(B_LUARM, 1.0f32), (B_RUARM, -1.0f32)] {
        let mut arm_pts: Vec<[f32; 3]> = (0..nw)
            .filter(|&u| label[u] == uarm)
            .map(|u| pts[u])
            .collect();
        arm_pts.sort_by(|a, b| lat_of(*a).abs().total_cmp(&lat_of(*b).abs()));
        let med_c = (!arm_pts.is_empty()).then(|| {
            let take = ((arm_pts.len() as f32 * 0.40).ceil() as usize).clamp(1, arm_pts.len());
            mean_pts(&arm_pts[..take])
        });
        let bc = boundary_center(welded, pts, label, B_SPINE2, uarm);
        let sh_z = |z: f32| z.clamp(lm.z_shoulder - 0.045 * h, lm.z_shoulder + 0.045 * h);
        match (bc, med_c) {
            (Some(b), Some(t)) => {
                let c = lerp3(b, t, 0.45);
                j_pos[uarm] = [c[0], c[1], sh_z(c[2])];
            }
            (None, Some(t)) => {
                let lat = (lat_of(t) * side * 0.85).clamp(0.075 * h, 0.14 * h);
                j_pos[uarm] = pt_at(side * lat, fwd_of(t), sh_z(t[2]));
            }
            (Some(b), None) => j_pos[uarm] = [b[0], b[1], sh_z(b[2])],
            (None, None) => {}
        }
    }
    for thigh in [B_LTHIGH, B_RTHIGH] {
        let top_c = top_fraction_centroid(pts, label, thigh, 0.40);
        let bc = boundary_center(welded, pts, label, B_PELVIS, thigh);
        let top_z = (0..nw)
            .filter(|&u| label[u] == thigh)
            .map(|u| pts[u][2])
            .fold(f32::NEG_INFINITY, f32::max);
        let side_hip_z = |z: f32| z.clamp(lm.z_hip_est - 0.045 * h, lm.z_hip_est + 0.055 * h);
        match (bc, top_c) {
            (Some(b), Some(t)) => {
                let c = lerp3(b, t, 0.55);
                j_pos[thigh] = [c[0], c[1], side_hip_z(b[2].max(t[2]))];
            }
            (None, Some(t)) if top_z.is_finite() => {
                j_pos[thigh] = [t[0], t[1], side_hip_z(top_z - 0.025 * h)];
            }
            (Some(b), None) => j_pos[thigh] = [b[0], b[1], side_hip_z(b[2])],
            _ => {}
        }
    }

    // Refine head pivot prior strictly from `NECK <-> HEAD` (or lower skull ring, NEVER Spine2!).
    if let Some(hc) = boundary_center(welded, pts, label, B_NECK, B_HEAD) {
        j_pos[B_HEAD] = [
            hc[0],
            hc[1],
            (hc[2] + 0.02 * h).min(axes.z_crown - 0.06 * h),
        ];
    } else {
        let mut hzs: Vec<[f32; 3]> = (0..nw)
            .filter(|&u| label[u] == B_HEAD)
            .map(|u| pts[u])
            .collect();
        if hzs.len() >= 6 {
            hzs.sort_by(|a, b| a[2].total_cmp(&b[2]));
            let base = mean_pts(&hzs[..hzs.len() / 4]);
            j_pos[B_HEAD] = [
                base[0],
                base[1],
                (base[2] + 0.015 * h).min(axes.z_crown - 0.06 * h),
            ];
        }
    }

    // Split ball sockets (`Hip`, `Shoulder`, `Head`) vs 1-DOF hinges (`Knee`, `Ankle`, `Elbow`, `Wrist`):
    // - Ball sockets use mild regularization (`0.015`) and wider drift (`0.07 H`) so hip/shoulder pivots
    //   recover even when surface armor/pouches bias cluster centroids.
    // - Hinges use strong nullspace regularization (`0.065`) to lock lateral ring centering.
    let solve_ball = |p: usize, c: usize, prior: [f32; 3], max_drift: f32| -> [f32; 3] {
        solve_pair_joint_inner(
            full_fits,
            full_fit_rms,
            f_count,
            h,
            p,
            c,
            prior,
            max_drift,
            0.015,
        )
    };
    let solve_hinge = |p: usize, c: usize, prior: [f32; 3], max_drift: f32| -> [f32; 3] {
        solve_pair_joint_inner(
            full_fits,
            full_fit_rms,
            f_count,
            h,
            p,
            c,
            prior,
            max_drift,
            0.065,
        )
    };

    let priors = j_pos.clone();
    j_pos[B_LTHIGH] = solve_ball(B_PELVIS, B_LTHIGH, priors[B_LTHIGH], 0.065 * h);
    j_pos[B_RTHIGH] = solve_ball(B_PELVIS, B_RTHIGH, priors[B_RTHIGH], 0.065 * h);
    j_pos[B_LCALF] = solve_hinge(B_LTHIGH, B_LCALF, priors[B_LCALF], 0.045 * h);
    j_pos[B_RCALF] = solve_hinge(B_RTHIGH, B_RCALF, priors[B_RCALF], 0.045 * h);
    j_pos[B_LFOOT] = solve_hinge(B_LCALF, B_LFOOT, priors[B_LFOOT], 0.045 * h);
    j_pos[B_RFOOT] = solve_hinge(B_RCALF, B_RFOOT, priors[B_RFOOT], 0.045 * h);

    let arm_parent = if full_fits.contains_key(&B_SPINE2) {
        B_SPINE2
    } else {
        B_PELVIS
    };
    j_pos[B_LUARM] = solve_ball(arm_parent, B_LUARM, priors[B_LUARM], 0.055 * h);
    j_pos[B_RUARM] = solve_ball(arm_parent, B_RUARM, priors[B_RUARM], 0.055 * h);
    j_pos[B_LFARM] = solve_hinge(B_LUARM, B_LFARM, priors[B_LFARM], 0.045 * h);
    j_pos[B_RFARM] = solve_hinge(B_RUARM, B_RFARM, priors[B_RFARM], 0.045 * h);
    j_pos[B_LHAND] = solve_hinge(B_LFARM, B_LHAND, priors[B_LHAND], 0.040 * h);
    j_pos[B_RHAND] = solve_hinge(B_RFARM, B_RHAND, priors[B_RHAND], 0.040 * h);
    j_pos[B_HEAD] = solve_ball(arm_parent, B_HEAD, priors[B_HEAD], 0.050 * h);

    // Clamp hip lateral spread so L/R Thigh sockets cannot collapse inward toward Y=0.
    let raw_mid_hip_lat = 0.5 * (lat_of(j_pos[B_LTHIGH]) + lat_of(j_pos[B_RTHIGH]));
    let mid_hip_lat = 0.35 * raw_mid_hip_lat + 0.65 * lm.hip_lat_mid;
    for (th, side) in [(B_LTHIGH, 1.0f32), (B_RTHIGH, -1.0f32)] {
        let cur_l = (lat_of(j_pos[th]) - mid_hip_lat) * side;
        let clamped_l = cur_l.clamp(0.042 * h, 0.085 * h);
        if (clamped_l - cur_l).abs() > 1e-3 {
            let dl = (clamped_l - cur_l) * side;
            j_pos[th][0] += dl * axes.lat_axis[0];
            j_pos[th][1] += dl * axes.lat_axis[1];
        }
    }

    // Keep distal limb joints anatomically ordered below proximal joints when limbs hang down.
    for (ua, fa, ha) in [(B_LUARM, B_LFARM, B_LHAND), (B_RUARM, B_RFARM, B_RHAND)] {
        if priors[fa][2] < priors[ua][2] - 0.02 * h && j_pos[fa][2] > j_pos[ua][2] - 0.02 * h {
            j_pos[fa] = priors[fa];
        }
        if priors[ha][2] < priors[fa][2] - 0.02 * h && j_pos[ha][2] > j_pos[fa][2] - 0.02 * h {
            j_pos[ha] = priors[ha];
        }
    }

    // Enforce upright leg joint height bounds and parent->child descent (`Thigh -> Calf -> Foot`).
    let clamp_z = |v: f32, lo: f32, hi: f32| v.clamp(lo, hi.max(lo));
    for (th, cf, ft) in [(B_LTHIGH, B_LCALF, B_LFOOT), (B_RTHIGH, B_RCALF, B_RFOOT)] {
        j_pos[th][2] = clamp_z(
            j_pos[th][2],
            lm.z_hip_est - 0.045 * h,
            lm.z_hip_est + 0.055 * h,
        );
        j_pos[cf][2] = clamp_z(
            j_pos[cf][2],
            axes.z0 + 0.12 * h,
            (j_pos[th][2] - 0.10 * h).min(lm.z_hip_est - 0.12 * h),
        );
        j_pos[ft][2] = clamp_z(
            j_pos[ft][2],
            axes.z0 + 0.015 * h,
            (j_pos[cf][2] - 0.09 * h).min(lm.z_hip_est - 0.28 * h),
        );
    }

    // Symmetrize L/R limb pairs around local midline (Pelvis center for legs, Shoulder/Head center for arms).
    let mut pel_center = lerp3(j_pos[B_LTHIGH], j_pos[B_RTHIGH], 0.5);
    pel_center[2] = pel_center[2].clamp(lm.z_hip_est - 0.040 * h, lm.z_hip_est + 0.055 * h);
    j_pos[B_PELVIS] = pel_center;
    j_pos[B_ROOT] = pel_center;

    let arm_z_avg = (0.5 * (j_pos[B_LUARM][2] + j_pos[B_RUARM][2]))
        .clamp(lm.z_shoulder - 0.04 * h, lm.z_shoulder + 0.04 * h);
    let min_hz = arm_z_avg + 0.015 * h;
    let max_hz = (axes.z_crown - 0.055 * h).max(min_hz);
    let head_z = j_pos[B_HEAD][2].clamp(min_hz, max_hz);
    j_pos[B_HEAD][2] = head_z;
    let min_nz = arm_z_avg + 0.002 * h;
    let max_nz = (head_z - 0.015 * h).max(min_nz);
    let neck_z = (arm_z_avg + 0.008 * h).clamp(min_nz, max_nz);
    j_pos[B_NECK] = [
        j_pos[B_HEAD][0] - 0.006 * h * axes.fwd_axis[0],
        j_pos[B_HEAD][1] - 0.006 * h * axes.fwd_axis[1],
        neck_z,
    ];

    let pel_p = j_pos[B_PELVIS];
    let nck_p = j_pos[B_NECK];
    j_pos[B_SPINE] = lerp3(pel_p, nck_p, 0.23);
    j_pos[B_SPINE1] = lerp3(pel_p, nck_p, 0.285);
    let sp2_prior = if let Some(sp2_c) = cluster_centroid(pts, label, B_SPINE2) {
        let line_sp2 = lerp3(pel_p, nck_p, 0.638);
        [
            0.55 * line_sp2[0] + 0.45 * sp2_c[0],
            0.55 * line_sp2[1] + 0.45 * sp2_c[1],
            line_sp2[2],
        ]
    } else {
        lerp3(pel_p, nck_p, 0.638)
    };
    j_pos[B_SPINE2] = solve_ball(B_PELVIS, B_SPINE2, sp2_prior, 0.045 * h);
    j_pos[B_SPINE2][2] = lerp3(pel_p, nck_p, 0.638)[2];

    let arm_mid = lerp3(j_pos[B_LUARM], j_pos[B_RUARM], 0.5);
    let sym_around =
        |mid: [f32; 3], l_idx: usize, r_idx: usize, socket: bool, jp: &mut [[f32; 3]]| {
            let mid_lat = lat_of(mid);
            let dl_l = (lat_of(jp[l_idx]) - mid_lat).abs();
            let dl_r = (lat_of(jp[r_idx]) - mid_lat).abs();
            let dz = (jp[l_idx][2] - jp[r_idx][2]).abs();
            let fl = fwd_of(jp[l_idx]);
            let fr = fwd_of(jp[r_idx]);
            let near_sym_pose =
                dz < 0.04 * h && (dl_l - dl_r).abs() < 0.04 * h && (fl - fr).abs() < 0.05 * h;
            if !socket && !near_sym_pose {
                return;
            }
            let dl = if socket || (dl_l - dl_r).abs() < 0.04 * h {
                0.5 * (dl_l + dl_r)
            } else {
                return;
            };
            let (zl, zr) = if dz < 0.05 * h || (socket && l_idx == B_LTHIGH && dz < 0.16 * h) {
                let zm = 0.5 * (jp[l_idx][2] + jp[r_idx][2]);
                (zm, zm)
            } else {
                (jp[l_idx][2], jp[r_idx][2])
            };
            let (fl_new, fr_new) = if socket || (fl - fr).abs() < 0.05 * h {
                let fm = 0.5 * (fl + fr);
                (fm, fm)
            } else {
                (fl, fr)
            };
            jp[l_idx] = [
                axes.center[0] + (mid_lat + dl) * axes.lat_axis[0] + fl_new * axes.fwd_axis[0],
                axes.center[1] + (mid_lat + dl) * axes.lat_axis[1] + fl_new * axes.fwd_axis[1],
                zl,
            ];
            jp[r_idx] = [
                axes.center[0] + (mid_lat - dl) * axes.lat_axis[0] + fr_new * axes.fwd_axis[0],
                axes.center[1] + (mid_lat - dl) * axes.lat_axis[1] + fr_new * axes.fwd_axis[1],
                zr,
            ];
        };
    sym_around(arm_mid, B_LUARM, B_RUARM, true, &mut j_pos);
    sym_around(pel_center, B_LTHIGH, B_RTHIGH, true, &mut j_pos);
    sym_around(arm_mid, B_LFARM, B_RFARM, false, &mut j_pos);
    sym_around(arm_mid, B_LHAND, B_RHAND, false, &mut j_pos);
    sym_around(pel_center, B_LCALF, B_RCALF, false, &mut j_pos);
    sym_around(pel_center, B_LFOOT, B_RFOOT, false, &mut j_pos);

    for (clav, ua) in [(B_LCLAV, B_LUARM), (B_RCLAV, B_RUARM)] {
        j_pos[clav] = [
            nck_p[0] + 0.24 * (j_pos[ua][0] - nck_p[0]),
            nck_p[1] + 0.24 * (j_pos[ua][1] - nck_p[1]),
            nck_p[2],
        ];
    }
    for (fa, ha, fi) in [(B_LFARM, B_LHAND, B_LFING), (B_RFARM, B_RHAND, B_RFING)] {
        let dir = norm3_or(sub3(j_pos[ha], j_pos[fa]), [0.0, 0.0, -1.0]);
        j_pos[fi] = add3(j_pos[ha], scale3(dir, 0.06 * h));
    }
    for (ft, toe) in [(B_LFOOT, B_LTOE), (B_RFOOT, B_RTOE)] {
        j_pos[toe] = [
            j_pos[ft][0] + 0.08 * h * axes.fwd_axis[0],
            j_pos[ft][1] + 0.08 * h * axes.fwd_axis[1],
            (j_pos[ft][2] - 0.07 * h).max(axes.z0 + 0.005 * h),
        ];
    }
    j_pos
}

#[allow(clippy::too_many_arguments)]
fn solve_pair_joint_inner(
    full_fits: &BTreeMap<usize, Vec<Transform3>>,
    full_fit_rms: &BTreeMap<usize, Vec<f32>>,
    f_count: usize,
    h: f32,
    p: usize,
    c: usize,
    prior: [f32; 3],
    max_drift: f32,
    reg_frac: f64,
) -> [f32; 3] {
    let (Some(xp), Some(xc)) = (full_fits.get(&p), full_fits.get(&c)) else {
        return prior;
    };
    let (Some(rp_rms), Some(rc_rms)) = (full_fit_rms.get(&p), full_fit_rms.get(&c)) else {
        return prior;
    };
    let rms_cut = 0.045 * h;
    let mut filt_p = Vec::new();
    let mut filt_c = Vec::new();
    let mut max_rel_cos = 0.0f32;
    for f in 0..f_count {
        if rp_rms[f] > rms_cut || rc_rms[f] > rms_cut {
            continue;
        }
        let rel = mat3_mul(&mat3_transpose(&xp[f].0), &xc[f].0);
        let tr = ((rel[0][0] + rel[1][1] + rel[2][2]) - 1.0) * 0.5;
        max_rel_cos = max_rel_cos.max(1.0 - tr.clamp(-1.0, 1.0));
        filt_p.push(xp[f]);
        filt_c.push(xc[f]);
    }
    if filt_p.len() < 4 || max_rel_cos < 0.030 {
        return prior;
    }
    let solved = solve_joint_regularized(&filt_p, &filt_c, prior, reg_frac);
    let d = dist3(solved, prior);
    if !d.is_finite() {
        return prior;
    }
    let cand = if d > max_drift {
        let delta = sub3(solved, prior);
        let s = max_drift / d;
        add3(prior, [delta[0] * s, delta[1] * s, delta[2] * s])
    } else {
        solved
    };
    let sse = |pt: [f32; 3]| -> f64 {
        filt_p
            .iter()
            .zip(&filt_c)
            .map(|(a, b)| {
                let pa = add3(mat3_mul_vec(&a.0, pt), a.1);
                let pb = add3(mat3_mul_vec(&b.0, pt), b.1);
                let diff = sub3(pa, pb);
                (diff[0] as f64).powi(2) + (diff[1] as f64).powi(2) + (diff[2] as f64).powi(2)
            })
            .sum()
    };
    if sse(cand) < 0.90 * sse(prior) {
        cand
    } else {
        prior
    }
}

/// Relative-motion joint solver with proportional Tikhonov regularization
/// `reg_frac * trace(A^T A)` toward `prior`, preventing 1-DOF hinge axes (`Knee`,
/// `Elbow`, `Ankle`, `Wrist`) from drifting laterally along nullspace lines.
fn solve_joint_regularized(
    ra: &[Transform3],
    rb: &[Transform3],
    prior: [f32; 3],
    reg_frac: f64,
) -> [f32; 3] {
    let f_count = ra.len().min(rb.len());
    if f_count == 0 {
        return prior;
    }
    let mut ata = [[0.0f64; 3]; 3];
    let mut rhs = [0.0f64; 3];
    for f in 0..f_count {
        let (r_a, t_a) = ra[f];
        let (r_b, t_b) = rb[f];
        let mut d = [[0.0f64; 3]; 3];
        for r in 0..3 {
            for c in 0..3 {
                d[r][c] = r_a[r][c] as f64 - r_b[r][c] as f64;
            }
        }
        let dt = [
            t_a[0] as f64 - t_b[0] as f64,
            t_a[1] as f64 - t_b[1] as f64,
            t_a[2] as f64 - t_b[2] as f64,
        ];
        for i in 0..3 {
            for k in 0..3 {
                rhs[i] -= d[k][i] * dt[k];
                for j in 0..3 {
                    ata[i][j] += d[k][i] * d[k][j];
                }
            }
        }
    }
    let trace = ata[0][0] + ata[1][1] + ata[2][2];
    let lambda = (trace * reg_frac).max(1e-4);
    for i in 0..3 {
        ata[i][i] += lambda;
        rhs[i] += lambda * prior[i] as f64;
    }
    super::procrustes::solve_3x3_f64(ata, rhs).unwrap_or(prior)
}

/// Assemble canonical 25-bone `IrSkeleton`, orthonormal `bind_globals`, and smoothstep
/// boundary weights directly anchored to refined rigid cluster `label`.
#[allow(clippy::type_complexity)]
fn build_biped_skeleton_and_weights(
    _welded: &WeldedMesh,
    pts: &[[f32; 3]],
    axes: &BipedAxes,
    label: &[usize],
    j_pos: &[[f32; 3]],
) -> (IrSkeleton, Vec<Transform3>, Vec<Vec<(usize, f32)>>) {
    let h = axes.h_scale;
    let mut skeleton = IrSkeleton::new();
    for &(name, parent) in BIPED_BONE_DEFS {
        skeleton.add_bone(IrBone::new(name, parent));
    }
    let n_bones = skeleton.bones.len();

    let basis_from_x = |x_hint: [f32; 3], up_hint: [f32; 3]| -> [[f32; 3]; 3] {
        let x = norm3_or(x_hint, axes.fwd_axis);
        let mut z = sub3(up_hint, scale3(x, dot3(up_hint, x)));
        if len3(z) < 1e-4 {
            z = sub3(axes.lat_axis, scale3(x, dot3(axes.lat_axis, x)));
        }
        let z = norm3_or(z, [0.0, 0.0, 1.0]);
        let y = norm3_or(cross3(z, x), [0.0, 1.0, 0.0]);
        let z = cross3(x, y);
        [[x[0], y[0], z[0]], [x[1], y[1], z[1]], [x[2], y[2], z[2]]]
    };

    let core_rot = basis_from_x(axes.fwd_axis, [0.0, 0.0, 1.0]);
    let child_hint = [
        (B_LCLAV, B_LUARM),
        (B_LUARM, B_LFARM),
        (B_LFARM, B_LHAND),
        (B_LHAND, B_LFING),
        (B_RCLAV, B_RUARM),
        (B_RUARM, B_RFARM),
        (B_RFARM, B_RHAND),
        (B_RHAND, B_RFING),
        (B_LTHIGH, B_LCALF),
        (B_LCALF, B_LFOOT),
        (B_LFOOT, B_LTOE),
        (B_RTHIGH, B_RCALF),
        (B_RCALF, B_RFOOT),
        (B_RFOOT, B_RTOE),
    ];
    let mut bind_globals = vec![(core_rot, [0.0; 3]); n_bones];
    for (b, slot) in bind_globals.iter_mut().enumerate() {
        slot.1 = j_pos[b];
    }
    for (p, c) in child_hint {
        bind_globals[p].0 = basis_from_x(sub3(j_pos[c], j_pos[p]), axes.fwd_axis);
    }
    bind_globals[B_LFING].0 = bind_globals[B_LHAND].0;
    bind_globals[B_RFING].0 = bind_globals[B_RHAND].0;
    bind_globals[B_LTOE].0 = bind_globals[B_LFOOT].0;
    bind_globals[B_RTOE].0 = bind_globals[B_RFOOT].0;

    let blend_band = 0.030 * h;
    let smooth_joint = |p: [f32; 3],
                        b_near: usize,
                        b_far: usize,
                        joint: [f32; 3],
                        axis: [f32; 3]|
     -> Vec<(usize, f32)> {
        let dir = norm3_or(axis, [0.0, 0.0, 1.0]);
        let s = dot3(sub3(p, joint), dir);
        let t = ((s + blend_band) / (2.0 * blend_band)).clamp(0.0, 1.0);
        let a = t * t * (3.0 - 2.0 * t);
        if a <= 0.02 {
            vec![(b_near, 1.0)]
        } else if a >= 0.98 {
            vec![(b_far, 1.0)]
        } else {
            vec![(b_near, 1.0 - a), (b_far, a)]
        }
    };

    let has_neck = label.iter().filter(|&&l| l == B_NECK).count() >= 3;
    let has_spine = label.iter().filter(|&&l| l == B_SPINE).count() >= 3;
    let has_spine1 = label.iter().filter(|&&l| l == B_SPINE1).count() >= 3;

    let mut weights: Vec<Vec<(usize, f32)>> = Vec::with_capacity(pts.len());
    for (&p, &lbl) in pts.iter().zip(label) {
        let w = match lbl {
            B_HEAD => {
                if has_neck && p[2] < j_pos[B_NECK][2] + 0.015 * h {
                    smooth_joint(p, B_NECK, B_HEAD, j_pos[B_NECK], [0.0, 0.0, 1.0])
                } else if !has_neck && p[2] < j_pos[B_HEAD][2] - 0.005 * h {
                    smooth_joint(p, B_SPINE2, B_HEAD, j_pos[B_HEAD], [0.0, 0.0, 1.0])
                } else {
                    vec![(B_HEAD, 1.0)]
                }
            }
            B_NECK => {
                if p[2] >= j_pos[B_NECK][2] {
                    smooth_joint(p, B_NECK, B_HEAD, j_pos[B_HEAD], [0.0, 0.0, 1.0])
                } else {
                    smooth_joint(p, B_SPINE2, B_NECK, j_pos[B_NECK], [0.0, 0.0, 1.0])
                }
            }
            B_LUARM | B_LFARM | B_LHAND | B_RUARM | B_RFARM | B_RHAND => {
                let (ua, fa, ha) = if matches!(lbl, B_LUARM | B_LFARM | B_LHAND) {
                    (B_LUARM, B_LFARM, B_LHAND)
                } else {
                    (B_RUARM, B_RFARM, B_RHAND)
                };
                match lbl {
                    b if b == ua => {
                        let d_sh = dist3(p, j_pos[ua]);
                        let d_el = dist3(p, j_pos[fa]);
                        if d_sh < d_el && d_sh < 0.04 * h {
                            smooth_joint(
                                p,
                                B_SPINE2,
                                ua,
                                j_pos[ua],
                                sub3(j_pos[ua], j_pos[B_SPINE2]),
                            )
                        } else if d_el < 0.035 * h {
                            smooth_joint(p, ua, fa, j_pos[fa], sub3(j_pos[fa], j_pos[ua]))
                        } else {
                            vec![(ua, 1.0)]
                        }
                    }
                    b if b == fa => {
                        let d_el = dist3(p, j_pos[fa]);
                        let d_wr = dist3(p, j_pos[ha]);
                        if d_el < d_wr && d_el < 0.035 * h {
                            smooth_joint(p, ua, fa, j_pos[fa], sub3(j_pos[fa], j_pos[ua]))
                        } else if d_wr < 0.03 * h {
                            smooth_joint(p, fa, ha, j_pos[ha], sub3(j_pos[ha], j_pos[fa]))
                        } else {
                            vec![(fa, 1.0)]
                        }
                    }
                    _ => {
                        if dist3(p, j_pos[ha]) < 0.03 * h {
                            smooth_joint(p, fa, ha, j_pos[ha], sub3(j_pos[ha], j_pos[fa]))
                        } else {
                            vec![(ha, 1.0)]
                        }
                    }
                }
            }
            B_LTHIGH | B_LCALF | B_LFOOT | B_RTHIGH | B_RCALF | B_RFOOT => {
                let (th, cf, ft) = if matches!(lbl, B_LTHIGH | B_LCALF | B_LFOOT) {
                    (B_LTHIGH, B_LCALF, B_LFOOT)
                } else {
                    (B_RTHIGH, B_RCALF, B_RFOOT)
                };
                match lbl {
                    b if b == th => {
                        let d_hi = dist3(p, j_pos[th]);
                        let d_kn = dist3(p, j_pos[cf]);
                        if d_hi < d_kn && (p[2] - j_pos[th][2]).abs() < 0.035 * h {
                            smooth_joint(p, th, B_PELVIS, j_pos[th], [0.0, 0.0, 1.0])
                        } else if (p[2] - j_pos[cf][2]).abs() < 0.03 * h {
                            smooth_joint(p, cf, th, j_pos[cf], sub3(j_pos[th], j_pos[cf]))
                        } else {
                            vec![(th, 1.0)]
                        }
                    }
                    b if b == cf => {
                        let d_kn = (p[2] - j_pos[cf][2]).abs();
                        let d_an = (p[2] - j_pos[ft][2]).abs();
                        if d_kn < d_an && d_kn < 0.03 * h {
                            smooth_joint(p, cf, th, j_pos[cf], sub3(j_pos[th], j_pos[cf]))
                        } else if d_an < 0.025 * h {
                            smooth_joint(p, ft, cf, j_pos[ft], sub3(j_pos[cf], j_pos[ft]))
                        } else {
                            vec![(cf, 1.0)]
                        }
                    }
                    _ => {
                        if dist3(p, j_pos[ft]) < 0.025 * h {
                            smooth_joint(p, ft, cf, j_pos[ft], sub3(j_pos[cf], j_pos[ft]))
                        } else {
                            vec![(ft, 1.0)]
                        }
                    }
                }
            }
            B_SPINE2 => {
                let lower_b = if has_spine1 {
                    B_SPINE1
                } else if has_spine {
                    B_SPINE
                } else {
                    B_PELVIS
                };
                if has_neck && p[2] > j_pos[B_NECK][2] - 0.025 * h {
                    smooth_joint(p, B_SPINE2, B_NECK, j_pos[B_NECK], [0.0, 0.0, 1.0])
                } else if !has_neck && p[2] > j_pos[B_HEAD][2] - 0.025 * h {
                    smooth_joint(p, B_SPINE2, B_HEAD, j_pos[B_HEAD], [0.0, 0.0, 1.0])
                } else if p[2] < j_pos[B_SPINE2][2] {
                    smooth_joint(p, lower_b, B_SPINE2, j_pos[B_SPINE2], [0.0, 0.0, 1.0])
                } else {
                    vec![(B_SPINE2, 1.0)]
                }
            }
            B_SPINE1 => {
                let lower_b = if has_spine { B_SPINE } else { B_PELVIS };
                if p[2] > j_pos[B_SPINE2][2] - 0.025 * h {
                    smooth_joint(p, B_SPINE1, B_SPINE2, j_pos[B_SPINE2], [0.0, 0.0, 1.0])
                } else if p[2] < j_pos[B_SPINE1][2] + 0.015 * h {
                    smooth_joint(p, lower_b, B_SPINE1, j_pos[B_SPINE1], [0.0, 0.0, 1.0])
                } else {
                    vec![(B_SPINE1, 1.0)]
                }
            }
            B_SPINE => {
                let upper_b = if has_spine1 { B_SPINE1 } else { B_SPINE2 };
                if p[2] > j_pos[upper_b][2] - 0.015 * h {
                    smooth_joint(p, B_SPINE, upper_b, j_pos[upper_b], [0.0, 0.0, 1.0])
                } else {
                    smooth_joint(p, B_PELVIS, B_SPINE, j_pos[B_SPINE], [0.0, 0.0, 1.0])
                }
            }
            _ => {
                let upper_b = if has_spine {
                    B_SPINE
                } else if has_spine1 {
                    B_SPINE1
                } else {
                    B_SPINE2
                };
                if p[2] > j_pos[B_PELVIS][2] + 0.02 * h {
                    smooth_joint(p, B_PELVIS, upper_b, j_pos[upper_b], [0.0, 0.0, 1.0])
                } else {
                    vec![(B_PELVIS, 1.0)]
                }
            }
        };
        weights.push(w);
    }

    (skeleton, bind_globals, weights)
}

// ============================================================================
// Path B: General / Topology-Free Creature & Prop Auto-Rigger
// ============================================================================

fn fit_general(
    welded: &WeldedMesh,
    bind_frame: usize,
    opts: &VertexToSkeletalOptions,
) -> Result<RigTransferOutput> {
    let nw = welded.vert_count();
    let f_count = welded.frame_count();
    let pts = &welded.frames[bind_frame];
    let (lo, hi) = bounds(pts);
    let h = (hi[2] - lo[2])
        .max(hi[0] - lo[0])
        .max(hi[1] - lo[1])
        .max(1e-4);

    if f_count <= 1 || nw < 6 {
        let center = mean_pts(pts);
        let mut skel = IrSkeleton::new();
        skel.add_bone(IrBone::new("Root", -1));
        return Ok(RigTransferOutput {
            bone_side: vec![0],
            bone_dist: vec![vec![0]],
            skin_allowed: vec![true],
            skeleton: skel,
            bind_globals: vec![(MAT3_IDENTITY, center)],
            bind_positions: pts.to_vec(),
            bind_frame,
            weights: vec![vec![(0usize, 1.0f32)]; nw],
            bone_poses: vec![vec![(MAT3_IDENTITY, center); f_count]],
            oracle: RefOracleData {
                oracle_joint_names: Vec::new(),
                oracle_joints_pc: Vec::new(),
                oracle_weights: Vec::new(),
                shared_uv_atlas: false,
                median_uv_distance: 1.0,
            },
        });
    }

    let k_max = opts
        .max_bones
        .map_or(if opts.rigid_bone_lengths { 24 } else { 20 }, |m| {
            if opts.rigid_bone_lengths {
                m.clamp(1, 32)
            } else {
                (m.saturating_mul(2) / 3).clamp(2, 24)
            }
        })
        .min((nw / 4).max(1));

    let labels = discover_rigid_clusters(welded, pts, h, k_max);
    let (skeleton, bind_globals, weights) = build_kinematic_mst(welded, pts, h, &labels);

    let k_final = skeleton.bones.len();
    let bind_positions = pts.to_vec();
    let bone_side = vec![0i8; k_final];
    let bone_dist = skeleton_tree_distances(&skeleton);
    let skin_allowed = vec![true; k_final];

    let bone_poses = fit_initial_bone_poses(
        welded,
        &skeleton,
        &bind_globals,
        &bind_positions,
        &weights,
        opts.rigid_bone_lengths,
    );

    Ok(RigTransferOutput {
        skeleton,
        bind_globals,
        bind_positions,
        bind_frame,
        weights,
        bone_poses,
        bone_side,
        bone_dist,
        skin_allowed,
        oracle: RefOracleData {
            oracle_joint_names: Vec::new(),
            oracle_joints_pc: Vec::new(),
            oracle_weights: Vec::new(),
            shared_uv_atlas: false,
            median_uv_distance: 1.0,
        },
    })
}

/// Discover `K <= k_max` compact rigid motion clusters from all-frame vertex
/// trajectories via farthest-error seeding, alternating Horn Procrustes, and
/// connectivity-respecting Potts smoothing.
fn discover_rigid_clusters(
    welded: &WeldedMesh,
    pts: &[[f32; 3]],
    h: f32,
    k_max: usize,
) -> Vec<usize> {
    let nw = pts.len();
    let f_count = welded.frame_count();
    let comps = connected_components(nw, &welded.adj);
    let mut comp_of = vec![0usize; nw];
    for (cid, cp) in comps.iter().enumerate() {
        for &u in cp {
            comp_of[u] = cid;
        }
    }

    let sample_step = (f_count / 120).max(1);
    let sample_frames: Vec<usize> = (0..f_count).step_by(sample_step).collect();

    let fit_cluster_sample = |idxs: &[usize]| -> Vec<Transform3> {
        let src_p: Vec<[f32; 3]> = idxs.iter().map(|&u| pts[u]).collect();
        let w_p = vec![1.0f32; src_p.len()];
        sample_frames
            .iter()
            .map(|&f| {
                let dst_p: Vec<[f32; 3]> = idxs.iter().map(|&u| welded.frames[f][u]).collect();
                fit_rigid_horn_opt(&src_p, &dst_p, &w_p).unwrap_or((MAT3_IDENTITY, [0.0; 3]))
            })
            .collect()
    };
    let eval_cluster_rmse = |xfs: &[Transform3]| -> Vec<f32> {
        let ns = sample_frames.len().max(1) as f64;
        (0..nw)
            .map(|u| {
                let p0 = pts[u];
                let mut sse = 0.0f64;
                for (si, &f) in sample_frames.iter().enumerate() {
                    let pred = add3(mat3_mul_vec(&xfs[si].0, p0), xfs[si].1);
                    let d = dist3(pred, welded.frames[f][u]) as f64;
                    sse += d * d;
                }
                (sse / ns).sqrt() as f32
            })
            .collect()
    };

    let min_sep = 0.08 * h;
    let potts_s2 = (0.015 * h).powi(2);

    let reassign_potts = |cur_labels: &[usize],
                          cluster_errs: &[Vec<f32>],
                          k_cur: usize,
                          respect_comp: bool|
     -> Vec<usize> {
        let mut next = cur_labels.to_vec();
        let mut cluster_comp_mask: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); k_cur];
        for (u, &l) in cur_labels.iter().enumerate() {
            cluster_comp_mask[l].insert(comp_of[u]);
        }
        for u in 0..nw {
            let deg = welded.adj[u].len().max(1) as f32;
            let mut best_c = cur_labels[u];
            let mut best_cost = f32::INFINITY;
            for (c, ev) in cluster_errs.iter().enumerate() {
                if respect_comp && !cluster_comp_mask[c].contains(&comp_of[u]) {
                    continue;
                }
                let diff_frac = if welded.adj[u].is_empty() {
                    0.0
                } else {
                    let same = welded.adj[u]
                        .iter()
                        .filter(|&&(nb, _)| cur_labels[nb] == c)
                        .count() as f32;
                    1.0 - same / deg
                };
                let cost = ev[u] * ev[u] + potts_s2 * diff_frac;
                if cost < best_cost {
                    best_cost = cost;
                    best_c = c;
                }
            }
            next[u] = best_c;
        }
        next
    };

    let mut labels = vec![0usize; nw];
    let mut k = 1usize;
    let mut seed_positions = vec![mean_pts(pts)];
    let mut cur_xfs = vec![fit_cluster_sample(&(0..nw).collect::<Vec<_>>())];
    let mut cur_errs = vec![eval_cluster_rmse(&cur_xfs[0])];

    let mut prev_p85 = f32::INFINITY;
    while k < k_max {
        let vert_err: Vec<f32> = (0..nw).map(|u| cur_errs[labels[u]][u]).collect();
        let mut sorted = vert_err.clone();
        sorted.sort_by(|a, b| a.total_cmp(b));
        let p85 = sorted[(sorted.len() * 85) / 100];
        let p95 = sorted[(sorted.len() * 95) / 100];
        if p95 <= 0.006 * h || (k >= 3 && p85 <= 0.008 * h && (prev_p85 - p85) < 0.002 * h) {
            break;
        }
        prev_p85 = p85;

        let Some(u_seed) = (0..nw)
            .filter(|&u| {
                seed_positions
                    .iter()
                    .all(|&sp| dist3(pts[u], sp) >= min_sep)
            })
            .max_by(|&a, &b| vert_err[a].total_cmp(&vert_err[b]))
            .or_else(|| (0..nw).max_by(|&a, &b| vert_err[a].total_cmp(&vert_err[b])))
        else {
            break;
        };
        if vert_err[u_seed] <= 0.006 * h {
            break;
        }

        let mut patch: Vec<usize> = vec![u_seed];
        for &(nb, _) in &welded.adj[u_seed] {
            patch.push(nb);
        }
        if patch.len() < 4 {
            let mut by_d: Vec<usize> = (0..nw).filter(|&u| comp_of[u] == comp_of[u_seed]).collect();
            if by_d.len() < 4 {
                by_d = (0..nw).collect();
            }
            by_d.sort_by(|&a, &b| {
                dist3(pts[a], pts[u_seed]).total_cmp(&dist3(pts[b], pts[u_seed]))
            });
            patch = by_d.into_iter().take(6).collect();
        }
        if patch.len() < 3 {
            break;
        }

        let new_c = k;
        seed_positions.push(pts[u_seed]);
        for &u in &patch {
            labels[u] = new_c;
        }
        k += 1;
        cur_xfs.push(fit_cluster_sample(&patch));
        cur_errs.push(eval_cluster_rmse(&cur_xfs[new_c]));

        for _ in 0..3 {
            labels = reassign_potts(&labels, &cur_errs, k, false);
            for c in 0..k {
                let idxs: Vec<usize> = (0..nw).filter(|&u| labels[u] == c).collect();
                if idxs.len() >= 3 {
                    cur_xfs[c] = fit_cluster_sample(&idxs);
                    cur_errs[c] = eval_cluster_rmse(&cur_xfs[c]);
                }
            }
        }
    }

    // Full alternating weighted Horn Procrustes + connectivity-respecting reassignment.
    for _ in 0..12 {
        let mut next = reassign_potts(&labels, &cur_errs, k, true);
        for (c, c_err) in cur_errs.iter().enumerate() {
            let cnt = next.iter().filter(|&&l| l == c).count();
            if cnt < 4 {
                let prev_idxs: Vec<usize> = (0..nw).filter(|&u| labels[u] == c).collect();
                if prev_idxs.len() >= 4 {
                    let mut keep = prev_idxs;
                    keep.sort_by(|&a, &b| c_err[a].total_cmp(&c_err[b]));
                    for &u in keep.iter().take(4) {
                        next[u] = c;
                    }
                }
            }
        }
        let changed = next != labels;
        labels = next;
        for c in 0..k {
            let idxs: Vec<usize> = (0..nw).filter(|&u| labels[u] == c).collect();
            if idxs.len() >= 3 {
                cur_xfs[c] = fit_cluster_sample(&idxs);
                cur_errs[c] = eval_cluster_rmse(&cur_xfs[c]);
            }
        }
        if !changed {
            break;
        }
    }

    // Compact dead/tiny clusters (`< 3` verts) & isolated islands.
    loop {
        let counts: Vec<usize> = (0..k)
            .map(|c| labels.iter().filter(|&&l| l == c).count())
            .collect();
        let Some(bad) = counts.iter().position(|&c| c < 3) else {
            break;
        };
        if k <= 1 {
            break;
        }
        let fallback = (0..k)
            .filter(|&c| c != bad && counts[c] >= 3)
            .min_by_key(|&c| {
                let u0 = labels.iter().position(|&l| l == bad).unwrap_or(0);
                let c_pos = mean_pts(
                    &(0..nw)
                        .filter(|&u| labels[u] == c)
                        .map(|u| pts[u])
                        .collect::<Vec<_>>(),
                );
                (dist3(pts[u0], c_pos) * 1000.0) as i64
            })
            .unwrap_or(if bad == 0 { 1.min(k - 1) } else { 0 });
        let new_fallback = if fallback > bad {
            fallback - 1
        } else {
            fallback
        };
        for l in &mut labels {
            if *l == bad {
                *l = new_fallback;
            } else if *l > bad {
                *l -= 1;
            }
        }
        k -= 1;
    }

    for _ in 0..2 {
        let mut next = labels.clone();
        for u in 0..nw {
            if welded.adj[u].is_empty() {
                continue;
            }
            if welded.adj[u].iter().all(|&(nb, _)| labels[nb] != labels[u]) {
                next[u] = labels[welded.adj[u][0].0];
            }
        }
        labels = next;
    }

    let mut used_ids = labels.clone();
    used_ids.sort_unstable();
    used_ids.dedup();
    let mut remap = BTreeMap::new();
    for (new_i, &old_i) in used_ids.iter().enumerate() {
        remap.insert(old_i, new_i);
    }
    for l in &mut labels {
        *l = remap[l];
    }
    labels
}

/// Build an MST kinematic hierarchy over discovered motion clusters, solving exact
/// parent-child relative-motion joint centers and smooth boundary weights.
#[allow(clippy::type_complexity)]
fn build_kinematic_mst(
    welded: &WeldedMesh,
    pts: &[[f32; 3]],
    h: f32,
    labels: &[usize],
) -> (IrSkeleton, Vec<Transform3>, Vec<Vec<(usize, f32)>>) {
    let nw = pts.len();
    let f_count = welded.frame_count();
    let k_final = labels.iter().copied().max().unwrap_or(0) + 1;

    let mut cluster_verts: Vec<Vec<usize>> = vec![Vec::new(); k_final];
    for (u, &c) in labels.iter().enumerate() {
        cluster_verts[c].push(u);
    }

    let mut full_fits: Vec<Vec<Transform3>> = Vec::with_capacity(k_final);
    let mut full_rms: Vec<Vec<f32>> = Vec::with_capacity(k_final);
    let mut centroids: Vec<[f32; 3]> = Vec::with_capacity(k_final);
    let mut masses: Vec<f32> = Vec::with_capacity(k_final);
    for idxs in &cluster_verts {
        let src_p: Vec<[f32; 3]> = idxs.iter().map(|&u| pts[u]).collect();
        centroids.push(mean_pts(&src_p));
        masses.push(idxs.len() as f32 / nw.max(1) as f32);
        let w_p = vec![1.0f32; src_p.len()];
        let mut xfs = Vec::with_capacity(f_count);
        let mut rms = Vec::with_capacity(f_count);
        for frame in &welded.frames {
            let dst_p: Vec<[f32; 3]> = idxs.iter().map(|&u| frame[u]).collect();
            let xf = fit_rigid_horn_opt(&src_p, &dst_p, &w_p).unwrap_or((MAT3_IDENTITY, [0.0; 3]));
            let mut sse = 0.0f32;
            for (&p0, &p1) in src_p.iter().zip(&dst_p) {
                let pred = add3(mat3_mul_vec(&xf.0, p0), xf.1);
                let d = dist3(pred, p1);
                sse += d * d;
            }
            rms.push((sse / src_p.len().max(1) as f32).sqrt());
            xfs.push(xf);
        }
        full_fits.push(xfs);
        full_rms.push(rms);
    }

    let mut shared_edges = vec![vec![0usize; k_final]; k_final];
    let mut boundary_pts = vec![vec![Vec::<[f32; 3]>::new(); k_final]; k_final];
    for &(u, v) in &welded.edges {
        let cu = labels[u];
        let cv = labels[v];
        if cu != cv {
            shared_edges[cu][cv] += 1;
            shared_edges[cv][cu] += 1;
            boundary_pts[cu][cv].push(pts[u]);
            boundary_pts[cu][cv].push(pts[v]);
            boundary_pts[cv][cu].push(pts[u]);
            boundary_pts[cv][cu].push(pts[v]);
        }
    }

    let mesh_center = mean_pts(pts);
    let root_cluster = (0..k_final)
        .max_by(|&a, &b| {
            let score = |c: usize| -> f32 {
                let deg = (0..k_final).filter(|&o| shared_edges[c][o] > 0).count();
                masses[c] + 0.12 * (deg.min(4) as f32)
                    - 0.8 * (dist3(centroids[c], mesh_center) / h)
            };
            score(a).total_cmp(&score(b))
        })
        .unwrap_or(0);

    let mut edge_joint = vec![vec![[0.0f32; 3]; k_final]; k_final];
    let mut edge_weight = vec![vec![f32::INFINITY; k_final]; k_final];

    for a in 0..k_final {
        for b in (a + 1)..k_final {
            let se = shared_edges[a][b];
            let mut d_min = 0.0f32;
            if se == 0 {
                d_min = f32::INFINITY;
                for &ua in &cluster_verts[a] {
                    for &ub in &cluster_verts[b] {
                        d_min = d_min.min(dist3(pts[ua], pts[ub]));
                    }
                }
            }
            let c_prior = if se > 0 {
                mean_pts(&boundary_pts[a][b])
            } else {
                lerp3(centroids[a], centroids[b], 0.5)
            };

            let mut max_rel_cos = 0.0f32;
            let mut filt_a = Vec::new();
            let mut filt_b = Vec::new();
            let rms_cut = 0.05 * h;
            for f in 0..f_count {
                if full_rms[a][f] > rms_cut || full_rms[b][f] > rms_cut {
                    continue;
                }
                let rel = mat3_mul(&mat3_transpose(&full_fits[a][f].0), &full_fits[b][f].0);
                let tr = ((rel[0][0] + rel[1][1] + rel[2][2]) - 1.0) * 0.5;
                max_rel_cos = max_rel_cos.max(1.0 - tr.clamp(-1.0, 1.0));
                filt_a.push(full_fits[a][f]);
                filt_b.push(full_fits[b][f]);
            }

            let c_solved = if filt_a.len() >= 3 && max_rel_cos >= 0.025 {
                let raw = solve_joint_center_with_prior(&filt_a, &filt_b, Some(c_prior));
                let drift = dist3(raw, c_prior);
                if drift.is_finite() && drift <= 0.18 * h {
                    raw
                } else if drift.is_finite() && drift > 1e-4 {
                    let delta = sub3(raw, c_prior);
                    let s = (0.18 * h) / drift;
                    add3(c_prior, [delta[0] * s, delta[1] * s, delta[2] * s])
                } else {
                    c_prior
                }
            } else {
                c_prior
            };

            let jnt_res = if !filt_a.is_empty() {
                let sse: f64 = filt_a
                    .iter()
                    .zip(&filt_b)
                    .map(|(xa, xb)| {
                        let pa = add3(mat3_mul_vec(&xa.0, c_solved), xa.1);
                        let pb = add3(mat3_mul_vec(&xb.0, c_solved), xb.1);
                        let d = sub3(pa, pb);
                        (d[0] as f64).powi(2) + (d[1] as f64).powi(2) + (d[2] as f64).powi(2)
                    })
                    .sum();
                (sse / filt_a.len() as f64).sqrt() as f32
            } else {
                0.0
            };

            let w = if se > 0 {
                (jnt_res / h + 0.015 * dist3(c_solved, c_prior) / h
                    - 0.005 * (se.min(20) as f32 / 20.0))
                    .max(0.0)
            } else {
                1.0 + d_min / h + 0.5 * (jnt_res / h)
            };
            edge_joint[a][b] = c_solved;
            edge_joint[b][a] = c_solved;
            edge_weight[a][b] = w;
            edge_weight[b][a] = w;
        }
    }

    // Prim's MST + topological BFS order (`parent < child`).
    let mut in_tree = vec![false; k_final];
    let mut tree_adj = vec![Vec::<usize>::new(); k_final];
    in_tree[root_cluster] = true;
    for _ in 1..k_final {
        let mut best_u = 0;
        let mut best_v = 0;
        let mut best_w = f32::INFINITY;
        for u in 0..k_final {
            if !in_tree[u] {
                continue;
            }
            for v in 0..k_final {
                if !in_tree[v] && edge_weight[u][v] < best_w {
                    best_w = edge_weight[u][v];
                    best_u = u;
                    best_v = v;
                }
            }
        }
        in_tree[best_v] = true;
        tree_adj[best_u].push(best_v);
        tree_adj[best_v].push(best_u);
    }

    let mut cluster_order = Vec::with_capacity(k_final);
    let mut cluster_parent: Vec<Option<usize>> = vec![None; k_final];
    let mut visited_t = vec![false; k_final];
    let mut q = VecDeque::new();
    visited_t[root_cluster] = true;
    q.push_back(root_cluster);
    while let Some(c) = q.pop_front() {
        cluster_order.push(c);
        for &nb in &tree_adj[c] {
            if !visited_t[nb] {
                visited_t[nb] = true;
                cluster_parent[nb] = Some(c);
                q.push_back(nb);
            }
        }
    }

    let mut cluster_to_bone = vec![0usize; k_final];
    for (bi, &c) in cluster_order.iter().enumerate() {
        cluster_to_bone[c] = bi;
    }

    let mut skeleton = IrSkeleton::new();
    let mut bind_globals = Vec::with_capacity(k_final);
    for (bi, &c) in cluster_order.iter().enumerate() {
        let (name, parent_i32, j_pt) = if let Some(pc) = cluster_parent[c] {
            (
                format!("Bone_{bi:02}"),
                cluster_to_bone[pc] as i32,
                edge_joint[pc][c],
            )
        } else {
            ("Root".to_string(), -1, centroids[c])
        };
        skeleton.add_bone(IrBone::new(name, parent_i32));
        bind_globals.push((MAT3_IDENTITY, j_pt));
    }

    let mut weights: Vec<Vec<(usize, f32)>> = Vec::with_capacity(nw);
    for (u, &cu) in labels.iter().enumerate() {
        let bu = cluster_to_bone[cu];
        let mut nb_counts: BTreeMap<usize, usize> = BTreeMap::new();
        for &(nb, _) in &welded.adj[u] {
            let cn = labels[nb];
            if cn != cu && (cluster_parent[cu] == Some(cn) || cluster_parent[cn] == Some(cu)) {
                *nb_counts.entry(cluster_to_bone[cn]).or_insert(0) += 1;
            }
        }
        if let Some((&bn, _)) = nb_counts.iter().max_by_key(|&(_, cnt)| cnt) {
            weights.push(vec![(bu, 0.75), (bn, 0.25)]);
        } else {
            weights.push(vec![(bu, 1.0)]);
        }
    }

    (skeleton, bind_globals, weights)
}

// ============================================================================
// Small Graph & Vector Helpers
// ============================================================================

fn connected_components(nw: usize, adj: &[Vec<(usize, f32)>]) -> Vec<Vec<usize>> {
    let mut comps = Vec::new();
    let mut vis = vec![false; nw];
    for start in 0..nw {
        if vis[start] {
            continue;
        }
        let mut comp = Vec::new();
        let mut q = VecDeque::new();
        vis[start] = true;
        q.push_back(start);
        while let Some(u) = q.pop_front() {
            comp.push(u);
            for &(nb, _) in &adj[u] {
                if !vis[nb] {
                    vis[nb] = true;
                    q.push_back(nb);
                }
            }
        }
        comps.push(comp);
    }
    comps
}

fn largest_subgraph_component(welded: &WeldedMesh, nodes: &BTreeSet<usize>) -> BTreeSet<usize> {
    let mut best = BTreeSet::new();
    let mut vis = BTreeSet::new();
    for &start in nodes {
        if !vis.insert(start) {
            continue;
        }
        let mut comp = BTreeSet::new();
        let mut q = VecDeque::new();
        comp.insert(start);
        q.push_back(start);
        while let Some(u) = q.pop_front() {
            for &(nb, _) in &welded.adj[u] {
                if nodes.contains(&nb) && vis.insert(nb) {
                    comp.insert(nb);
                    q.push_back(nb);
                }
            }
        }
        if comp.len() > best.len() {
            best = comp;
        }
    }
    best
}

fn boundary_center(
    welded: &WeldedMesh,
    pts: &[[f32; 3]],
    label: &[usize],
    a: usize,
    b: usize,
) -> Option<[f32; 3]> {
    let mut bpts = Vec::new();
    for &(u, v) in &welded.edges {
        if (label[u] == a && label[v] == b) || (label[u] == b && label[v] == a) {
            bpts.push(pts[u]);
            bpts.push(pts[v]);
        }
    }
    (bpts.len() >= 4).then(|| mean_pts(&bpts))
}

fn cluster_centroid(pts: &[[f32; 3]], label: &[usize], b: usize) -> Option<[f32; 3]> {
    let cpts: Vec<[f32; 3]> = label
        .iter()
        .enumerate()
        .filter(|&(_, &l)| l == b)
        .map(|(u, _)| pts[u])
        .collect();
    (!cpts.is_empty()).then(|| mean_pts(&cpts))
}

fn top_fraction_centroid(
    pts: &[[f32; 3]],
    label: &[usize],
    b: usize,
    frac: f32,
) -> Option<[f32; 3]> {
    let mut cpts: Vec<[f32; 3]> = label
        .iter()
        .enumerate()
        .filter(|&(_, &l)| l == b)
        .map(|(u, _)| pts[u])
        .collect();
    if cpts.is_empty() {
        return None;
    }
    cpts.sort_by(|a, c| c[2].total_cmp(&a[2]));
    let k = ((cpts.len() as f32 * frac).ceil() as usize).clamp(1, cpts.len());
    Some(mean_pts(&cpts[..k]))
}

fn subgraph_dijkstra(
    welded: &WeldedMesh,
    nodes: &BTreeSet<usize>,
    start: usize,
) -> BTreeMap<usize, f32> {
    #[derive(Copy, Clone)]
    struct State {
        d: f32,
        u: usize,
    }
    impl PartialEq for State {
        fn eq(&self, other: &Self) -> bool {
            self.d == other.d && self.u == other.u
        }
    }
    impl Eq for State {}
    impl Ord for State {
        fn cmp(&self, other: &Self) -> Ordering {
            other
                .d
                .total_cmp(&self.d)
                .then_with(|| other.u.cmp(&self.u))
        }
    }
    impl PartialOrd for State {
        fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
            Some(self.cmp(other))
        }
    }

    let mut dist: BTreeMap<usize, f32> = BTreeMap::new();
    let mut pq = BinaryHeap::new();
    dist.insert(start, 0.0);
    pq.push(State { d: 0.0, u: start });
    while let Some(State { d, u }) = pq.pop() {
        if d > dist.get(&u).copied().unwrap_or(f32::INFINITY) {
            continue;
        }
        for &(nb, w) in &welded.adj[u] {
            if !nodes.contains(&nb) {
                continue;
            }
            let nd = d + w.max(1e-4);
            if nd < dist.get(&nb).copied().unwrap_or(f32::INFINITY) {
                dist.insert(nb, nd);
                pq.push(State { d: nd, u: nb });
            }
        }
    }
    dist
}

fn mean_pts(pts: &[[f32; 3]]) -> [f32; 3] {
    if pts.is_empty() {
        return [0.0; 3];
    }
    let mut acc = [0.0f64; 3];
    for p in pts {
        acc[0] += p[0] as f64;
        acc[1] += p[1] as f64;
        acc[2] += p[2] as f64;
    }
    let inv = 1.0 / pts.len() as f64;
    [
        (acc[0] * inv) as f32,
        (acc[1] * inv) as f32,
        (acc[2] * inv) as f32,
    ]
}

fn add3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

fn sub3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn scale3(a: [f32; 3], s: f32) -> [f32; 3] {
    [a[0] * s, a[1] * s, a[2] * s]
}

fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn len3(a: [f32; 3]) -> f32 {
    dot3(a, a).sqrt()
}

fn cross3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn norm3_or(v: [f32; 3], fallback: [f32; 3]) -> [f32; 3] {
    let l = len3(v);
    if l.is_finite() && l > 1e-6 {
        [v[0] / l, v[1] / l, v[2] / l]
    } else {
        fallback
    }
}

fn lerp3(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{IrSkeletalMesh, IrVertex};

    #[test]
    fn neighbour_ties_give_the_same_weights_every_time() {
        // Five columns in three clusters; each middle vertex touches both
        // neighbouring clusters equally often.
        let mut mesh = IrSkeletalMesh::new("Strip");
        let mut pts = Vec::new();
        for x in 0..5 {
            for z in 0..2 {
                let p = [x as f32, 0.0, z as f32];
                mesh.add_vertex(IrVertex::new(p, [0.0; 2]));
                pts.push(p);
            }
        }
        mesh.indices = vec![
            0, 2, 1, 1, 2, 3, // columns 0-1
            2, 4, 3, 3, 4, 5, // 1-2
            4, 6, 7, 4, 7, 5, // 2-3
            6, 8, 7, 7, 8, 9, // 3-4
        ];
        let welded = WeldedMesh::from_mesh(&mesh).unwrap();
        let labels = [0, 0, 0, 0, 1, 1, 2, 2, 2, 2];
        let weights = || build_kinematic_mst(&welded, &pts, 1.0, &labels).2;
        let first = weights();
        for _ in 0..32 {
            assert_eq!(weights(), first);
        }
    }
}
