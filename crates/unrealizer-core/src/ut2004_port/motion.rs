// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Shared UT2004 motion solvers: coordinate-independent two-bone IK,
//! `Vehicle_Driving` seated pose synthesis, zero-phase upper-body mocap
//! smoothing, foot-landing notify detection, and locomotion gait rate matching.
//!
//! Because every solver works directly in pawn space from FK joint positions
//! (`B - A`, `C - B`), the math is completely independent of each source rig's
//! local bone-axis convention (Biped `+X`, Golem `+Z`, UT3 `b_*`, UC2 `nf_b_*`).

use std::collections::{HashMap, HashSet};

use crate::ir::{IrAnimNotify, IrAnimSequence, IrBoneTrack};

use super::pose::{
    add, cross, dot, fk, len, normalize, qangle_deg, qconj, qdot, qmul, qnorm, qrot, qslerp, scale,
    sub, Rig, Xf, Q, Q_IDENTITY, V3,
};
use super::verify::find_joint;

/// Shortest-arc quaternion rotating unit vector `from` onto unit vector `to`.
pub fn qswing(from: V3, to: V3) -> Q {
    let Some(f) = normalize(from) else {
        return Q_IDENTITY;
    };
    let Some(t) = normalize(to) else {
        return Q_IDENTITY;
    };
    let c = dot(f, t).clamp(-1.0, 1.0);
    if c > 0.99999 {
        return Q_IDENTITY;
    }
    if c < -0.99999 {
        // 180-degree rotation around any axis perpendicular to `f`.
        let helper = if f[0].abs() < 0.9 {
            [1.0, 0.0, 0.0]
        } else {
            [0.0, 1.0, 0.0]
        };
        let ax = normalize(cross(f, helper)).unwrap_or([0.0, 0.0, 1.0]);
        return [ax[0], ax[1], ax[2], 0.0];
    }
    let ax = cross(f, t);
    qnorm([ax[0], ax[1], ax[2], 1.0 + c])
}

/// Convert a pawn-space orientation to a Standard IR local quaternion by
/// removing the pawn rotation and the parent's global rotation.
pub(super) fn pawn_orient_to_local_ue2(
    rig: &Rig<'_>,
    globals: &[Xf],
    bone_idx: usize,
    w_pawn_desired: Q,
) -> Q {
    // Mesh-space desired orientation: G_des = conj(PawnXf.rot) * W_pawn_des.
    let g_des = qnorm(qmul(qconj(rig.to_pawn.rot), w_pawn_desired));
    if bone_idx == 0 {
        return g_des;
    }
    let parent = rig.parents.get(bone_idx).copied().unwrap_or(-1);
    let g_parent = if parent >= 0 && (parent as usize) < globals.len() {
        globals[parent as usize].q
    } else {
        Q_IDENTITY
    };
    qnorm(qmul(qconj(g_parent), g_des))
}

/// Coordinate-independent analytical two-bone IK solver operating directly on a
/// posed UE2 `locals` array (`(Q, V3)` per bone) in pawn space.
///
/// Adjusts `upper_idx` and `mid_idx` so `end_idx` lands on `target_pawn` (clamped
/// to `[|L1 - L2| + eps, L1 + L2 - eps]`) with the bend plane facing `pole_dir_pawn`.
/// Returns the final distance `|end_pawn - target_pawn|` in UU.
pub fn solve_two_bone_ik_in_place(
    rig: &Rig,
    locals: &mut [(Q, V3)],
    upper_idx: usize,
    mid_idx: usize,
    end_idx: usize,
    target_pawn: V3,
    pole_pawn: V3,
) -> f32 {
    solve_two_bone_ik_opts(
        rig,
        locals,
        upper_idx,
        mid_idx,
        end_idx,
        target_pawn,
        pole_pawn,
        true,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn solve_two_bone_ik_opts(
    rig: &Rig<'_>,
    locals: &mut [(Q, V3)],
    upper_idx: usize,
    mid_idx: usize,
    end_idx: usize,
    target_pawn: V3,
    pole_dir_pawn: V3,
    preserve_end_orient: bool,
) -> f32 {
    let g0 = fk(&rig.parents, locals);
    let a = rig.bone_pawn(&g0, upper_idx);
    let b = rig.bone_pawn(&g0, mid_idx);
    let c = rig.bone_pawn(&g0, end_idx);
    let w_end_orig = rig.bone_rot_pawn(&g0, end_idx);

    let l1 = len(sub(b, a));
    let l2 = len(sub(c, b));
    if l1 < 1e-4 || l2 < 1e-4 {
        return len(sub(c, target_pawn));
    }

    let to_target = sub(target_pawn, a);
    let raw_d = len(to_target);
    let Some(u) = normalize(to_target) else {
        return len(sub(c, target_pawn));
    };

    let min_reach = (l1 - l2).abs() + 1e-3 * (l1 + l2);
    let max_reach = (l1 + l2) * 0.998;
    if !(min_reach < max_reach && raw_d.is_finite()) {
        return len(sub(c, target_pawn));
    }
    let d = raw_d.clamp(min_reach, max_reach);
    let t_clamped = add(a, scale(u, d));

    // Bend-plane perpendicular vector `v` aligned toward `pole_dir_pawn`.
    let pole_proj = sub(pole_dir_pawn, scale(u, dot(pole_dir_pawn, u)));
    let v = normalize(pole_proj).unwrap_or_else(|| {
        let helper = if u[2].abs() < 0.9 {
            [0.0, 0.0, 1.0]
        } else {
            [1.0, 0.0, 0.0]
        };
        normalize(cross(u, helper)).unwrap_or([1.0, 0.0, 0.0])
    });

    // Law of cosines for exact mid-joint position B_des.
    let cos_alpha = ((l1 * l1 + d * d - l2 * l2) / (2.0 * l1 * d)).clamp(-1.0, 1.0);
    let sin_alpha = (1.0 - cos_alpha * cos_alpha).max(0.0).sqrt();
    let b_des = add(add(a, scale(u, l1 * cos_alpha)), scale(v, l1 * sin_alpha));

    // 1. Swing upper bone so B -> B_des.
    let r1 = qswing(sub(b, a), sub(b_des, a));
    let w_upper_new = qnorm(qmul(r1, rig.bone_rot_pawn(&g0, upper_idx)));
    locals[upper_idx].0 = pawn_orient_to_local_ue2(rig, &g0, upper_idx, w_upper_new);

    // Re-evaluate FK after upper rotation so mid/end positions are exact.
    let g1 = fk(&rig.parents, locals);
    let b1 = rig.bone_pawn(&g1, mid_idx);
    let c1 = rig.bone_pawn(&g1, end_idx);

    // 2. Swing mid bone so C1 -> t_clamped.
    let r2 = qswing(sub(c1, b1), sub(t_clamped, b1));
    let w_mid_new = qnorm(qmul(r2, rig.bone_rot_pawn(&g1, mid_idx)));
    locals[mid_idx].0 = pawn_orient_to_local_ue2(rig, &g1, mid_idx, w_mid_new);

    let g2 = fk(&rig.parents, locals);
    if preserve_end_orient {
        locals[end_idx].0 = pawn_orient_to_local_ue2(rig, &g2, end_idx, w_end_orig);
    }

    len(sub(rig.bone_pawn(&g2, end_idx), target_pawn))
}

/// Trace `(upper, mid, end)` limb chain indices by walking parent pointers from
/// `end_idx` through `mid_idx` (`mid = parent(end)` or known knee/elbow joint)
/// up to the first non-twist/roll ancestor `upper`.
pub(super) fn limb_chain(
    rig: &Rig<'_>,
    mid_role: &str,
    end_role: &str,
) -> Option<(usize, usize, usize)> {
    let mid = find_joint(rig, mid_role)?;
    let end = find_joint(rig, end_role)?;
    // Walk up from `mid` skipping any roll/twist helper bone to find `upper`.
    let mut upper_i32 = rig.parents.get(mid).copied()?;
    for _ in 0..4 {
        if upper_i32 < 0 {
            return None;
        }
        let nm = rig
            .mesh
            .skeleton
            .bones
            .get(upper_i32 as usize)
            .map(|b| b.name.to_ascii_lowercase())
            .unwrap_or_default();
        if nm.contains("twist") || nm.contains("roll") {
            upper_i32 = rig.parents.get(upper_i32 as usize).copied().unwrap_or(-1);
        } else {
            break;
        }
    }
    if upper_i32 < 0 {
        return None;
    }
    let upper = upper_i32 as usize;
    // Verify `end` is a descendant of `mid` (handles rigs with wrist/twist/cannon bones).
    let mut cur = end;
    let mut reached_mid = false;
    for _ in 0..8 {
        if cur == mid {
            reached_mid = true;
            break;
        }
        let p = rig.parents.get(cur).copied().unwrap_or(-1);
        if p < 0 {
            break;
        }
        cur = p as usize;
    }
    reached_mid.then_some((upper, mid, end))
}

/// Convert a pawn-space translation delta `dp_pawn` into mesh-space translation.
fn pawn_delta_to_mesh(rig: &Rig<'_>, dp_pawn: V3) -> V3 {
    let unrot = qrot(qconj(rig.to_pawn.rot), dp_pawn);
    let sx = if rig.to_pawn.scale[0].abs() > 1e-6 {
        rig.to_pawn.scale[0]
    } else {
        1.0
    };
    let sy = if rig.to_pawn.scale[1].abs() > 1e-6 {
        rig.to_pawn.scale[1]
    } else {
        1.0
    };
    let sz = if rig.to_pawn.scale[2].abs() > 1e-6 {
        rig.to_pawn.scale[2]
    } else {
        1.0
    };
    [unrot[0] / sx, unrot[1] / sy, unrot[2] / sz]
}

/// Synthesize a mathematically exact seated `Vehicle_Driving` clip for
/// `subject_rig` from `stock_rig`'s `Vehicle_Driving` pose using coordinate-
/// independent two-bone IK on both arms and both legs.
///
/// Lowers the subject's pelvis to match stock's seated cockpit height, solves
/// seated leg targets relative to the pelvis (with forward/downward knee poles
/// safe for both plantigrade and digitigrade rigs), and solves arm/hand targets
/// relative to the shoulder midpoint so hands reach cleanly forward onto the
/// steering wheel instead of pulling back into the chest.
pub fn synthesize_vehicle_driving(
    subject_rig: &Rig<'_>,
    subject_idle: Option<&IrAnimSequence>,
    subj_h: f32,
    stock_rig: &Rig<'_>,
    stock_vehicle: &IrAnimSequence,
    stock_h: f32,
) -> Option<IrAnimSequence> {
    let s_pelvis = find_joint(subject_rig, "pelvis")?;
    let r_pelvis = find_joint(stock_rig, "pelvis")?;

    let mut locals = match subject_idle {
        Some(seq) => subject_rig.locals_at(seq, 0.0),
        None => subject_rig.bind_local.clone(),
    };
    let rg = stock_rig.globals_at(Some(stock_vehicle), 0.0);
    let r_pelv_pos = stock_rig.bone_pawn(&rg, r_pelvis);
    let height_ratio = (subj_h / stock_h.max(1.0)).clamp(0.5, 2.0);

    // 1. Lower the subject's root so its pelvis sits at stock's seated height
    //    above the floor (height-scaled). The vehicle attaches the pawn by its
    //    origin, so a pelvis left near standing height floats over the seat.
    let sg_init = fk(&subject_rig.parents, &locals);
    let s_pelv_init = subject_rig.bone_pawn(&sg_init, s_pelvis);
    let floor = |pts: &[V3]| pts.iter().map(|p| p[2]).fold(f32::MAX, f32::min);
    let s_floor = floor(&subject_rig.skin_pawn(&sg_init, 1));
    let r_floor = floor(&stock_rig.skin_pawn(&stock_rig.bind_global, 1));
    let seat_z = s_floor + (r_pelv_pos[2] - r_floor) * height_ratio;
    let raw_pelv_dz = (seat_z - s_pelv_init[2]).clamp(-80.0, 0.0);
    let pelv_shift_mesh = pawn_delta_to_mesh(subject_rig, [0.0, 0.0, raw_pelv_dz]);
    locals[0].1 = add(locals[0].1, pelv_shift_mesh);

    let sg0 = fk(&subject_rig.parents, &locals);
    let s_pelv_pos = subject_rig.bone_pawn(&sg0, s_pelvis);

    // Helper: map a stock joint's pelvis-relative vector into subject pawn space.
    let map_from_pelvis = |role: &str| -> Option<V3> {
        let rb = find_joint(stock_rig, role)?;
        let rel = sub(stock_rig.bone_pawn(&rg, rb), r_pelv_pos);
        Some(add(s_pelv_pos, scale(rel, height_ratio)))
    };

    // Infer subject pawn forward direction from the MIDPOINT of BOTH stock feet
    // (using only `rfoot` skews the forward axis ~22 deg right and pushes the
    // right hand backward across the chest!).
    let seat_fwd_hint = match (map_from_pelvis("lfoot"), map_from_pelvis("rfoot")) {
        (Some(lf), Some(rf)) => {
            let mid = scale(add(lf, rf), 0.5);
            let d = sub(mid, s_pelv_pos);
            normalize([d[0], d[1], 0.0]).unwrap_or([1.0, 0.0, 0.0])
        }
        _ => [1.0, 0.0, 0.0],
    };
    let side_axis = [-seat_fwd_hint[1], seat_fwd_hint[0], 0.0];

    // 2. Solve both legs symmetrically toward comfortable seated pedal targets
    //    (knees cleanly bent ~95-110 deg AND clearly below chest/hand height so
    //    hunched rigs like UT3 Krall never deep-squat into their own elbows).
    let mut solved = false;
    let mut max_knee_z = s_pelv_pos[2];
    for (knee_role, foot_role) in [("rknee", "rfoot"), ("lknee", "lfoot")] {
        if let Some((u, m, e)) = limb_chain(subject_rig, knee_role, foot_role) {
            let sg_cur = fk(&subject_rig.parents, &locals);
            let hip_pos = subject_rig.bone_pawn(&sg_cur, u);
            let knee_pos = subject_rig.bone_pawn(&sg_cur, m);
            let foot_pos = subject_rig.bone_pawn(&sg_cur, e);
            let lat_sign = if dot(sub(hip_pos, s_pelv_pos), side_axis) >= 0.0 {
                1.0
            } else {
                -1.0
            };
            let leg_len = (len(sub(knee_pos, hip_pos)) + len(sub(foot_pos, knee_pos))).max(20.0);
            // Symmetric pedal target: forward ~0.62*L, downward ~0.50*L, slight outward stance
            // so knees sit cleanly bent AND comfortably below chest/hand level even on hunched rigs.
            // Prefer the stock seated foot (height-scaled, pelvis-relative) so feet land
            // on UT2004's own pedal spot; fall back to the generic pedal target.
            let mut rel = match map_from_pelvis(foot_role) {
                Some(stock_foot) => sub(stock_foot, hip_pos),
                None => add(
                    add(
                        scale(seat_fwd_hint, 0.62 * leg_len),
                        scale(side_axis, lat_sign * (0.09 * leg_len)),
                    ),
                    [0.0, 0.0, -0.50 * leg_len],
                ),
            };
            let max_seated_reach = 0.88 * leg_len;
            let d = len(rel);
            if d > max_seated_reach {
                rel = scale(rel, max_seated_reach / d);
            }
            let foot_target = add(hip_pos, rel);
            // Bend toward the stock seated knee (direction from the hip-foot midpoint).
            let pole = match map_from_pelvis(knee_role) {
                Some(stock_knee) => sub(stock_knee, scale(add(hip_pos, foot_target), 0.5)),
                None => add(
                    add(scale(seat_fwd_hint, 14.0), scale(side_axis, lat_sign * 4.0)),
                    [0.0, 0.0, 1.0],
                ),
            };
            solve_two_bone_ik_in_place(subject_rig, &mut locals, u, m, e, foot_target, pole);
            solved = true;
            let sg_after = fk(&subject_rig.parents, &locals);
            max_knee_z = max_knee_z.max(subject_rig.bone_pawn(&sg_after, m)[2]);
        }
    }

    // 3. Solve BOTH arms to a 100% MIRROR-SYMMETRIC two-handed steering-wheel
    //    grip clearly ahead of shoulders & hunched snouts and comfortably above knees.
    let head_fwd_pelv = find_joint(subject_rig, "head")
        .map(|hb| {
            dot(
                sub(subject_rig.bone_pawn(&sg0, hb), s_pelv_pos),
                seat_fwd_hint,
            )
        })
        .unwrap_or(0.0);
    for (elbow_role, hand_role) in [("relbow", "rhand"), ("lelbow", "lhand")] {
        if let Some((u, m, e)) = limb_chain(subject_rig, elbow_role, hand_role) {
            let sg_cur = fk(&subject_rig.parents, &locals);
            let sh_pos = subject_rig.bone_pawn(&sg_cur, u);
            let el_pos = subject_rig.bone_pawn(&sg_cur, m);
            let ha_pos = subject_rig.bone_pawn(&sg_cur, e);
            let lat_sign = if dot(sub(sh_pos, s_pelv_pos), side_axis) >= 0.0 {
                1.0
            } else {
                -1.0
            };
            let arm_len = (len(sub(el_pos, sh_pos)) + len(sub(ha_pos, el_pos))).max(16.0);
            let sh_fwd = dot(sub(sh_pos, s_pelv_pos), seat_fwd_hint);
            let is_hunched = head_fwd_pelv > sh_fwd + 4.0;
            // Place both hands symmetrically on the steering wheel: clearly forward
            // of shoulders AND well ahead of hunched snouts (UT3 Krall) & below jaw height.
            let hand_fwd = if is_hunched {
                (sh_fwd + 0.88 * arm_len)
                    .max(head_fwd_pelv + 16.0)
                    .min(sh_fwd + 0.96 * arm_len)
            } else {
                (sh_fwd + 0.82 * arm_len)
                    .max(head_fwd_pelv + 12.0)
                    .min(sh_fwd + 0.94 * arm_len)
            };
            let hand_lat = (dot(sub(sh_pos, s_pelv_pos), side_axis).abs() * 0.94).max(10.5);
            let hand_z = if is_hunched {
                (sh_pos[2] - 0.26 * arm_len)
                    .max(s_pelv_pos[2] + 8.0)
                    .max(max_knee_z + 6.0)
                    .min(sh_pos[2] - 6.0)
            } else {
                (sh_pos[2] - 0.14 * arm_len)
                    .max(s_pelv_pos[2] + 10.0)
                    .max(max_knee_z + 10.0)
                    .min(sh_pos[2] - 1.5)
            };
            let mut hand_target = add(
                add(s_pelv_pos, scale(seat_fwd_hint, hand_fwd)),
                scale(side_axis, lat_sign * hand_lat),
            );
            hand_target[2] = hand_z;
            // Hunched rigs: take the stock wheel grip (height-scaled, pelvis-relative)
            // instead, only nudged far enough forward to clear the snout.
            if is_hunched {
                if let Some(stock_hand) = map_from_pelvis(hand_role) {
                    let fwd = dot(sub(stock_hand, s_pelv_pos), seat_fwd_hint);
                    let push = (head_fwd_pelv + 6.0 - fwd).max(0.0);
                    hand_target = add(stock_hand, scale(seat_fwd_hint, push));
                }
            }
            let pole = add(scale(side_axis, lat_sign * 10.0), [0.0, 0.0, -14.0]);
            // Keep bind wrist alignment along forearm (preserve_end_orient = false)
            // so hands don't droop sharply downward when arms swing forward!
            solve_two_bone_ik_opts(subject_rig, &mut locals, u, m, e, hand_target, pole, false);
            solved = true;
        }
    }
    if !solved {
        return None;
    }

    let bone_count = subject_rig.mesh.skeleton.bones.len();
    let tracks = (0..bone_count)
        .map(|b| IrBoneTrack {
            bone: b,
            times: vec![0.0],
            translations: vec![locals[b].1],
            rotations: vec![qnorm(locals[b].0)],
            scales: Vec::new(),
        })
        .collect();

    Some(IrAnimSequence {
        name: "Vehicle_Driving".into(),
        rate: 30.0,
        num_frames: 1,
        tracks,
        notifies: Vec::new(),
        curves: Vec::new(),
    })
}

// Poses span the first through last key. The final frame holds the last pose.
fn resampled_notifies(
    seq: &IrAnimSequence,
    s_last: f32,
    r_last: f32,
    stock_rate: f32,
) -> Vec<IrAnimNotify> {
    let mut notifies = seq.notifies.clone();
    if s_last > 0.0 && r_last > 0.0 {
        let length = (r_last + 1.0) / stock_rate;
        let factor = (seq.rate.max(0.001) / stock_rate) * (r_last / s_last);
        for n in &mut notifies {
            n.time = (n.time * factor).clamp(0.0, length);
        }
    }
    notifies
}

/// Put the hands, knees and feet of a seated clip (`Vehicle_Driving`) where
/// stock UT2004 has them, frame by frame.
///
/// The output has stock's frame count and rate; each frame starts from the
/// subject clip at the same fraction. Targets are stock's joint positions
/// relative to the pelvis, scaled by body height (`subj_h / stock_h`), the
/// same measure the owner's `portcheck` vehicles item uses. Each leg picks the
/// knee/foot placement (on its real bone lengths) with the smallest summed
/// distance to stock's knee and foot; each hand lands on stock's grip with the
/// elbow bent toward stock's elbow. On hunched rigs (head ahead of the
/// shoulders) a hand is only pushed forward far enough to clear the snout.
/// The pelvis may tilt (up to 18 degrees pitch, 6 roll) when that brings
/// the knees and feet closer to stock's; spine, chest and head keep the
/// subject clip's orientation.
pub fn align_vehicle_seat(
    subject_rig: &Rig<'_>,
    seq: &IrAnimSequence,
    subj_h: f32,
    stock_rig: &Rig<'_>,
    stock_seq: &IrAnimSequence,
    stock_h: f32,
) -> Option<IrAnimSequence> {
    let s_pelvis = find_joint(subject_rig, "pelvis")?;
    let r_pelvis = find_joint(stock_rig, "pelvis")?;
    let k = subj_h / stock_h.max(1.0);
    let frames = stock_seq.num_frames.max(1);
    let rate = if stock_seq.rate > 0.0 {
        stock_seq.rate
    } else {
        30.0
    };
    let r_last = (frames - 1) as f32;
    let s_last = (seq.num_frames.max(1) - 1) as f32;
    let bone_count = subject_rig.mesh.skeleton.bones.len();
    let mut tracks: Vec<IrBoneTrack> = (0..bone_count)
        .map(|b| IrBoneTrack {
            bone: b,
            times: Vec::with_capacity(frames as usize),
            translations: Vec::with_capacity(frames as usize),
            rotations: Vec::with_capacity(frames as usize),
            scales: Vec::new(),
        })
        .collect();
    let mut any = false;
    for f in 0..frames {
        let frac = if r_last > 0.0 { f as f32 / r_last } else { 0.0 };
        let mut locals = subject_rig.locals_at(seq, s_last * frac);
        let rg = stock_rig.globals_at(Some(stock_seq), r_last * frac);
        let r_pc = stock_rig.bone_pawn(&rg, r_pelvis);
        let g = fk(&subject_rig.parents, &locals);
        let pc = subject_rig.bone_pawn(&g, s_pelvis);
        let target = |role: &str| -> Option<V3> {
            let rb = find_joint(stock_rig, role)?;
            Some(add(pc, scale(sub(stock_rig.bone_pawn(&rg, rb), r_pc), k)))
        };

        let leg_roles = [("rknee", "rfoot"), ("lknee", "lfoot")];
        let solve_legs = |locals: &mut Vec<(Q, V3)>| -> bool {
            let mut hit = false;
            // Legs: search knee directions between "thigh points at stock's knee"
            // and "foot exactly on stock's foot"; keep the lowest knee + foot error.
            for (knee_role, foot_role) in [("rknee", "rfoot"), ("lknee", "lfoot")] {
                let (Some((u, m, e)), Some(kt), Some(ft)) = (
                    limb_chain(subject_rig, knee_role, foot_role),
                    target(knee_role),
                    target(foot_role),
                ) else {
                    continue;
                };
                let g = fk(&subject_rig.parents, locals);
                let h = subject_rig.bone_pawn(&g, u);
                // Digitigrade legs (UT3 Krall) have a hock between knee and foot:
                // aim the thigh straight at stock's knee, then bend knee and hock
                // so the foot lands exactly on stock's foot.
                if let Some(hock) = leg_hock(subject_rig, &g, m, e) {
                    let r = qswing(sub(subject_rig.bone_pawn(&g, m), h), sub(kt, h));
                    let w = qnorm(qmul(r, subject_rig.bone_rot_pawn(&g, u)));
                    locals[u].0 = pawn_orient_to_local_ue2(subject_rig, &g, u, w);
                    let g = fk(&subject_rig.parents, locals);
                    let kn = subject_rig.bone_pawn(&g, m);
                    let pole = sub(
                        subject_rig.bone_pawn(&g, hock),
                        scale(add(kn, subject_rig.bone_pawn(&g, e)), 0.5),
                    );
                    solve_two_bone_ik_opts(subject_rig, locals, m, hock, e, ft, pole, true);
                    hit = true;
                    continue;
                }
                let l1 = len(sub(subject_rig.bone_pawn(&g, m), h));
                let l2 = len(sub(
                    subject_rig.bone_pawn(&g, e),
                    subject_rig.bone_pawn(&g, m),
                ));
                if l1 < 1e-3 || l2 < 1e-3 {
                    continue;
                }
                // Knee when the foot is solved exactly onto `ft` (pole = stock knee).
                let mut probe = locals.clone();
                let pole = sub(kt, scale(add(h, ft), 0.5));
                solve_two_bone_ik_opts(subject_rig, &mut probe, u, m, e, ft, pole, true);
                let gp = fk(&subject_rig.parents, &probe);
                let kb = subject_rig.bone_pawn(&gp, m);
                let (Some(da), Some(db)) = (normalize(sub(kt, h)), normalize(sub(kb, h))) else {
                    continue;
                };
                let mut best: Option<(f32, V3, V3)> = None;
                for i in 0..=20 {
                    let t = i as f32 / 20.0;
                    let Some(dir) = normalize(add(scale(da, 1.0 - t), scale(db, t))) else {
                        continue;
                    };
                    let kn = add(h, scale(dir, l1));
                    let Some(sd) = normalize(sub(ft, kn)) else {
                        continue;
                    };
                    let fo = add(kn, scale(sd, l2));
                    let cost = len(sub(kn, kt)) + len(sub(fo, ft));
                    if best.is_none_or(|b| cost < b.0) {
                        best = Some((cost, kn, fo));
                    }
                }
                if let Some((_, kn, fo)) = best {
                    let pole = sub(kn, scale(add(h, fo), 0.5));
                    solve_two_bone_ik_opts(subject_rig, locals, u, m, e, fo, pole, true);
                    hit = true;
                }
            }
            hit
        };
        // Summed knee + foot distance to stock's (pelvis-relative, scaled).
        let leg_cost = |locals: &Vec<(Q, V3)>| -> f32 {
            let g = fk(&subject_rig.parents, locals);
            let mut c = 0.0;
            for (knee_role, foot_role) in leg_roles {
                if let (Some((_, m, e)), Some(kt), Some(ft)) = (
                    limb_chain(subject_rig, knee_role, foot_role),
                    target(knee_role),
                    target(foot_role),
                ) {
                    c += len(sub(subject_rig.bone_pawn(&g, m), kt))
                        + len(sub(subject_rig.bone_pawn(&g, e), ft));
                }
            }
            c
        };
        // Whole body: tilt the pelvis (pitch about the side axis, roll about
        // forward) so the hips sit where stock's legs can reach on this rig's
        // own bone lengths; the spine keeps its pawn orientation, so chest,
        // arms and head do not move with it. The untilted pose wins ties.
        let fwd = match (target("lfoot"), target("rfoot")) {
            (Some(a), Some(b)) => {
                let d = sub(scale(add(a, b), 0.5), pc);
                normalize([d[0], d[1], 0.0]).unwrap_or([1.0, 0.0, 0.0])
            }
            _ => [1.0, 0.0, 0.0],
        };
        let side = normalize(cross([0.0, 0.0, 1.0], fwd)).unwrap_or([0.0, 1.0, 0.0]);
        let base = locals.clone();
        let p_rot0 = subject_rig.bone_rot_pawn(&g, s_pelvis);
        let spine = find_joint(subject_rig, "head")
            .and_then(|h| chain_between(subject_rig, s_pelvis, h))
            .and_then(|c| c.first().copied())
            .filter(|&b| subject_rig.parents[b] == s_pelvis as i32);
        let spine_rot0 = spine.map(|b| subject_rig.bone_rot_pawn(&g, b));
        let mut best: Option<(f32, Vec<(Q, V3)>)> = None;
        let mut legs_hit = false;
        for (pitch, roll) in std::iter::once((0.0f32, 0.0f32)).chain(
            (-12..=12)
                .flat_map(|p| (-2..=2).map(move |r| (p as f32 * 1.5, r as f32 * 3.0)))
                .filter(|&(p, r)| p != 0.0 || r != 0.0),
        ) {
            let mut l = base.clone();
            if pitch != 0.0 || roll != 0.0 {
                let delta = qmul(q_axis_deg(side, pitch), q_axis_deg(fwd, roll));
                apply_orient_delta(subject_rig, &mut l, s_pelvis, p_rot0, delta);
                if let (Some(b), Some(r0)) = (spine, spine_rot0) {
                    let g = fk(&subject_rig.parents, &l);
                    l[b].0 = pawn_orient_to_local_ue2(subject_rig, &g, b, r0);
                }
            }
            legs_hit |= solve_legs(&mut l);
            let c = leg_cost(&l);
            if best.as_ref().is_none_or(|b| c < b.0 - 1e-3) {
                best = Some((c, l));
            }
        }
        if let Some((_, l)) = best {
            locals = l;
        }
        any |= legs_hit;

        // Arms: hands on stock's grip, elbows bent toward stock's elbows.
        let g = fk(&subject_rig.parents, &locals);
        let head_fwd = find_joint(subject_rig, "head")
            .map(|hb| dot(sub(subject_rig.bone_pawn(&g, hb), pc), fwd));
        for (elbow_role, hand_role) in [("relbow", "rhand"), ("lelbow", "lhand")] {
            let (Some((u, m, e)), Some(raw_ht)) = (
                limb_chain(subject_rig, elbow_role, hand_role),
                target(hand_role),
            ) else {
                continue;
            };
            let mut ht = raw_ht;
            let g = fk(&subject_rig.parents, &locals);
            let sh = subject_rig.bone_pawn(&g, u);
            let sh_fwd = dot(sub(sh, pc), fwd);
            if let Some(hf) = head_fwd.filter(|hf| *hf > sh_fwd + 4.0) {
                let push = (hf + 6.0 - dot(sub(ht, pc), fwd)).max(0.0);
                ht = add(ht, scale(fwd, push));
            }
            let arm_len = len(sub(subject_rig.bone_pawn(&g, m), sh))
                + len(sub(
                    subject_rig.bone_pawn(&g, e),
                    subject_rig.bone_pawn(&g, m),
                ));
            if arm_len > 1e-3 && len(sub(ht, sh)) < 0.65 * arm_len {
                let want = 0.72 * arm_len;
                let cur = sub(ht, sh);
                let f_proj = dot(cur, fwd);
                let perp = sub(cur, scale(fwd, f_proj));
                let p2 = dot(perp, perp);
                if want * want > p2 {
                    let new_f = (want * want - p2).sqrt();
                    ht = add(ht, scale(fwd, (new_f - f_proj).max(0.0)));
                }
            }
            // Limit horizontal drift from stock's pelvis-relative steering-wheel
            // grip so hunched rigs stay on the wheel while still clamping Z
            // below short-torso shoulders.
            let drift_xy = [ht[0] - raw_ht[0], ht[1] - raw_ht[1], 0.0];
            let max_drift = 0.025 * subj_h;
            let drift_xy_len = len(drift_xy);
            if drift_xy_len > max_drift && drift_xy_len > 1e-4 {
                let clamped = scale(drift_xy, max_drift / drift_xy_len);
                ht[0] = raw_ht[0] + clamped[0];
                ht[1] = raw_ht[1] + clamped[1];
            }
            // Keep steering-wheel hands below the driver's own shoulders both
            // before and after clavicle reach so short-torso hunched rigs
            // (Unreal II Kai) never shrug or lift arms above the head.
            ht[2] = ht[2].min(sh[2] - 2.0);
            reach_with_clavicle(subject_rig, &mut locals, u, m, e, ht);
            let g = fk(&subject_rig.parents, &locals);
            let sh = subject_rig.bone_pawn(&g, u);
            ht[2] = ht[2].min(sh[2] - 2.0);
            let elbow = target(elbow_role)
                .unwrap_or_else(|| add(scale(add(sh, ht), 0.5), [0.0, 0.0, -14.0]));
            let mut pole = sub(elbow, scale(add(sh, ht), 0.5));
            // Keep seated elbows bending downward/outward rather than flipping above
            // the shoulders on short-torso hunched rigs (Unreal II Kai).
            pole[2] = pole[2].min(-4.0);
            solve_two_bone_ik_opts(subject_rig, &mut locals, u, m, e, ht, pole, false);
            any = true;
        }

        for (b, tr) in tracks.iter_mut().enumerate() {
            tr.times.push(f as f32 / rate);
            tr.rotations.push(qnorm(locals[b].0));
            tr.translations.push(locals[b].1);
        }
    }
    if !any {
        return None;
    }
    Some(IrAnimSequence {
        name: seq.name.clone(),
        rate,
        num_frames: frames,
        tracks,
        notifies: resampled_notifies(seq, s_last, r_last, rate),
        curves: Vec::new(),
    })
}

/// Rotation of `deg` degrees about unit `axis`.
fn q_axis_deg(axis: V3, deg: f32) -> Q {
    let h = deg.to_radians() * 0.5;
    let s = h.sin();
    [axis[0] * s, axis[1] * s, axis[2] * s, h.cos()]
}

/// The hock of a digitigrade leg: the bone between `knee` and `foot` farthest
/// from the knee-foot line, if it bends the leg by more than 1 UU.
fn leg_hock(rig: &Rig<'_>, g: &[Xf], knee: usize, foot: usize) -> Option<usize> {
    let kp = rig.bone_pawn(g, knee);
    let fp = rig.bone_pawn(g, foot);
    let axis = normalize(sub(fp, kp))?;
    let mut best: Option<(f32, usize)> = None;
    let mut cur = rig.parents.get(foot).copied().unwrap_or(-1);
    while cur >= 0 && cur as usize != knee {
        let p = sub(rig.bone_pawn(g, cur as usize), kp);
        let off = len(sub(p, scale(axis, dot(p, axis))));
        if off > 1.0 && best.is_none_or(|b| off > b.0) {
            best = Some((off, cur as usize));
        }
        cur = rig.parents[cur as usize];
    }
    if cur < 0 {
        return None;
    }
    best.map(|b| b.1)
}

/// Make a clip's footing match stock's: the lowest point of the skinned body
/// (0.2th percentile vertex, every 3rd vertex) over the clip gets stock's
/// lowest value and stock's average, so both of the owner's `portcheck`
/// ground measures equal stock's. Phase-free: the clip keeps its own bob,
/// moved so its minimum sits on stock's and scaled about it so its mean lands
/// on stock's (scale clamped to 0..3). Only vertical root translation changes.
/// Returns the largest shift applied (UU).
pub fn match_stock_floor_track(
    rig: &Rig<'_>,
    seq: &mut IrAnimSequence,
    stock_rig: &Rig<'_>,
    stock_seq: &IrAnimSequence,
) -> Option<f32> {
    // Root keys interpolate linearly while the body's lowest point does not,
    // so a single pass leaves a little error between keys; three passes
    // converge the sampled minimum and mean onto stock's.
    let mut total = 0.0f32;
    for _ in 0..3 {
        total += floor_track_pass(rig, seq, stock_rig, stock_seq)?;
    }
    Some(total)
}

fn floor_track_pass(
    rig: &Rig<'_>,
    seq: &mut IrAnimSequence,
    stock_rig: &Rig<'_>,
    stock_seq: &IrAnimSequence,
) -> Option<f32> {
    use super::pose::floor_z;
    let root = (0..rig.parents.len()).find(|&i| rig.parents[i] < 0)?;
    let frames = seq.num_frames.max(1);
    let rate = seq.rate.max(0.001);
    let mut times = Vec::with_capacity(frames as usize);
    let mut rots = Vec::with_capacity(frames as usize);
    let mut trans = Vec::with_capacity(frames as usize);
    let floor_at = |r: &Rig<'_>, q: &IrAnimSequence, frame: f32| {
        floor_z(&r.skin_pawn(&r.globals_at(Some(q), frame), 1))
    };
    // Same 16 even samples portcheck takes.
    let stats = |r: &Rig<'_>, q: &IrAnimSequence| {
        let l = (q.num_frames.max(1) - 1) as f32;
        let v: Vec<f32> = (0..16)
            .map(|k| floor_at(r, q, l * k as f32 / 15.0))
            .collect();
        (
            v.iter().cloned().fold(f32::MAX, f32::min),
            v.iter().sum::<f32>() / v.len() as f32,
        )
    };
    let (smin, smean) = stats(rig, seq);
    let (rmin, rmean) = stats(stock_rig, stock_seq);
    if !(smin.is_finite() && rmin.is_finite()) {
        return None;
    }
    let k = if smean - smin > 1e-3 {
        ((rmean - rmin) / (smean - smin)).clamp(0.0, 3.0)
    } else {
        1.0
    };
    let mut max_dz = 0.0f32;
    for f in 0..frames {
        let locals = rig.locals_at(seq, f as f32);
        let g = fk(&rig.parents, &locals);
        let lo = floor_z(&rig.skin_pawn(&g, 1));
        let dz = rmin + k * (lo - smin) - lo;
        if !dz.is_finite() {
            return None;
        }
        max_dz = max_dz.max(dz.abs());
        times.push(f as f32 / rate);
        rots.push(locals[root].0);
        trans.push(add(locals[root].1, pawn_delta_to_mesh(rig, [0.0, 0.0, dz])));
    }
    seq.tracks.retain(|t| t.bone != root);
    seq.tracks.push(IrBoneTrack {
        bone: root,
        times,
        rotations: rots,
        translations: trans,
        scales: Vec::new(),
    });
    Some(max_dz)
}

/// One UT2004 gameplay attach point (`#exec MESH ATTACHNAME`) built for a port.
#[derive(Debug, Clone, PartialEq)]
pub struct StockSocket {
    /// Name UT2004 script asks for (`righthand`, `head`, `lfoot`, ...).
    pub tag: String,
    /// A body joint or a calibrated helper bone.
    pub bone: String,
    /// `ATTACHNAME` YAW/PITCH/ROLL bytes, as stock uses for this tag.
    pub rot: Option<(i32, i32, i32)>,
}

/// xPawn.HideBone scales the tagged bone and its children. A helper leaf
/// carries no vertices, so these tags must name the actual body joints.
pub(super) fn body_sockets(rig: &Rig<'_>) -> Vec<StockSocket> {
    use crate::mixer::rig::{CanonicalBone::*, RigMap};

    let skeleton = &rig.mesh.skeleton;
    let map = RigMap::build(skeleton, &HashMap::new());
    // Use exact landmarks. Falling back to a canonical ancestor could hide
    // the pelvis for a missing thigh. Spine1 sits above the leg branches.
    [
        ("head", Head),
        ("spine", Spine),
        ("lthigh", LeftThigh),
        ("rthigh", RightThigh),
        ("lfarm", LeftForearm),
        ("rfarm", RightForearm),
    ]
    .into_iter()
    .filter_map(|(tag, landmark)| {
        let joint = match landmark {
            Spine => rig.bone("Bip01 Spine1"),
            Head => find_joint(rig, "head"),
            LeftForearm => find_joint(rig, "lelbow"),
            RightForearm => find_joint(rig, "relbow"),
            _ => None,
        }
        .or_else(|| map.landmarks.get(&landmark).copied())?;
        let bone = &skeleton.bones[joint].name;
        if bone.eq_ignore_ascii_case(tag) || bone.eq_ignore_ascii_case(&format!("ut_{tag}")) {
            return None;
        }
        Some(StockSocket {
            tag: tag.into(),
            bone: bone.clone(),
            rot: None,
        })
    })
    .collect()
}

/// UT2004 weapon and effect sockets that need stock orientation.
/// (tag, stock bone, port joint role, `ATTACHNAME` yaw/pitch/roll).
type SocketRow = (
    &'static str,
    &'static str,
    &'static str,
    Option<(i32, i32, i32)>,
);

const STOCK_SOCKETS: &[SocketRow] = &[
    ("righthand", "Bone_weapon", "rhand", Some((128, 64, 64))),
    ("lfoot", "Bip01 L Foot", "lfoot", None),
    ("rfoot", "Bip01 R Foot", "rfoot", None),
    ("lshoulder", "Bip01 L Clavicle", "lclav", None),
    ("rshoulder", "Bip01 R Clavicle", "rclav", None),
];

/// Register body joints directly. Add weapon and effect tags on leaf bones
/// whose pawn-space frame at Idle_Rifle frame 0 equals the stock bone's
/// (`righthand`: placed where stock's `Bone_weapon` sits from stock's gun
/// hand, scaled by body height). Tags the port's own skeleton already
/// answers by bone name are left alone, except `righthand`, which always gets
/// a calibrated `ut_righthand` socket + `ATTACHNAME` unless `ut_righthand` is
/// already present (so structural `RightHand` or un-aliased `Bone_weapon`
/// never suppresses `TAG="righthand"`). Returns the sockets to emit.
pub fn add_stock_sockets(
    ch: &mut crate::ir::IrCharacter,
    stock_rig: &Rig<'_>,
    stock_idle: &IrAnimSequence,
    subj_h: f32,
    stock_h: f32,
) -> Vec<StockSocket> {
    let k = subj_h / stock_h.max(1.0);
    let idle = ch
        .animations
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case("Idle_Rifle"))
        .cloned();
    let mesh0 = ch.mesh.clone();
    let rig = Rig::new(&mesh0);
    let g = rig.globals_at(idle.as_ref(), 0.0);
    let rg = stock_rig.globals_at(Some(stock_idle), 0.0);
    let port_joint = |role: &str| -> Option<usize> {
        match role {
            "lclav" | "rclav" => {
                let side = &role[..1];
                let (upper, _, _) =
                    limb_chain(&rig, &format!("{side}elbow"), &format!("{side}hand"))?;
                let p = rig.parents[upper];
                (p >= 0).then_some(p as usize)
            }
            r => find_joint(&rig, r),
        }
    };
    let mut plan = Vec::new();
    for &(tag, stock_bone, role, rot) in STOCK_SOCKETS {
        let already_has = if tag == "righthand" {
            rig.bone("ut_righthand").is_some()
        } else {
            rig.bone(tag).is_some()
        };
        if already_has {
            continue;
        }
        let (Some(rb), Some(pb)) = (stock_rig.bone(stock_bone), port_joint(role)) else {
            continue;
        };
        let want_rot = stock_rig.bone_rot_pawn(&rg, rb);
        let want_pos = if tag == "righthand" {
            let Some(rh) = find_joint(stock_rig, "rhand") else {
                continue;
            };
            let off = sub(stock_rig.bone_pawn(&rg, rb), stock_rig.bone_pawn(&rg, rh));
            add(rig.bone_pawn(&g, pb), scale(off, k))
        } else {
            rig.bone_pawn(&g, pb)
        };
        plan.push((tag, pb, want_rot, want_pos, rot));
    }
    if plan.is_empty() {
        return body_sockets(&rig);
    }
    let first_new = ch.skeleton.bones.len();
    for (tag, pb, ..) in &plan {
        ch.skeleton.add_bone(crate::ir::IrBone {
            name: format!("ut_{}", tag.replace(' ', "_")),
            parent: *pb as i32,
            bind_translation: [0.0; 3],
            bind_rotation: Q_IDENTITY,
            bind_scale: [1.0; 3],
        });
    }
    ch.sync_mesh_skeleton();
    let mesh1 = ch.mesh.clone();
    let rig1 = Rig::new(&mesh1);
    let mut locals = match idle.as_ref() {
        Some(s) => rig1.locals_at(s, 0.0),
        None => rig1.bind_local.clone(),
    };
    let mut out = Vec::new();
    for (i, (tag, _, want_rot, want_pos, rot)) in plan.iter().enumerate() {
        let b = first_new + i;
        let g = fk(&rig1.parents, &locals);
        locals[b].0 = pawn_orient_to_local_ue2(&rig1, &g, b, *want_rot);
        // Translation: pawn position is affine in the local offset; solve it.
        let at = |locals: &mut Vec<(Q, V3)>, t: V3| {
            locals[b].1 = t;
            rig1.bone_pawn(&fk(&rig1.parents, locals), b)
        };
        let p0 = at(&mut locals, [0.0; 3]);
        let cols = [
            sub(at(&mut locals, [1.0, 0.0, 0.0]), p0),
            sub(at(&mut locals, [0.0, 1.0, 0.0]), p0),
            sub(at(&mut locals, [0.0, 0.0, 1.0]), p0),
        ];
        let rhs = sub(*want_pos, p0);
        let det = dot(cols[0], cross(cols[1], cols[2]));
        let t = if det.abs() > 1e-9 {
            [
                dot(rhs, cross(cols[1], cols[2])) / det,
                dot(cols[0], cross(rhs, cols[2])) / det,
                dot(cols[0], cross(cols[1], rhs)) / det,
            ]
        } else {
            [0.0; 3]
        };
        locals[b].1 = t;
        ch.skeleton.bones[b].bind_rotation = qnorm(locals[b].0);
        ch.skeleton.bones[b].bind_translation = t;
        out.push(StockSocket {
            tag: tag.to_string(),
            bone: ch.skeleton.bones[b].name.clone(),
            rot: *rot,
        });
    }
    ch.sync_mesh_skeleton();
    out.extend(body_sockets(&rig));
    out
}

/// Put both hands of a weapon-hold clip (`Idle_Rifle`, `Rifle_Aimed`, ...) where
/// stock UT2004 holds them, frame by frame.
///
/// For each frame, the matching stock frame (same fraction of the clip) gives
/// the gun hand relative to the pelvis and the support hand relative to the
/// gun hand; both are scaled by body height (`subj_h / stock_h`) and reached
/// with two-bone arm IK, keeping the elbow's bend plane and each hand's
/// orientation. This is the same measure the owner's `portcheck` weapons item
/// uses, so a port lands on stock by construction. Legs, spine and head keep
/// the source animation.
/// When `target` is out of the arm's reach (shoulder `upper`, elbow `mid`,
/// hand `end`), swing the clavicle (the shoulder's parent) just far enough
/// that the shoulder comes within reach, as a person reaches across a gun.
pub(super) fn reach_with_clavicle(
    rig: &Rig<'_>,
    locals: &mut [(Q, V3)],
    upper: usize,
    mid: usize,
    end: usize,
    target: V3,
) {
    let clav = rig.parents[upper];
    if clav < 0 {
        return;
    }
    let clav = clav as usize;
    for pass in 0..4 {
        let g = fk(&rig.parents, locals);
        let sh = rig.bone_pawn(&g, upper);
        let reach = len(sub(rig.bone_pawn(&g, mid), sh))
            + len(sub(rig.bone_pawn(&g, end), rig.bone_pawn(&g, mid)));
        let d = len(sub(target, sh));
        let short = d - reach * 0.995;
        if short <= 0.01 {
            return;
        }
        if pass == 0 {
            // On rigs without clavicles the arm can hang directly from the torso.
            let head_chain = std::iter::successors(find_joint(rig, "head"), |&i| {
                usize::try_from(*rig.parents.get(i)?).ok()
            });
            if head_chain.take(rig.parents.len()).any(|i| i == clav) {
                return;
            }
        }
        let Some(dir) = normalize(sub(target, sh)) else {
            return;
        };
        let cp = rig.bone_pawn(&g, clav);
        let want = add(sh, scale(dir, short));
        let delta = qswing(sub(sh, cp), sub(want, cp));
        let base = rig.bone_rot_pawn(&g, clav);
        apply_orient_delta(rig, locals, clav, base, delta);
    }
}

/// Keep an elbow pole on the same side of the shoulder-to-target axis from
/// frame to frame. Near a straight arm the perpendicular part shrinks and
/// can precess rapidly around the singularity (117+ degree `UpperArm` whip in
/// `Crouch_Aimed`); when near-collinear (`l < 0.05..0.25 * len(axis)`) or swinging
/// rapidly (`dot < 0.85`), hold/rate-limit from `prev` perpendicular to `axis`.
pub(super) fn hold_pole_side(pole: V3, axis: V3, prev: &mut Option<V3>) -> V3 {
    let Some(a) = normalize(axis) else {
        return pole;
    };
    let axis_l = len(axis);
    let perp = sub(pole, scale(a, dot(pole, a)));
    let l = len(perp);
    let perp_dir = (l > 1e-3 && l > 0.05 * axis_l).then(|| scale(perp, 1.0 / l));
    match (*prev, perp_dir) {
        (Some(p), Some(cur)) => {
            // Re-project previous pole orthogonal to current axis so rate
            // limiting never collapses onto the limb line.
            let p_perp = sub(p, scale(a, dot(p, a)));
            let p_dir = normalize(p_perp).unwrap_or(cur);
            let d = dot(cur, p_dir);
            let chosen = if d < 0.85 {
                // Near-collinear limbs stay pinned if flipped; clearly bent limbs
                // step gently toward `cur` instead of latching permanently.
                let bent = l >= 0.25 * axis_l.max(1e-3);
                let alpha = if !bent && d < 0.0 {
                    0.0
                } else if d < 0.0 {
                    0.15
                } else {
                    let min_a = if bent { 0.15 } else { 0.0 };
                    (l / (0.25 * axis_l.max(1.0))).clamp(min_a, 0.35)
                };
                let mut blend = add(scale(p_dir, 1.0 - alpha), scale(cur, alpha));
                if bent && d < -0.95 {
                    let side = normalize(cross(a, p_dir)).unwrap_or([0.0; 3]);
                    blend = add(blend, scale(side, 0.05));
                }
                normalize(blend).unwrap_or(p_dir)
            } else {
                cur
            };
            *prev = Some(chosen);
            scale(chosen, len(pole).max(1.0))
        }
        (Some(p), None) => {
            let p_perp = sub(p, scale(a, dot(p, a)));
            let p_dir = normalize(p_perp).unwrap_or(p);
            scale(p_dir, len(pole).max(1.0))
        }
        (None, Some(cur)) => {
            *prev = Some(cur);
            pole
        }
        (None, None) => pole,
    }
}

/// Keys per stock frame in the solved weapon-hold clips.
const HOLD_KEYS_PER_FRAME: i32 = 4;

#[allow(clippy::too_many_arguments)]
pub fn align_weapon_hold(
    subject_rig: &Rig<'_>,
    seq: &IrAnimSequence,
    subj_h: f32,
    stock_rig: &Rig<'_>,
    stock_seq: &IrAnimSequence,
    stock_h: f32,
    hand_ref: Option<(Q, Q)>,
    anchor_to_shoulders: bool,
) -> Option<IrAnimSequence> {
    let s_pelvis = find_joint(subject_rig, "pelvis")?;
    let r_pelvis = find_joint(stock_rig, "pelvis")?;
    let gun @ (gun_u, _, gun_e) = limb_chain(subject_rig, "relbow", "rhand")?;
    let support @ (sup_u, _, sup_e) = limb_chain(subject_rig, "lelbow", "lhand")?;
    let r_gun = find_joint(stock_rig, "rhand")?;
    let r_sup = find_joint(stock_rig, "lhand")?;
    let r_gun_el = find_joint(stock_rig, "relbow")?;
    let r_sup_el = find_joint(stock_rig, "lelbow")?;
    // For Unreal II (`anchor_to_shoulders = true`), hands are placed relative
    // to the shoulders (mid-point of the upper arms), not the pelvis, because
    // Unreal II bodies lean forward and pelvis-relative holds fold across
    // the chest. Non-Unreal II games keep the original pelvis anchor.
    let (r_sh_r, _, _) = limb_chain(stock_rig, "relbow", "rhand")?;
    let (r_sh_l, _, _) = limb_chain(stock_rig, "lelbow", "lhand")?;
    let k = subj_h / stock_h.max(1.0);

    // Stock's timing with HOLD_KEYS_PER_FRAME keys per stock frame: key `g`
    // plays at stock frame `g / HOLD_KEYS_PER_FRAME` (UE2 plays frame `k` at
    // `k / rate`), so every stock key is a solved key and the hands follow
    // stock's path between keys too, not this rig's own interpolation.
    // Same length in seconds; keys past stock's last frame hold its pose.
    let r_frames = stock_seq.num_frames.max(1);
    let frames = r_frames * HOLD_KEYS_PER_FRAME;
    let stock_rate = if stock_seq.rate > 0.0 {
        stock_seq.rate
    } else {
        seq.rate.max(0.001)
    };
    let rate = stock_rate * HOLD_KEYS_PER_FRAME as f32;
    let r_last = (r_frames - 1) as f32;
    let s_last = (seq.num_frames.max(1) - 1) as f32;
    let last = r_last.max(1.0);
    let bone_count = subject_rig.mesh.skeleton.bones.len();
    let mut tracks: Vec<IrBoneTrack> = (0..bone_count)
        .map(|b| IrBoneTrack {
            bone: b,
            times: Vec::with_capacity(frames as usize),
            translations: Vec::with_capacity(frames as usize),
            rotations: Vec::with_capacity(frames as usize),
            scales: Vec::new(),
        })
        .collect();
    // Last elbow pole direction per arm (gun, support), kept across frames.
    let mut prev_poles: [Option<V3>; 2] = [None, None];
    for f in 0..frames {
        let r_at = (f as f32 / HOLD_KEYS_PER_FRAME as f32).min(r_last);
        let mut locals = subject_rig.locals_at(seq, s_last * r_at / last);
        let rg = stock_rig.globals_at(Some(stock_seq), r_at);
        let r_pc = if anchor_to_shoulders {
            scale(
                add(
                    stock_rig.bone_pawn(&rg, r_sh_l),
                    stock_rig.bone_pawn(&rg, r_sh_r),
                ),
                0.5,
            )
        } else {
            stock_rig.bone_pawn(&rg, r_pelvis)
        };
        let r_gh = stock_rig.bone_pawn(&rg, r_gun);
        let r_sh = stock_rig.bone_pawn(&rg, r_sup);
        let g = fk(&subject_rig.parents, &locals);
        let pc = if anchor_to_shoulders {
            scale(
                add(
                    subject_rig.bone_pawn(&g, gun_u),
                    subject_rig.bone_pawn(&g, sup_u),
                ),
                0.5,
            )
        } else {
            subject_rig.bone_pawn(&g, s_pelvis)
        };
        let mut gun_target = add(pc, scale(sub(r_gh, r_pc), k));
        let mut elbow_shift = [0.0, 0.0, 0.0];
        if anchor_to_shoulders {
            // Keep shoulder-anchored holds within 5.5% of height of stock's
            // pelvis-relative gun grip so hunched/tall torsos still match
            // UT2004's third-person weapon silhouette.
            let r_pelv = stock_rig.bone_pawn(&rg, r_pelvis);
            let s_pelv = subject_rig.bone_pawn(&g, s_pelvis);
            let pelvis_gun = add(s_pelv, scale(sub(r_gh, r_pelv), k));
            let drift = sub(gun_target, pelvis_gun);
            let max_drift = 0.055 * subj_h;
            let drift_len = len(drift);
            if drift_len > max_drift && drift_len > 1e-4 {
                elbow_shift = scale(drift, max_drift / drift_len - 1.0);
                gun_target = add(gun_target, elbow_shift);
            }
        }
        // Elbows bend the way stock's do: pole toward the stock elbow.
        let gun_elbow = add(
            add(pc, scale(sub(stock_rig.bone_pawn(&rg, r_gun_el), r_pc), k)),
            elbow_shift,
        );
        let mut sup_elbow = add(
            add(pc, scale(sub(stock_rig.bone_pawn(&rg, r_sup_el), r_pc), k)),
            elbow_shift,
        );
        let solve_arm =
            |locals: &mut [(Q, V3)], (u, m, e), target, elbow, prev: &mut Option<V3>| {
                reach_with_clavicle(subject_rig, locals, u, m, e, target);
                let g = fk(&subject_rig.parents, locals);
                let sh = subject_rig.bone_pawn(&g, u);
                let pole = sub(elbow, scale(add(sh, target), 0.5));
                let pole = hold_pole_side(pole, sub(target, sh), prev);
                solve_two_bone_ik_opts(subject_rig, locals, u, m, e, target, pole, true)
            };
        let miss = solve_arm(&mut locals, gun, gun_target, gun_elbow, &mut prev_poles[0]);
        // Move the support grip with the gun when the gun arm falls short.
        if miss > 0.5 {
            let g = fk(&subject_rig.parents, &locals);
            let actual = subject_rig.bone_pawn(&g, gun_e);
            sup_elbow = add(sup_elbow, sub(actual, gun_target));
            gun_target = actual;
        }
        let sup_target = add(gun_target, scale(sub(r_sh, r_gh), k));
        solve_arm(
            &mut locals,
            support,
            sup_target,
            sup_elbow,
            &mut prev_poles[1],
        );
        // For Unreal II, point the support hand along stock's (wrist to
        // fingers), so it cups the gun instead of hanging limp (Aida).
        if anchor_to_shoulders {
            let child = |rig: &Rig<'_>, b: usize| {
                let kids: Vec<usize> = rig
                    .parents
                    .iter()
                    .enumerate()
                    .filter(|&(_, &p)| p == b as i32)
                    .map(|(i, _)| i)
                    .collect();
                let is_helper = |i: usize| {
                    let n = rig.mesh.skeleton.bones[i].name.to_ascii_lowercase();
                    n.contains("weapon") || n.contains("gun") || n.starts_with("ut_")
                };
                kids.iter()
                    .copied()
                    .find(|&i| {
                        let n = rig.mesh.skeleton.bones[i].name.to_ascii_lowercase();
                        !is_helper(i)
                            && (n.contains("finger")
                                || n.contains("hand")
                                || n.contains("nub")
                                || n.contains("tip"))
                    })
                    .or_else(|| kids.iter().copied().find(|&i| !is_helper(i)))
                    .or_else(|| kids.first().copied())
            };
            if let (Some(sc), Some(rc)) = (child(subject_rig, sup_e), child(stock_rig, r_sup)) {
                let g = fk(&subject_rig.parents, &locals);
                let have = sub(
                    subject_rig.bone_pawn(&g, sc),
                    subject_rig.bone_pawn(&g, sup_e),
                );
                let want = sub(
                    stock_rig.bone_pawn(&rg, rc),
                    stock_rig.bone_pawn(&rg, r_sup),
                );
                if len(have) > 1e-3 && len(want) > 1e-3 {
                    let delta = qswing(have, want);
                    apply_orient_delta(
                        subject_rig,
                        &mut locals,
                        sup_e,
                        subject_rig.bone_rot_pawn(&g, sup_e),
                        delta,
                    );
                }
            }
        }
        // Gun hand turns the way stock's does, from a shared reference pose
        // (`hand_ref` = (subject, stock) gun-hand pawn orientation at
        // Idle_Rifle frame 0), so a gun socket fixed to the hand points where
        // stock's points on every frame.
        if let Some((s_ref, r_ref)) = hand_ref {
            let g = fk(&subject_rig.parents, &locals);
            let r_now = stock_rig.bone_rot_pawn(&rg, r_gun);
            let w = qnorm(qmul(qmul(r_now, qconj(r_ref)), s_ref));
            locals[gun_e].0 = pawn_orient_to_local_ue2(subject_rig, &g, gun_e, w);
        }
        for (b, tr) in tracks.iter_mut().enumerate() {
            tr.times.push(f as f32 / rate);
            tr.rotations.push(qnorm(locals[b].0));
            tr.translations.push(locals[b].1);
        }
    }

    Some(IrAnimSequence {
        name: seq.name.clone(),
        rate,
        num_frames: frames,
        tracks,
        curves: Vec::new(),
        notifies: resampled_notifies(seq, s_last, r_last, stock_rate),
    })
}

/// Synthesize a short hit flinch (`HitF`/`HitB`/`HitL`/`HitR`) from the first
/// frame of `base`: the upper spine bends away from the hit and back over
/// `0.4 s`. Used for rigs whose source game has no hit reactions (UT3).
///
/// `dir` is the pawn-space direction the hit pushes the chest toward
/// (`HitF` = `[-1, 0, 0]`, back).
pub fn synthesize_hit_flinch(
    rig: &Rig<'_>,
    base: &IrAnimSequence,
    name: &str,
    dir: V3,
) -> Option<IrAnimSequence> {
    // Upper spine: first ancestor of the head whose name mentions "spine"
    // (or "chest": Unreal II's Neban has `NeBan Chest`, no spine bones).
    let head = find_joint(rig, "head")?;
    let mut cur = rig.parents.get(head).copied().unwrap_or(-1);
    let mut spine = None;
    for _ in 0..6 {
        if cur < 0 {
            break;
        }
        let n = rig.mesh.skeleton.bones[cur as usize]
            .name
            .to_ascii_lowercase();
        if n.contains("spine") || n.contains("chest") {
            spine = Some(cur as usize);
            break;
        }
        cur = rig.parents[cur as usize];
    }
    let spine = spine?;
    // Bend axis: up x push direction (rotating "up" toward `dir`).
    let axis = normalize(cross([0.0, 0.0, 1.0], dir))?;
    const FRAMES: i32 = 12;
    const RATE: f32 = 30.0;
    const MAX_DEG: f32 = 22.0;
    let base_locals = rig.locals_at(base, 0.0);
    let bone_count = rig.mesh.skeleton.bones.len();
    let mut tracks: Vec<IrBoneTrack> = (0..bone_count)
        .map(|b| IrBoneTrack {
            bone: b,
            times: Vec::new(),
            translations: Vec::new(),
            rotations: Vec::new(),
            scales: Vec::new(),
        })
        .collect();
    for f in 0..FRAMES {
        let t = f as f32 / (FRAMES - 1) as f32;
        // Fast hit, slower recovery.
        let w = if t < 0.25 {
            t / 0.25
        } else {
            1.0 - (t - 0.25) / 0.75
        };
        let ang = (MAX_DEG * w).to_radians();
        let (sh, ch) = (ang * 0.5).sin_cos();
        let r: Q = [axis[0] * sh, axis[1] * sh, axis[2] * sh, ch];
        let mut locals = base_locals.clone();
        let g = fk(&rig.parents, &locals);
        let w_new = qnorm(qmul(r, rig.bone_rot_pawn(&g, spine)));
        locals[spine].0 = pawn_orient_to_local_ue2(rig, &g, spine, w_new);
        for (b, tr) in tracks.iter_mut().enumerate() {
            tr.times.push(f as f32 / RATE);
            tr.rotations.push(qnorm(locals[b].0));
            tr.translations.push(locals[b].1);
        }
    }
    Some(IrAnimSequence {
        name: name.to_string(),
        rate: RATE,
        num_frames: FRAMES,
        tracks,
        notifies: Vec::new(),
        curves: Vec::new(),
    })
}

/// Ground speed of the planted foot over one locomotion cycle (UU/s): the
/// median horizontal speed of the lower foot over 32 even samples, counting
/// only samples where that foot is within 3 UU of the cycle floor. Same
/// measure as the owner's `portcheck` timing item, so stock and port compare
/// like for like.
pub fn planted_foot_speed(rig: &Rig<'_>, seq: &IrAnimSequence) -> Option<f32> {
    let (lf, rf) = (find_joint(rig, "lfoot")?, find_joint(rig, "rfoot")?);
    const N: usize = 32;
    let dur = seq.num_frames as f32 / seq.rate.max(0.001);
    if dur <= 0.0 || seq.num_frames < 2 {
        return None;
    }
    let last = (seq.num_frames - 1) as f32;
    let pos: Vec<(V3, V3)> = (0..=N)
        .map(|k| {
            let g = rig.globals_at(Some(seq), last * k as f32 / N as f32);
            (rig.bone_pawn(&g, lf), rig.bone_pawn(&g, rf))
        })
        .collect();
    let floor = pos
        .iter()
        .map(|(l, r)| l[2].min(r[2]))
        .fold(f32::MAX, f32::min);
    let dt = dur / N as f32;
    let mut speeds = Vec::new();
    for k in 0..N {
        let (l0, r0) = pos[k];
        let (l1, r1) = pos[k + 1];
        let (a0, a1) = if l0[2] <= r0[2] { (l0, l1) } else { (r0, r1) };
        if a0[2] - floor > 3.0 {
            continue;
        }
        speeds.push(((a1[0] - a0[0]).powi(2) + (a1[1] - a0[1]).powi(2)).sqrt() / dt);
    }
    if speeds.is_empty() {
        return None;
    }
    speeds.sort_by(f32::total_cmp);
    Some(speeds[speeds.len() / 2])
}

/// Mean horizontal velocity of the planted foot over a locomotion cycle in
/// pawn space (per second), with how steadily it points one way (0..=1) and
/// how many of 32 samples had a foot down. The body travels the opposite
/// way. The planted band is the lowest 15% of the feet's height range, so
/// this also works before the mesh is scaled to UT2004 units.
pub fn planted_foot_drift(rig: &Rig<'_>, seq: &IrAnimSequence) -> Option<([f32; 2], f32, usize)> {
    let (lf, rf) = (find_joint(rig, "lfoot")?, find_joint(rig, "rfoot")?);
    const N: usize = 32;
    if seq.num_frames < 4 {
        return None;
    }
    let last = (seq.num_frames - 1) as f32;
    let dur = seq.num_frames as f32 / seq.rate.max(0.001);
    let pos: Vec<(V3, V3)> = (0..=N)
        .map(|k| {
            let g = rig.globals_at(Some(seq), last * k as f32 / N as f32);
            (rig.bone_pawn(&g, lf), rig.bone_pawn(&g, rf))
        })
        .collect();
    let zs = pos.iter().flat_map(|(l, r)| [l[2], r[2]]);
    let (lo, hi) = zs.fold((f32::MAX, f32::MIN), |(a, b), z| (a.min(z), b.max(z)));
    let band = lo + (hi - lo) * 0.15;
    let dt = dur / N as f32;
    let (mut sum, mut speed, mut n) = ([0.0f32; 2], 0.0f32, 0usize);
    for k in 0..N {
        let ((l0, r0), (l1, r1)) = (pos[k], pos[k + 1]);
        let (a0, a1) = if l0[2] <= r0[2] { (l0, l1) } else { (r0, r1) };
        if a0[2] > band {
            continue;
        }
        let v = [(a1[0] - a0[0]) / dt, (a1[1] - a0[1]) / dt];
        sum = [sum[0] + v[0], sum[1] + v[1]];
        speed += v[0].hypot(v[1]);
        n += 1;
    }
    if n == 0 || speed <= 0.0 {
        return None;
    }
    let mean = [sum[0] / n as f32, sum[1] / n as f32];
    Some((mean, mean[0].hypot(mean[1]) / (speed / n as f32), n))
}

/// Which way the trunk faces over a clip, in degrees about the vertical:
/// the circular mean, over every frame, of the hip line and the shoulder
/// line (left minus right, a quarter turn on). The number carries each
/// skeleton's own offsets, so compare it with another clip of the same
/// skeleton, not across skeletons.
pub fn trunk_yaw_deg(rig: &Rig<'_>, seq: &IrAnimSequence) -> Option<f32> {
    line_yaw_deg(rig, seq, &[("lknee", "rknee"), ("lelbow", "relbow")], None)
}

/// Where the shoulders point over a clip (the line between the shoulder
/// joints), like [`trunk_yaw_deg`] for the upper body alone. A rifle stance
/// stands side-on: stock UT2004 holds its shoulders nearly along the gun.
pub fn shoulder_yaw_deg(rig: &Rig<'_>, seq: &IrAnimSequence) -> Option<f32> {
    line_yaw_deg(rig, seq, &[("lelbow", "relbow")], None)
}

/// Where the hips point over a clip (the line between the thighs), like
/// [`trunk_yaw_deg`] but for the legs alone.
pub fn hip_yaw_deg(rig: &Rig<'_>, seq: &IrAnimSequence) -> Option<f32> {
    line_yaw_deg(rig, seq, &[("lknee", "rknee")], None)
}

/// How far the hips swing over a clip, degrees from its first frame's
/// facing to the farthest frame (a step-in-place turn stays small; Unreal
/// II's turn clips swing the whole body round).
pub fn hip_swing_deg(rig: &Rig<'_>, seq: &IrAnimSequence) -> Option<f32> {
    let first = line_yaw_deg(rig, seq, &[("lknee", "rknee")], Some(0))?;
    let mut most = 0.0f32;
    for f in 1..seq.num_frames.max(1) {
        if let Some(y) = line_yaw_deg(rig, seq, &[("lknee", "rknee")], Some(f)) {
            most = most.max(((y - first + 540.0).rem_euclid(360.0) - 180.0).abs());
        }
    }
    Some(most)
}

fn line_yaw_deg(
    rig: &Rig<'_>,
    seq: &IrAnimSequence,
    pairs: &[(&str, &str)],
    only_frame: Option<i32>,
) -> Option<f32> {
    let side = |role: &str| {
        let j = find_joint(rig, role)?;
        let p = *rig.parents.get(j)?;
        (p >= 0).then_some(p as usize)
    };
    let lines: Vec<(usize, usize)> = pairs
        .iter()
        .filter_map(|(l, r)| Some((side(l)?, side(r)?)))
        .filter(|(l, r)| l != r)
        .collect();
    if lines.is_empty() {
        return None;
    }
    let (mut sx, mut sy) = (0.0f32, 0.0f32);
    let frames: Vec<i32> = match only_frame {
        Some(f) => vec![f],
        None => (0..seq.num_frames.max(1)).collect(),
    };
    for f in frames {
        let g = rig.globals_at(Some(seq), f as f32);
        for &(l, r) in &lines {
            let d = sub(rig.bone_pawn(&g, l), rig.bone_pawn(&g, r));
            let h = d[0].hypot(d[1]);
            if h > 1e-4 {
                sx += -d[1] / h;
                sy += d[0] / h;
            }
        }
    }
    (sx.hypot(sy) > 1e-3).then(|| sy.atan2(sx).to_degrees())
}

/// How much the limbs move over a clip: for the head, hands, elbows, knees
/// and feet, the diagonal of the box each sweeps relative to the pelvis,
/// summed, over the body's reach (the farthest of them from the pelvis in
/// the first frame). A held pose scores 0; a stock run about 3.
pub fn limb_sweep(rig: &Rig<'_>, seq: &IrAnimSequence) -> Option<f32> {
    let pelvis = find_joint(rig, "pelvis")?;
    let joints: Vec<usize> = [
        "head", "lhand", "rhand", "lelbow", "relbow", "lknee", "rknee", "lfoot", "rfoot",
    ]
    .iter()
    .filter_map(|r| find_joint(rig, r))
    .collect();
    if joints.len() < 5 {
        return None;
    }
    let mut lo = vec![[f32::MAX; 3]; joints.len()];
    let mut hi = vec![[f32::MIN; 3]; joints.len()];
    let mut reach = 0.0f32;
    for f in 0..seq.num_frames.max(1) {
        let g = rig.globals_at(Some(seq), f as f32);
        let pc = rig.bone_pawn(&g, pelvis);
        for (k, &j) in joints.iter().enumerate() {
            let d = sub(rig.bone_pawn(&g, j), pc);
            if f == 0 {
                reach = reach.max((d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt());
            }
            for a in 0..3 {
                lo[k][a] = lo[k][a].min(d[a]);
                hi[k][a] = hi[k][a].max(d[a]);
            }
        }
    }
    let total: f32 = lo
        .iter()
        .zip(&hi)
        .map(|(l, h)| (0..3).map(|a| (h[a] - l[a]).powi(2)).sum::<f32>().sqrt())
        .sum();
    (reach > 1e-3).then_some(total / reach)
}

/// Standing clips judged by where the whole stance faces (idles, crouch,
/// the turn-in-place steps): UT2004 swaps between them and the run every
/// time a player stops, starts or turns, so a stance facing far from stock's
/// spins the body round on each change.
pub fn is_standing_slot(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n.starts_with("idle_") || n == "crouch" || n.contains("turnl") || n.contains("turnr")
}

/// Stand a clip's upper body up like stock's: the mean direction from the
/// pelvis to the shoulders is swung onto stock's same clip, spread evenly
/// over the spine, every frame (the legs stay). Unreal II's combat idles cock
/// the hips 15-20 percent of body height out from under the shoulders, and
/// with the hands held where stock holds them the arms read as crossed.
/// Returns the swing in degrees when it was over `min_deg` and applied.
pub fn straighten_trunk(
    rig: &Rig<'_>,
    seq: &mut IrAnimSequence,
    stock_rig: &Rig<'_>,
    stock_seq: &IrAnimSequence,
    min_deg: f32,
) -> Option<f32> {
    let lean = |rig: &Rig<'_>, seq: &IrAnimSequence| -> Option<V3> {
        let p = find_joint(rig, "pelvis")?;
        let (l, _, _) = limb_chain(rig, "lelbow", "lhand")?;
        let (r, _, _) = limb_chain(rig, "relbow", "rhand")?;
        let mut acc = [0.0f32; 3];
        for f in 0..seq.num_frames.max(1) {
            let g = rig.globals_at(Some(seq), f as f32);
            let mid = scale(add(rig.bone_pawn(&g, l), rig.bone_pawn(&g, r)), 0.5);
            if let Some(d) = normalize(sub(mid, rig.bone_pawn(&g, p))) {
                acc = add(acc, d);
            }
        }
        normalize(acc)
    };
    let a = lean(rig, seq)?;
    let b = lean(stock_rig, stock_seq)?;
    let deg = dot(a, b).clamp(-1.0, 1.0).acos().to_degrees();
    if !deg.is_finite() || deg <= min_deg {
        return None;
    }
    let axis = normalize(cross(a, b))?;
    let (Some(p), Some(h)) = (find_joint(rig, "pelvis"), find_joint(rig, "head")) else {
        return None;
    };
    let spine = chain_between(rig, p, h)?;
    if spine.is_empty() {
        return None;
    }
    let step = q_axis_deg(axis, deg / spine.len() as f32);
    let n = seq.num_frames.max(1) as usize;
    let mut keys = Vec::with_capacity(n);
    for f in 0..n {
        let mut l = rig.locals_at(seq, f as f32);
        for &bn in &spine {
            let g = fk(&rig.parents, &l);
            apply_orient_delta(rig, &mut l, bn, rig.bone_rot_pawn(&g, bn), step);
        }
        keys.push(l);
    }
    let mut out = clip_from_keys(seq, &keys, rig.parents.len());
    out.notifies = seq.notifies.clone();
    *seq = out;
    Some(deg)
}

/// Turn a whole clip by `deg` about the vertical (`+` right): every root
/// bone's orientation each frame. For a stance that faces off to one side.
pub fn turn_whole_clip(rig: &Rig<'_>, seq: &mut IrAnimSequence, deg: f32) -> bool {
    if !deg.is_finite() {
        return false;
    }
    let roots: Vec<usize> = rig
        .parents
        .iter()
        .enumerate()
        .filter(|(_, &p)| p < 0)
        .map(|(i, _)| i)
        .collect();
    if roots.is_empty() {
        return false;
    }
    let q = q_axis_deg([0.0, 0.0, 1.0], deg);
    let n = seq.num_frames.max(1) as usize;
    let mut keys = Vec::with_capacity(n);
    for f in 0..n {
        let mut l = rig.locals_at(seq, f as f32);
        for &b in &roots {
            let g = fk(&rig.parents, &l);
            apply_orient_delta(rig, &mut l, b, rig.bone_rot_pawn(&g, b), q);
        }
        keys.push(l);
    }
    let mut out = clip_from_keys(seq, &keys, rig.parents.len());
    out.notifies = seq.notifies.clone();
    *seq = out;
    true
}

/// Why source clip `seq` cannot stand in the UT2004 slot it is named for,
/// judged against stock's clip of that name (`None`: it fits).
///
/// * A held pose where stock's clip moves a lot (Unreal II's dodges are two-frame
///   poses its engine blends; UT2004 plays the clip and the body freezes).
/// * A movement loop (`is_loop`) whose trunk is turned more than 35 degrees
///   from where stock's points, each measured against its own `RunF`
///   (Unreal II strafes turn the whole body and its engine twists the chest
///   back; UT2004 does not, so the gun points off to the side).
/// * A timed one-shot (`is_timed`) more than twice or under half stock's
///   length: fitting it would play it at a blur or a crawl.
#[allow(clippy::too_many_arguments)]
pub fn unfit_for_stock_slot(
    rig: &Rig<'_>,
    seq: &IrAnimSequence,
    run_f: Option<&IrAnimSequence>,
    stock_rig: &Rig<'_>,
    stock_seq: &IrAnimSequence,
    stock_run_f: Option<&IrAnimSequence>,
    is_loop: bool,
    is_timed: bool,
    unreal2_mode: bool,
) -> Option<String> {
    if let (Some(a), Some(b)) = (limb_sweep(rig, seq), limb_sweep(stock_rig, stock_seq)) {
        // Stock's aim and burst clips barely move either (under 1); a
        // dodge sweeps about 4.
        if b > 1.5 && a < 0.25 * b {
            return Some("a held pose".into());
        }
    }
    let rel =
        |a: f32, a0: f32, b: f32, b0: f32| ((a - a0) - (b - b0) + 540.0).rem_euclid(360.0) - 180.0;
    if unreal2_mode && is_standing_slot(&seq.name) {
        // A turn step that swings the hips round (Unreal II turned the body
        // with the clip; UT2004 turns the pawn itself and wants a step in
        // place), live: heavy armour's TurnL swung 40 degrees then snapped.
        if let (Some(a), Some(b)) = (hip_swing_deg(rig, seq), hip_swing_deg(stock_rig, stock_seq)) {
            if a > b + 25.0 {
                return Some(format!("swings the hips {a:.0} deg (stock {b:.0})"));
            }
        }
        let target_yaw = run_f.and_then(|r| trunk_yaw_deg(rig, r)).unwrap_or(0.0);
        if let Some(a) = trunk_yaw_deg(rig, seq) {
            let d = rel(a, 0.0, target_yaw, 0.0);
            if d.abs() > 45.0 {
                return Some(format!("stance turned {d:+.0} deg"));
            }
        }
    }
    if is_loop {
        // Check trunk yaw BEFORE leg hip yaw so Unreal II strafes with turned
        // bodies still trigger `twist_trunk_back` instead of short-circuiting.
        if let (Some(a), Some(a0), Some(b), Some(b0)) = (
            trunk_yaw_deg(rig, seq),
            run_f.and_then(|r| trunk_yaw_deg(rig, r)),
            trunk_yaw_deg(stock_rig, stock_seq),
            stock_run_f.and_then(|r| trunk_yaw_deg(stock_rig, r)),
        ) {
            let d = ((a - a0) - (b - b0) + 540.0).rem_euclid(360.0) - 180.0;
            let limit = if unreal2_mode { 25.0 } else { 35.0 };
            if d.abs() > limit {
                return Some(format!("body turned {d:+.0} deg"));
            }
        }
        if unreal2_mode {
            // Legs that run a strafe turned far from where stock's point: going
            // left to right the hips swing round 90 degrees (live: Unreal II's
            // RunL hips -50, stock's +45, RunR both +45).
            if let (Some(a), Some(b)) = (hip_yaw_deg(rig, seq), hip_yaw_deg(stock_rig, stock_seq)) {
                let d = rel(a, 0.0, b, 0.0);
                if d.abs() > 45.0 {
                    return Some(format!("legs turned {d:+.0} deg"));
                }
            }
        }
    }
    // Non-Unreal II sets still reject timed one-shots far off stock's length;
    // Unreal II keeps its own one-shots and retimes them to stock's length.
    if !unreal2_mode && is_timed && seq.num_frames > 2 && stock_seq.num_frames > 2 {
        let d = seq.num_frames as f32 / seq.rate.max(0.001);
        let rd = stock_seq.num_frames as f32 / stock_seq.rate.max(0.001);
        let k = d / rd.max(1e-3);
        if !(0.5..=2.0).contains(&k) {
            return Some(format!("{k:.1}x stock's length"));
        }
    }
    None
}

/// Turn the chest of a movement loop back by `deg` (about the vertical, `+`
/// = to the right), spread evenly over the spine from the pelvis up, every
/// frame; the legs keep their own stride. Unreal II strafes and backpedals
/// turn the whole body and its engine twists the chest back toward the aim;
/// UT2004 does not, so the port does it once in the clip. Returns false when
/// the rig has no spine to turn.
pub fn twist_trunk_back(rig: &Rig<'_>, seq: &mut IrAnimSequence, deg: f32) -> bool {
    let (Some(p), Some(h)) = (find_joint(rig, "pelvis"), find_joint(rig, "head")) else {
        return false;
    };
    let Some(spine) = chain_between(rig, p, h) else {
        return false;
    };
    if spine.is_empty() || !deg.is_finite() {
        return false;
    }
    let step = q_axis_deg([0.0, 0.0, 1.0], deg / spine.len() as f32);
    let n = seq.num_frames.max(1) as usize;
    let mut keys = Vec::with_capacity(n);
    for f in 0..n {
        let mut l = rig.locals_at(seq, f as f32);
        for &b in &spine {
            let g = fk(&rig.parents, &l);
            apply_orient_delta(rig, &mut l, b, rig.bone_rot_pawn(&g, b), step);
        }
        keys.push(l);
    }
    let nb = rig.parents.len();
    let mut out = clip_from_keys(seq, &keys, nb);
    out.notifies = seq.notifies.clone();
    *seq = out;
    true
}

/// Play `seq` `k` times faster (`k > 1` shortens it): scales the rate and every
/// key and notify time, so each frame's pose is unchanged.
pub fn retime_sequence(seq: &mut IrAnimSequence, k: f32) {
    if !(k.is_finite() && k > 0.0) {
        return;
    }
    seq.rate *= k;
    for tr in &mut seq.tracks {
        for t in &mut tr.times {
            *t /= k;
        }
    }
    for n in &mut seq.notifies {
        n.time /= k;
    }
}

/// Move a seated clip (`Vehicle_Driving`) up or down so the pelvis sits at
/// stock's seated height above the floor, scaled by body height. The vehicle
/// attaches the pawn by its origin, so a pelvis left too high floats over the
/// seat and one too low sinks through it. `subject_idle` gives the floor.
/// Returns the shift applied (UU, pawn Z).
pub fn seat_pelvis_height(
    subject_rig: &Rig<'_>,
    seq: &mut IrAnimSequence,
    subject_idle: Option<&IrAnimSequence>,
    subj_h: f32,
    stock_rig: &Rig<'_>,
    stock_seq: &IrAnimSequence,
    stock_h: f32,
) -> Option<f32> {
    let s_pelvis = find_joint(subject_rig, "pelvis")?;
    let r_pelvis = find_joint(stock_rig, "pelvis")?;
    let floor = |pts: &[V3]| pts.iter().map(|p| p[2]).fold(f32::MAX, f32::min);
    let s_floor = floor(&subject_rig.skin_pawn(&subject_rig.globals_at(subject_idle, 0.0), 1));
    let r_floor = floor(&stock_rig.skin_pawn(&stock_rig.bind_global, 1));
    let rg = stock_rig.globals_at(Some(stock_seq), 0.0);
    let ratio = (subj_h / stock_h.max(1.0)).clamp(0.5, 2.0);
    let seat_z = s_floor + (stock_rig.bone_pawn(&rg, r_pelvis)[2] - r_floor) * ratio;
    let sg = subject_rig.globals_at(Some(seq), 0.0);
    let dz = seat_z - subject_rig.bone_pawn(&sg, s_pelvis)[2];
    if dz.abs() < 0.5 {
        return Some(0.0);
    }
    let shift = pawn_delta_to_mesh(subject_rig, [0.0, 0.0, dz]);
    let root = (0..subject_rig.parents.len()).find(|&i| subject_rig.parents[i] < 0)?;
    match seq.tracks.iter_mut().find(|t| t.bone == root) {
        Some(tr) if !tr.translations.is_empty() => {
            for t in &mut tr.translations {
                *t = add(*t, shift);
            }
        }
        _ => {
            let bind = subject_rig.bind_local[root];
            seq.tracks.retain(|t| t.bone != root);
            seq.tracks.push(IrBoneTrack {
                bone: root,
                times: vec![0.0],
                rotations: vec![bind.0],
                translations: vec![add(bind.1, shift)],
                scales: Vec::new(),
            });
        }
    }
    Some(dz)
}

/// Zero-phase Gaussian smoothing of upper-body rotation/translation tracks to
/// eliminate high-frequency mocap wobble (e.g. Unreal II's >7 Hz shake) while
/// leaving leg bones strictly untouched so planted feet never slide.
///
/// `sigma_frames` controls smoothing width (`0.8..1.6` typical); `is_loop`
/// wraps the kernel circularly so looping clips never develop an endpoint seam.
pub fn smooth_upper_body_sequence(
    rig: &Rig<'_>,
    seq: &mut IrAnimSequence,
    sigma_frames: f32,
    is_loop: bool,
) -> usize {
    if sigma_frames <= 0.05 {
        return 0;
    }
    let anchored_bones: HashSet<usize> = rig
        .mesh
        .skeleton
        .bones
        .iter()
        .enumerate()
        .filter(|(i, b)| {
            if *i == 0 {
                return true;
            }
            let n = b.name.to_ascii_lowercase();
            [
                "pelvis", "hips", "hip", "thigh", "calf", "foot", "toe", "ankle", "shin", "knee",
                "leg",
            ]
            .iter()
            .any(|k| n.contains(k))
        })
        .map(|(i, _)| i)
        .collect();

    let radius = (sigma_frames * 2.5).ceil() as isize;
    let kernel: Vec<f32> = (-radius..=radius)
        .map(|k| (-0.5 * (k as f32 / sigma_frames).powi(2)).exp())
        .collect();

    let mut smoothed = 0usize;
    for tr in &mut seq.tracks {
        if anchored_bones.contains(&tr.bone) {
            continue;
        }
        let n = tr.rotations.len();
        if n >= 5 {
            let orig = tr.rotations.clone();
            for i in 0..n {
                let mut acc = [0.0f32; 4];
                let qref = orig[i];
                for (ki, &w) in kernel.iter().enumerate() {
                    let off = ki as isize - radius;
                    let idx = if is_loop {
                        (i as isize + off).rem_euclid(n as isize) as usize
                    } else {
                        (i as isize + off).clamp(0, n as isize - 1) as usize
                    };
                    let mut q = orig[idx];
                    if qdot(qref, q) < 0.0 {
                        q = [-q[0], -q[1], -q[2], -q[3]];
                    }
                    for c in 0..4 {
                        acc[c] += q[c] * w;
                    }
                }
                tr.rotations[i] = qnorm(acc);
            }
            smoothed += 1;
        }
        // Smooth root/upper-body translations gently too (skip root if 1 key).
        let tn = tr.translations.len();
        if tn >= 5 && tr.bone > 0 {
            let orig_t = tr.translations.clone();
            let wsum: f32 = kernel.iter().sum();
            for (i, dst) in tr.translations.iter_mut().enumerate() {
                let mut acc = [0.0f32; 3];
                for (ki, &w) in kernel.iter().enumerate() {
                    let off = ki as isize - radius;
                    let idx = if is_loop {
                        (i as isize + off).rem_euclid(tn as isize) as usize
                    } else {
                        (i as isize + off).clamp(0, tn as isize - 1) as usize
                    };
                    for c in 0..3 {
                        acc[c] += orig_t[idx][c] * (w / wsum);
                    }
                }
                *dst = acc;
            }
        }
    }
    smoothed
}

/// Detect real left and right foot-strike timings on a grounded locomotion clip
/// (`RunF/B/L/R`, `WalkF/B/L/R`, `CrouchF/B/L/R`) from the lowest foot-bone
/// stance troughs and emit UT2004 `PlayFootStepLeft` / `PlayFootStepRight`
/// notifies (time in seconds, like every IR notify).
pub fn detect_footstep_notifies(rig: &Rig<'_>, seq: &IrAnimSequence) -> Vec<IrAnimNotify> {
    let frames = seq.num_frames.max(0) as usize;
    if frames < 4 {
        return Vec::new();
    }
    let (Some(lf), Some(rf)) = (find_joint(rig, "lfoot"), find_joint(rig, "rfoot")) else {
        return Vec::new();
    };

    let mut lz = Vec::with_capacity(frames);
    let mut rz = Vec::with_capacity(frames);
    for f in 0..frames {
        let g = rig.globals_at(Some(seq), f as f32);
        lz.push(rig.bone_pawn(&g, lf)[2]);
        rz.push(rig.bone_pawn(&g, rf)[2]);
    }

    let find_strike = |zs: &[f32]| -> Option<f32> {
        let (min_i, min_v) = zs.iter().enumerate().min_by(|a, b| a.1.total_cmp(b.1))?;
        let max_v = zs.iter().copied().fold(f32::MIN, f32::max);
        // Require real vertical lift (> 1.5 UU) so static clips don't emit steps.
        if (max_v - *min_v) < 1.5 {
            return None;
        }
        // IR notify times are seconds.
        Some(min_i as f32 / frames as f32 * seq.num_frames as f32 / seq.rate.max(0.001))
    };

    let mut out = Vec::new();
    if let Some(t) = find_strike(&lz) {
        out.push(IrAnimNotify {
            time: t,
            function: "PlayFootStepLeft".into(),
        });
    }
    if let Some(t) = find_strike(&rz) {
        out.push(IrAnimNotify {
            time: t,
            function: "PlayFootStepRight".into(),
        });
    }
    out.sort_by(|a, b| a.time.total_cmp(&b.time));
    out
}

/// Measure planted-foot horizontal travel speed (UU/s) over a cyclic locomotion
/// sequence and retime keys and notifies together so planted feet
/// match UT2004's pawn movement speed (`440 UU/s` run, `176 UU/s` walk/crouch)
/// without sliding. Returns `(measured_speed_uu_s, applied_rate_scale)`.
pub fn match_locomotion_gait_rate(
    rig: &Rig<'_>,
    seq: &mut IrAnimSequence,
    target_speed_uu_s: f32,
) -> Option<(f32, f32)> {
    let frames = seq.num_frames.max(0) as usize;
    if frames < 4 || target_speed_uu_s <= 1.0 || !seq.rate.is_finite() || seq.rate <= 0.0 {
        return None;
    }
    let (Some(lf), Some(rf)) = (find_joint(rig, "lfoot"), find_joint(rig, "rfoot")) else {
        return None;
    };

    let rate = seq.rate.max(0.001);
    let mut lpos = Vec::with_capacity(frames);
    let mut rpos = Vec::with_capacity(frames);
    for f in 0..frames {
        let g = rig.globals_at(Some(seq), f as f32);
        lpos.push(rig.bone_pawn(&g, lf));
        rpos.push(rig.bone_pawn(&g, rf));
    }

    // Measure planted-foot speed using the exact stance-band median used by
    // `verify::check_foot_slide` (only frames where the lower foot stays within
    // 3 UU of its cycle floor), preventing over-speeding from slow transition frames.
    let lmin_z = lpos.iter().map(|p| p[2]).fold(f32::INFINITY, f32::min);
    let rmin_z = rpos.iter().map(|p| p[2]).fold(f32::INFINITY, f32::min);
    let plant_band = 3.0f32;
    let mut planted_speeds = Vec::new();
    for f in 0..frames {
        let next = (f + 1) % frames;
        let l_pl = lpos[f][2] <= lmin_z + plant_band && lpos[next][2] <= lmin_z + plant_band;
        let r_pl = rpos[f][2] <= rmin_z + plant_band && rpos[next][2] <= rmin_z + plant_band;
        let pair = if l_pl && (!r_pl || lpos[f][2] <= rpos[f][2]) {
            Some((lpos[f], lpos[next]))
        } else if r_pl {
            Some((rpos[f], rpos[next]))
        } else {
            None
        };
        if let Some((a, b)) = pair {
            let dx = b[0] - a[0];
            let dy = b[1] - a[1];
            let horiz = (dx * dx + dy * dy).sqrt() * rate;
            if horiz.is_finite() && horiz > 5.0 {
                planted_speeds.push(horiz);
            }
        }
    }
    if planted_speeds.is_empty() {
        return None;
    }
    planted_speeds.sort_by(f32::total_cmp);
    let measured = planted_speeds[planted_speeds.len() / 2];
    // Clamp rate correction to a conservative [0.55, 1.85] band so atypical
    // source clips never explode into cartoon speed.
    let factor = (target_speed_uu_s / measured).clamp(0.55, 1.85);
    if (factor - 1.0).abs() < 0.05 {
        return Some((measured, 1.0));
    }
    // Apply the actual rate change (including the 1 fps floor) to events too.
    let factor = factor.max(1.0 / seq.rate);
    retime_sequence(seq, factor);
    Some((measured, factor))
}

/// A stock UT2004 clip moved onto another skeleton, and how closely it follows.
pub struct RetargetedClip {
    pub seq: IrAnimSequence,
    /// Largest angle (degrees), over every frame, between a mapped limb or
    /// spine segment on the subject and the same segment on stock.
    pub max_segment_error_deg: f32,
}

/// Swing bone `b` (about its own origin) so the pawn-space direction from
/// `from` to `to` becomes `want`; `frac` of the way.
fn swing_bone_toward(
    rig: &Rig<'_>,
    locals: &mut [(Q, V3)],
    b: usize,
    from: usize,
    to: usize,
    want: V3,
    frac: f32,
) {
    let g = fk(&rig.parents, locals);
    let cur = sub(rig.bone_pawn(&g, to), rig.bone_pawn(&g, from));
    let q = qslerp(Q_IDENTITY, qswing(cur, want), frac.clamp(0.0, 1.0));
    let w = qnorm(qmul(q, rig.bone_rot_pawn(&g, b)));
    locals[b].0 = pawn_orient_to_local_ue2(rig, &g, b, w);
}

/// Set bone `b`'s pawn-space orientation to `stock_delta * subject_base`.
fn apply_orient_delta(rig: &Rig<'_>, locals: &mut [(Q, V3)], b: usize, base: Q, delta: Q) {
    let g = fk(&rig.parents, locals);
    locals[b].0 = pawn_orient_to_local_ue2(rig, &g, b, qnorm(qmul(delta, base)));
}

/// The spine: ancestors of `top` (exclusive) that are not `bottom` or one of
/// its ancestors, bottom first. Covers spines parented to the pelvis and
/// spines that branch from a root above it.
fn chain_between(rig: &Rig<'_>, bottom: usize, top: usize) -> Option<Vec<usize>> {
    let ancestors = |mut i: i32| {
        let mut v = Vec::new();
        while i >= 0 && v.len() < 64 {
            v.push(i as usize);
            i = rig.parents.get(i as usize).copied().unwrap_or(-1);
        }
        v
    };
    let below: HashSet<usize> = ancestors(bottom as i32).into_iter().collect();
    let mut out: Vec<usize> = ancestors(*rig.parents.get(top)?)
        .into_iter()
        .take_while(|b| !below.contains(b))
        .collect();
    out.reverse();
    Some(out)
}

/// Move stock clip `stock_seq` onto `subject_rig`, pose for pose.
///
/// Both rigs start from their own standing pose (`subject_base`, `stock_base`
/// at frame 0). Per frame: the pelvis takes stock's change of orientation and
/// its height-scaled change of position; the spine (pelvis to head), upper and
/// lower arms and legs are swung so each segment points where stock's does;
/// head, hands and feet take stock's change of orientation. Unmapped bones
/// (fingers, clavicles, extras) keep the standing pose. Different bind poses
/// and bone lengths are fine because only directions and orientation changes
/// are copied.
pub fn retarget_stock_clip(
    subject_rig: &Rig<'_>,
    subject_base: Option<&IrAnimSequence>,
    subj_h: f32,
    stock_rig: &Rig<'_>,
    stock_base: Option<&IrAnimSequence>,
    stock_seq: &IrAnimSequence,
    stock_h: f32,
) -> Option<RetargetedClip> {
    let sp = find_joint(subject_rig, "pelvis")?;
    let rp = find_joint(stock_rig, "pelvis")?;
    let sh = find_joint(subject_rig, "head")?;
    let rh = find_joint(stock_rig, "head")?;
    let spine = chain_between(subject_rig, sp, sh)?;
    type Chain = (usize, usize, usize);
    let limbs: Vec<(Chain, Chain)> = [
        ("lelbow", "lhand"),
        ("relbow", "rhand"),
        ("lknee", "lfoot"),
        ("rknee", "rfoot"),
    ]
    .iter()
    .filter_map(|(m, e)| Some((limb_chain(subject_rig, m, e)?, limb_chain(stock_rig, m, e)?)))
    .collect();
    if limbs.len() < 4 {
        return None;
    }
    let ratio = (subj_h / stock_h.max(1.0)).clamp(0.25, 4.0);
    let s_locals0 = match subject_base {
        Some(s) => subject_rig.locals_at(s, 0.0),
        None => subject_rig.bind_local.clone(),
    };
    let s0 = fk(&subject_rig.parents, &s_locals0);
    let r0 = stock_rig.globals_at(stock_base, 0.0);
    let rot0 = |rig: &Rig<'_>, g: &[Xf], b: usize| rig.bone_rot_pawn(g, b);
    let ends: Vec<(usize, usize)> = std::iter::once((sh, rh))
        .chain(limbs.iter().map(|(s, r)| (s.2, r.2)))
        .collect();

    let n = stock_seq.num_frames.max(1) as usize;
    let nb = s_locals0.len();
    let mut keys: Vec<Vec<(Q, V3)>> = Vec::with_capacity(n);
    let mut max_err = 0.0f32;
    for f in 0..n {
        let rg = stock_rig.globals_at(Some(stock_seq), f as f32);
        let r_dir =
            |a: usize, b: usize| sub(stock_rig.bone_pawn(&rg, b), stock_rig.bone_pawn(&rg, a));
        let delta = |b: usize| {
            qnorm(qmul(
                rot0(stock_rig, &rg, b),
                qconj(rot0(stock_rig, &r0, b)),
            ))
        };
        let mut l = s_locals0.clone();

        // Pelvis orientation and position.
        apply_orient_delta(
            subject_rig,
            &mut l,
            sp,
            rot0(subject_rig, &s0, sp),
            delta(rp),
        );
        let g = fk(&subject_rig.parents, &l);
        let want = add(
            subject_rig.bone_pawn(&s0, sp),
            scale(
                sub(stock_rig.bone_pawn(&rg, rp), stock_rig.bone_pawn(&r0, rp)),
                ratio,
            ),
        );
        let d = sub(want, subject_rig.bone_pawn(&g, sp));
        l[0].1 = add(l[0].1, pawn_delta_to_mesh(subject_rig, d));

        // Spine: share the pelvis-to-head swing over the spine bones.
        // The spine turns with the pelvis first (some rigs, e.g. UC2's
        // `nf_b_spine01`, hang the spine off the root instead of the pelvis).
        if let Some(&b0) = spine.first() {
            apply_orient_delta(
                subject_rig,
                &mut l,
                b0,
                rot0(subject_rig, &s0, b0),
                delta(rp),
            );
        }
        // Each bone turns about its own origin, not the pelvis, so a few
        // passes converge on the stock direction.
        let k = spine.len();
        for _ in 0..8 {
            for (i, &b) in spine.iter().enumerate() {
                swing_bone_toward(
                    subject_rig,
                    &mut l,
                    b,
                    sp,
                    sh,
                    r_dir(rp, rh),
                    1.0 / (k - i) as f32,
                );
            }
        }
        // Limbs: upper then lower segment.
        for &((su, sm, se), (ru, rm, re)) in &limbs {
            swing_bone_toward(subject_rig, &mut l, su, su, sm, r_dir(ru, rm), 1.0);
            swing_bone_toward(subject_rig, &mut l, sm, sm, se, r_dir(rm, re), 1.0);
        }
        // Head, hands, feet orientation.
        for &(s, r) in &ends {
            apply_orient_delta(subject_rig, &mut l, s, rot0(subject_rig, &s0, s), delta(r));
        }

        // Measure: every mapped segment's direction against stock.
        let g = fk(&subject_rig.parents, &l);
        let s_dir =
            |a: usize, b: usize| sub(subject_rig.bone_pawn(&g, b), subject_rig.bone_pawn(&g, a));
        let mut segs = vec![(s_dir(sp, sh), r_dir(rp, rh))];
        for &((su, sm, se), (ru, rm, re)) in &limbs {
            segs.push((s_dir(su, sm), r_dir(ru, rm)));
            segs.push((s_dir(sm, se), r_dir(rm, re)));
        }
        for (a, b) in segs {
            max_err = max_err.max(qangle_deg(Q_IDENTITY, qswing(a, b)));
        }
        keys.push(l);
    }

    Some(RetargetedClip {
        seq: clip_from_keys(stock_seq, &keys, nb),
        max_segment_error_deg: max_err,
    })
}

/// One clip from per-frame local keys, on `stock_seq`'s frames, rate and
/// notifies (same frames as stock, so its footstep and sound events fit).
pub(super) fn clip_from_keys(
    stock_seq: &IrAnimSequence,
    keys: &[Vec<(Q, V3)>],
    nb: usize,
) -> IrAnimSequence {
    let n = keys.len();
    let rate = stock_seq.rate.max(0.001);
    let mut seq = IrAnimSequence::new(stock_seq.name.clone());
    seq.rate = stock_seq.rate;
    seq.num_frames = n as i32;
    seq.tracks = (0..nb)
        .map(|b| IrBoneTrack {
            bone: b,
            times: (0..n).map(|f| f as f32 / rate).collect(),
            scales: Vec::new(),
            // Keep each key on the same hemisphere as the previous one.
            rotations: keys
                .iter()
                .scan(None::<Q>, |prev, k| {
                    let mut q = k[b].0;
                    if prev.is_some_and(|p| qdot(p, q) < 0.0) {
                        q = [-q[0], -q[1], -q[2], -q[3]];
                    }
                    *prev = Some(q);
                    Some(q)
                })
                .collect(),
            translations: keys.iter().map(|k| k[b].1).collect(),
        })
        .collect();
    seq.notifies = stock_seq.notifies.clone();
    seq
}

/// Bones two rigs share by name (case-insensitive), subject index -> stock
/// index. Toes are left out: their rest frames differ most between bodies
/// (Unreal II's digitigrade Tosc).
pub fn shared_bones(subject_rig: &Rig<'_>, stock_rig: &Rig<'_>) -> Vec<(usize, usize)> {
    let stock: HashMap<String, usize> = stock_rig
        .mesh
        .skeleton
        .bones
        .iter()
        .enumerate()
        .map(|(i, b)| (b.name.to_ascii_lowercase(), i))
        .collect();
    subject_rig
        .mesh
        .skeleton
        .bones
        .iter()
        .enumerate()
        .filter_map(|(i, b)| {
            let n = b.name.to_ascii_lowercase();
            (!n.contains("toe")).then(|| stock.get(&n).map(|&j| (i, j)))?
        })
        .collect()
}

/// Move stock clip `stock_seq` onto a body that shares stock's bone names but
/// not its shape (Unreal II's Kai and Tosc: Biped skeletons on hunched,
/// long-armed or digitigrade bodies). Each shared bone takes stock's change
/// of world orientation from its standing pose, applied on top of the
/// subject's own standing pose; the pelvis moves by stock's height-scaled
/// change. Bones stock lacks keep their standing pose. Unlike
/// [`retarget_stock_clip`], segments are not swung to point where stock's
/// do, so a body keeps its own proportions and posture.
pub fn retarget_stock_clip_delta(
    subject_rig: &Rig<'_>,
    subject_base: Option<&IrAnimSequence>,
    subj_h: f32,
    stock_rig: &Rig<'_>,
    stock_base: Option<&IrAnimSequence>,
    stock_seq: &IrAnimSequence,
    stock_h: f32,
) -> Option<RetargetedClip> {
    delta_retarget(
        subject_rig,
        subject_base,
        stock_rig,
        stock_base,
        stock_seq,
        DeltaMode::Full((subj_h / stock_h.max(1.0)).clamp(0.25, 4.0)),
    )
}

/// [`retarget_stock_clip_delta`] for limbs only: pelvis, spine, neck and
/// head keep the standing pose and the body does not move. Stock's seat
/// leans the torso back, which tips a hunched body over; with this its arms
/// and legs take the seated pose and the torso stays upright (lower it onto
/// the seat afterwards).
pub fn retarget_stock_limbs_delta(
    subject_rig: &Rig<'_>,
    subject_base: Option<&IrAnimSequence>,
    _subj_h: f32,
    stock_rig: &Rig<'_>,
    stock_base: Option<&IrAnimSequence>,
    stock_seq: &IrAnimSequence,
    _stock_h: f32,
) -> Option<RetargetedClip> {
    delta_retarget(
        subject_rig,
        subject_base,
        stock_rig,
        stock_base,
        stock_seq,
        DeltaMode::Limbs,
    )
}

/// Degrees `stock`'s left-right line (the parents of `l_role` and `r_role`)
/// faces to the right of `subject`'s, both in standing poses `sg` / `rg`
/// (wrapped to -180..180; 0 when either line is missing).
fn standing_turn_deg(
    subject: &Rig<'_>,
    sg: &[Xf],
    stock: &Rig<'_>,
    rg: &[Xf],
    l_role: &str,
    r_role: &str,
) -> f32 {
    let face = |rig: &Rig<'_>, g: &[Xf]| -> Option<f32> {
        let side = |role: &str| {
            let p = *rig.parents.get(find_joint(rig, role)?)?;
            (p >= 0).then_some(p as usize)
        };
        let (l, r) = (side(l_role)?, side(r_role)?);
        let d = sub(rig.bone_pawn(g, l), rig.bone_pawn(g, r));
        (d[0].hypot(d[1]) > 1e-4).then(|| d[0].atan2(-d[1]).to_degrees())
    };
    match (face(subject, sg), face(stock, rg)) {
        (Some(a), Some(b)) => {
            let mut t = b - a;
            while t > 180.0 {
                t -= 360.0;
            }
            while t <= -180.0 {
                t += 360.0;
            }
            t
        }
        _ => 0.0,
    }
}

#[derive(PartialEq)]
pub(super) enum DeltaMode {
    Full(f32),
    Limbs,
    /// Copy stock motion relative to the standing pose, without posture corrections.
    MissingSlot,
}

pub(super) fn delta_retarget(
    subject_rig: &Rig<'_>,
    subject_base: Option<&IrAnimSequence>,
    stock_rig: &Rig<'_>,
    stock_base: Option<&IrAnimSequence>,
    stock_seq: &IrAnimSequence,
    mode: DeltaMode,
) -> Option<RetargetedClip> {
    let limbs_only = mode == DeltaMode::Limbs;
    let sp = find_joint(subject_rig, "pelvis")?;
    let rp = find_joint(stock_rig, "pelvis")?;
    let mut pairs = shared_bones(subject_rig, stock_rig);
    if limbs_only {
        let names = &subject_rig.mesh.skeleton.bones;
        pairs.retain(|&(i, _)| {
            let n = names[i].name.to_ascii_lowercase();
            [" l ", " r "].iter().any(|s| n.contains(s))
        });
    }
    if pairs.len() < 10 {
        return None;
    }
    // Parents before children.
    let depth = |mut i: i32| {
        let mut d = 0;
        while i >= 0 && d < 256 {
            i = subject_rig.parents.get(i as usize).copied().unwrap_or(-1);
            d += 1;
        }
        d
    };
    pairs.sort_by_key(|&(i, _)| depth(i as i32));
    let ratio = match mode {
        DeltaMode::MissingSlot => 1.0, // already calibrated to the same pawn height
        DeltaMode::Limbs => 0.0,
        DeltaMode::Full(ratio) => ratio,
    };
    let s_locals0 = match subject_base {
        Some(s) => subject_rig.locals_at(s, 0.0),
        None => subject_rig.bind_local.clone(),
    };
    let s0 = fk(&subject_rig.parents, &s_locals0);
    let r0 = stock_rig.globals_at(stock_base, 0.0);
    // Stock's change is taken from its standing pose, which stands bladed
    // (hips about 26 and shoulders about 60 degrees right of the run). A
    // standing pose bladed another way (Unreal II heavy armour and Skaarj
    // stand turned left) would carry its own turn into every clip, so the
    // standing pose is first turned to face like stock's: hips and legs by
    // the hip line's difference, the rest by the shoulder line's.
    let (turn_hips, turn_top) = if !matches!(mode, DeltaMode::Full(_)) {
        (0.0, 0.0)
    } else {
        (
            standing_turn_deg(subject_rig, &s0, stock_rig, &r0, "lknee", "rknee"),
            standing_turn_deg(subject_rig, &s0, stock_rig, &r0, "lelbow", "relbow"),
        )
    };
    if std::env::var_os("UNREALIZER_DEBUG_TURN").is_some() {
        let nm = |rig: &Rig<'_>, r: &str| {
            find_joint(rig, r)
                .and_then(|j| rig.parents.get(j).copied())
                .filter(|p| *p >= 0)
                .map(|p| rig.mesh.skeleton.bones[p as usize].name.clone())
        };
        eprintln!(
            "turn {} hips {turn_hips:.1} top {turn_top:.1} subj {:?}/{:?} stock {:?}/{:?}",
            stock_seq.name,
            nm(subject_rig, "lknee"),
            nm(subject_rig, "lelbow"),
            nm(stock_rig, "lknee"),
            nm(stock_rig, "lelbow")
        );
    }
    let lower: HashSet<usize> = {
        // The pelvis, the legs and every bone the hips hang from (Unreal
        // II's thighs hang from the root, not the pelvis).
        let mut set = HashSet::new();
        let up = |mut c: i32, set: &mut HashSet<usize>| {
            while c >= 0 {
                set.insert(c as usize);
                c = subject_rig.parents.get(c as usize).copied().unwrap_or(-1);
            }
        };
        up(sp as i32, &mut set);
        for role in ["lknee", "rknee"] {
            if let Some(k) = find_joint(subject_rig, role) {
                let thigh = subject_rig.parents.get(k).copied().unwrap_or(-1);
                up(thigh, &mut set);
                for b in 0..subject_rig.parents.len() {
                    let mut c = b as i32;
                    while c >= 0 {
                        if c == thigh {
                            set.insert(b);
                            break;
                        }
                        c = subject_rig.parents.get(c as usize).copied().unwrap_or(-1);
                    }
                }
            }
        }
        set
    };
    let base_rot = |i: usize| {
        let t = if lower.contains(&i) {
            turn_hips
        } else {
            turn_top
        };
        let b = subject_rig.bone_rot_pawn(&s0, i);
        if t.abs() < 0.5 {
            b
        } else {
            qnorm(qmul(q_axis_deg([0.0, 0.0, 1.0], t), b))
        }
    };
    // When a non-human/digitigrade skeleton's `Idle_Rest` arms do not hold a
    // rifle like stock UT2004's `Idle_Rest` (e.g. Unreal II's Kai and Tosc,
    // whose right arm hangs down and left arm is raised/crooked), adding stock
    // arm deltas onto `Idle_Rest` shoots the left arm overhead on jumps/dodges
    // and drops the right arm to the knees on runs. Keep delta retargeting on
    // the torso and digitigrade legs, and swing the upper/lower arm segments
    // directly toward stock's pawn-space arm directions instead.
    type Chain = (usize, usize, usize);
    let arm_chains: Vec<(Chain, Chain)> = if matches!(mode, DeltaMode::Full(_)) {
        [("lelbow", "lhand"), ("relbow", "rhand")]
            .iter()
            .filter_map(|(m, e)| {
                Some((limb_chain(subject_rig, m, e)?, limb_chain(stock_rig, m, e)?))
            })
            .collect()
    } else {
        Vec::new()
    };
    let swing_arms = arm_chains.len() == 2 && {
        let q_top = q_axis_deg([0.0, 0.0, 1.0], turn_top);
        arm_chains.iter().any(|&((su, sm, se), (ru, rm, re))| {
            let s_ua = qrot(
                q_top,
                sub(
                    subject_rig.bone_pawn(&s0, sm),
                    subject_rig.bone_pawn(&s0, su),
                ),
            );
            let r_ua = sub(stock_rig.bone_pawn(&r0, rm), stock_rig.bone_pawn(&r0, ru));
            let s_fa = qrot(
                q_top,
                sub(
                    subject_rig.bone_pawn(&s0, se),
                    subject_rig.bone_pawn(&s0, sm),
                ),
            );
            let r_fa = sub(stock_rig.bone_pawn(&r0, re), stock_rig.bone_pawn(&r0, rm));
            qangle_deg(Q_IDENTITY, qswing(s_ua, r_ua)) > 55.0
                || qangle_deg(Q_IDENTITY, qswing(s_fa, r_fa)) > 55.0
        })
    };
    let arm_skip: HashSet<usize> = if swing_arms {
        // Skip upper arms and all their descendants (twist/roll helpers,
        // forearms, hands, fingers) in the delta loop so they ride cleanly in
        // local space with the swung upper/forearm instead of snapping back to
        // their divergent `Idle_Rest` pawn-space orientation.
        let mut set: HashSet<usize> = arm_chains.iter().map(|&((su, _, _), _)| su).collect();
        for idx in 0..subject_rig.parents.len() {
            let mut cur = idx;
            while subject_rig.parents[cur] >= 0 {
                let p = subject_rig.parents[cur] as usize;
                if set.contains(&p) {
                    set.insert(idx);
                    break;
                }
                cur = p;
            }
        }
        set
    } else {
        HashSet::new()
    };
    let n = stock_seq.num_frames.max(1) as usize;
    let nb = s_locals0.len();
    let mut keys = Vec::with_capacity(n);
    for f in 0..n {
        let rg = stock_rig.globals_at(Some(stock_seq), f as f32);
        let mut l = s_locals0.clone();
        for &(i, j) in &pairs {
            if arm_skip.contains(&i) {
                continue;
            }
            let delta = qnorm(qmul(
                stock_rig.bone_rot_pawn(&rg, j),
                qconj(stock_rig.bone_rot_pawn(&r0, j)),
            ));
            apply_orient_delta(subject_rig, &mut l, i, base_rot(i), delta);
        }
        if swing_arms {
            let r_dir =
                |a: usize, b: usize| sub(stock_rig.bone_pawn(&rg, b), stock_rig.bone_pawn(&rg, a));
            for &((su, sm, se), (ru, rm, re)) in &arm_chains {
                swing_bone_toward(subject_rig, &mut l, su, su, sm, r_dir(ru, rm), 1.0);
                swing_bone_toward(subject_rig, &mut l, sm, sm, se, r_dir(rm, re), 1.0);
            }
        }
        let g = fk(&subject_rig.parents, &l);
        let want = add(
            subject_rig.bone_pawn(&s0, sp),
            scale(
                sub(stock_rig.bone_pawn(&rg, rp), stock_rig.bone_pawn(&r0, rp)),
                ratio,
            ),
        );
        let d = sub(want, subject_rig.bone_pawn(&g, sp));
        l[0].1 = add(l[0].1, pawn_delta_to_mesh(subject_rig, d));
        keys.push(l);
    }
    Some(RetargetedClip {
        seq: clip_from_keys(stock_seq, &keys, nb),
        max_segment_error_deg: 0.0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{IrBone, IrSkeletalMesh};

    #[test]
    fn hold_pole_side_stays_continuous_near_collinear_frames() {
        let axis = [1.0, 0.0, 0.0];
        let mut prev = None;
        // Elbow out to +Y.
        let p0 = hold_pole_side([0.0, 5.0, 0.0], axis, &mut prev);
        assert_eq!(p0, [0.0, 5.0, 0.0]);
        // Nearly straight arm: perpendicular part vanishes.
        let p1 = hold_pole_side([3.0, 0.0, 0.0], axis, &mut prev);
        assert!(p1[1] > 0.0);
        // Pole flips to -Y: must stay on the +Y side.
        let p2 = hold_pole_side([0.0, -4.0, 0.0], axis, &mut prev);
        assert!(p2[1] > 0.0);
        // A same-side pole passes through untouched.
        let p3 = hold_pole_side([0.0, 2.0, 1.0], axis, &mut prev);
        assert_eq!(p3, [0.0, 2.0, 1.0]);
    }

    #[test]
    fn hold_pole_side_tracks_sustained_bent_swing_without_latching() {
        let axis = [1.0, 0.0, 0.0];
        let mut prev = None;
        let _ = hold_pole_side([0.0, 5.0, 0.0], axis, &mut prev);
        let mut out = [0.0; 3];
        for _ in 0..20 {
            out = hold_pole_side([0.0, -5.0, 0.0], axis, &mut prev);
        }
        assert!(
            out[1] < -2.0,
            "sustained bent >90 deg swing should recover, got {out:?}"
        );
    }

    fn make_two_bone_arm_mesh() -> IrSkeletalMesh {
        let mut m = IrSkeletalMesh::new("ArmTest");
        // Bone 0: Pelvis at origin
        m.skeleton.bones.push(IrBone {
            name: "Bip01 Pelvis".into(),
            parent: -1,
            bind_translation: [0.0, 0.0, 50.0],
            bind_rotation: Q_IDENTITY,
            bind_scale: [1.0; 3],
        });
        // Bone 1: UpperArm at (0, 10, 20)
        m.skeleton.bones.push(IrBone {
            name: "Bip01 R UpperArm".into(),
            parent: 0,
            bind_translation: [0.0, 10.0, 20.0],
            bind_rotation: Q_IDENTITY,
            bind_scale: [1.0; 3],
        });
        // Bone 2: Forearm +15 along +X
        m.skeleton.bones.push(IrBone {
            name: "Bip01 R Forearm".into(),
            parent: 1,
            bind_translation: [15.0, 0.0, 0.0],
            bind_rotation: Q_IDENTITY,
            bind_scale: [1.0; 3],
        });
        // Bone 3: Hand +15 along +X
        m.skeleton.bones.push(IrBone {
            name: "Bip01 R Hand".into(),
            parent: 2,
            bind_translation: [15.0, 0.0, 0.0],
            bind_rotation: Q_IDENTITY,
            bind_scale: [1.0; 3],
        });
        m
    }

    #[test]
    fn two_bone_ik_hits_reachable_target_and_preserves_end_orientation() {
        let mesh = make_two_bone_arm_mesh();
        let rig = Rig::new(&mesh);
        let mut locals = rig.bind_local.clone();
        let orig_hand_rot = rig.bone_rot_pawn(&rig.bind_global, 3);
        // Shoulder sits at (0, 10, 70); arm reach is 30 UU. Put target 20 UU forward-down.
        let target = [16.0, 14.0, 58.0];
        let err = solve_two_bone_ik_in_place(&rig, &mut locals, 1, 2, 3, target, [0.0, 1.0, -1.0]);
        assert!(err < 1e-2, "IK error too large: {err}");
        let g = fk(&rig.parents, &locals);
        let end_p = rig.bone_pawn(&g, 3);
        assert!(len(sub(end_p, target)) < 1e-2, "got {end_p:?}");
        // End effector must keep its original world orientation (no unwanted wrist/ankle twist).
        assert!(super::super::pose::qangle_deg(rig.bone_rot_pawn(&g, 3), orig_hand_rot) < 1e-2);
    }

    #[test]
    fn stock_gun_socket_copies_stock_bone_weapon_frame() {
        let subject = make_two_bone_arm_mesh();
        let mut stock = make_two_bone_arm_mesh();
        stock.skeleton.bones[2].bind_rotation = q_axis_deg([0.0, 0.0, 1.0], 30.0);
        stock.skeleton.bones.push(IrBone {
            name: "Bone_weapon".into(),
            parent: 3,
            bind_translation: [4.0, -2.0, 3.0],
            bind_rotation: q_axis_deg([1.0, 0.0, 0.0], 50.0),
            bind_scale: [1.0; 3],
        });
        let mut ch = crate::ir::IrCharacter {
            name: "Subject".into(),
            skeleton: subject.skeleton.clone(),
            mesh: subject,
            animations: Vec::new(),
            external_animation: None,
            source: None,
        };
        let idle = IrAnimSequence {
            name: "Idle_Rifle".into(),
            rate: 30.0,
            num_frames: 1,
            tracks: Vec::new(),
            notifies: Vec::new(),
            curves: Vec::new(),
        };
        let stock_rig = Rig::new(&stock);
        let sockets = add_stock_sockets(&mut ch, &stock_rig, &idle, 2.0, 1.0);
        // Gun socket plus `rfarm` (the forearm exists on both rigs).
        let tags: Vec<&str> = sockets.iter().map(|s| s.tag.as_str()).collect();
        assert_eq!(tags, ["righthand", "rfarm"]);
        assert_eq!(sockets[0].rot, Some((128, 64, 64)));
        assert_eq!(sockets[1].bone, "Bip01 R Forearm");
        assert_eq!(ch.skeleton.bones.len(), 5, "only the gun needs a helper");
        let rig = Rig::new(&ch.mesh);
        let b = rig.bone(&sockets[0].bone).unwrap();
        let g = rig.bind_global.clone();
        let rg = stock_rig.bind_global.clone();
        let want_rot = stock_rig.bone_rot_pawn(&rg, 4);
        assert!(super::super::pose::qangle_deg(rig.bone_rot_pawn(&g, b), want_rot) < 1e-2);
        let off = sub(stock_rig.bone_pawn(&rg, 4), stock_rig.bone_pawn(&rg, 3));
        let want_pos = add(rig.bone_pawn(&g, 3), scale(off, 2.0));
        assert!(len(sub(rig.bone_pawn(&g, b), want_pos)) < 1e-3);
    }

    #[test]
    fn body_tags_follow_mapped_joints_without_a_stock_pose() {
        let mut mesh = IrSkeletalMesh::new("Mapped");
        for (name, parent) in [
            ("b_Hips", -1),
            ("b_Spine", 0),
            ("b_Head", 1),
            ("b_LeftLegUpper", 0),
            ("b_RightForeArm", 1),
        ] {
            mesh.skeleton.add_bone(IrBone::new(name, parent));
        }
        let sockets = body_sockets(&Rig::new(&mesh));
        let tags: HashMap<_, _> = sockets
            .iter()
            .map(|s| (s.tag.as_str(), s.bone.as_str()))
            .collect();
        assert_eq!(
            tags,
            HashMap::from([
                ("spine", "b_Spine"),
                ("head", "b_Head"),
                ("lthigh", "b_LeftLegUpper"),
                ("rfarm", "b_RightForeArm"),
            ])
        );
    }

    #[test]
    fn righthand_leaf_added_unless_ut_righthand_exists() {
        let leaf = |name: &str| IrBone {
            name: name.into(),
            parent: 3,
            bind_translation: [1.0, 0.0, 0.0],
            bind_rotation: Q_IDENTITY,
            bind_scale: [1.0; 3],
        };
        let mut stock = make_two_bone_arm_mesh();
        stock.skeleton.bones.push(leaf("Bone_weapon"));
        let stock_rig = Rig::new(&stock);
        let idle = IrAnimSequence {
            name: "Idle_Rifle".into(),
            rate: 30.0,
            num_frames: 1,
            tracks: Vec::new(),
            notifies: Vec::new(),
            curves: Vec::new(),
        };
        let run = |extra: &str| {
            let mut subject = make_two_bone_arm_mesh();
            subject.skeleton.bones.push(leaf(extra));
            let mut ch = crate::ir::IrCharacter {
                name: "Subject".into(),
                skeleton: subject.skeleton.clone(),
                mesh: subject,
                animations: Vec::new(),
                external_animation: None,
                source: None,
            };
            add_stock_sockets(&mut ch, &stock_rig, &idle, 1.0, 1.0)
        };
        // Both structural `RightHand` and un-aliased `Bone_weapon` still emit calibrated `ut_righthand`.
        for extra in ["RightHand", "Bone_weapon"] {
            let sockets = run(extra);
            let rh = sockets.iter().find(|s| s.tag == "righthand").unwrap();
            assert_eq!(rh.bone, "ut_righthand", "for extra={extra}");
        }
        // Only an existing `ut_righthand` leaf suppresses adding a duplicate socket.
        assert!(run("ut_righthand").iter().all(|s| s.tag != "righthand"));
    }

    #[test]
    fn leg_hock_finds_digitigrade_joint_only() {
        let bone = |name: &str, parent: i32, t: V3| IrBone {
            name: name.into(),
            parent,
            bind_translation: t,
            bind_rotation: Q_IDENTITY,
            bind_scale: [1.0; 3],
        };
        let mut m = IrSkeletalMesh::new("LegTest");
        m.skeleton.bones.push(bone("b_Hips", -1, [0.0, 0.0, 50.0]));
        m.skeleton
            .bones
            .push(bone("b_LeftLegUpper", 0, [0.0, 6.0, 0.0]));
        m.skeleton
            .bones
            .push(bone("b_LeftLeg", 1, [6.0, 0.0, -16.0]));
        m.skeleton
            .bones
            .push(bone("b_LeftLegCannon", 2, [-8.0, 0.0, -14.0]));
        m.skeleton
            .bones
            .push(bone("b_LeftFoot", 3, [2.0, 0.0, -12.0]));
        // Straight shin: knee -> foot with a zero-offset helper in between.
        m.skeleton
            .bones
            .push(bone("b_RightLegUpper", 0, [0.0, -6.0, 0.0]));
        m.skeleton
            .bones
            .push(bone("b_RightLeg", 5, [0.0, 0.0, -20.0]));
        m.skeleton
            .bones
            .push(bone("b_RightShinHelper", 6, [0.0, 0.0, -10.0]));
        m.skeleton
            .bones
            .push(bone("b_RightFoot", 7, [0.0, 0.0, -10.0]));
        let rig = Rig::new(&m);
        let g = rig.bind_global.clone();
        assert_eq!(leg_hock(&rig, &g, 2, 4), Some(3));
        assert_eq!(leg_hock(&rig, &g, 6, 8), None);
    }

    #[test]
    fn footstep_detector_and_gait_matcher_handle_cyclic_foot_motion() {
        let mut m = IrSkeletalMesh::new("WalkTest");
        m.skeleton.bones.push(IrBone {
            name: "Bip01 Pelvis".into(),
            parent: -1,
            bind_translation: [0.0, 0.0, 48.0],
            bind_rotation: Q_IDENTITY,
            bind_scale: [1.0; 3],
        });
        m.skeleton.bones.push(IrBone {
            name: "Bip01 L Foot".into(),
            parent: 0,
            bind_translation: [0.0, -8.0, -44.0],
            bind_rotation: Q_IDENTITY,
            bind_scale: [1.0; 3],
        });
        m.skeleton.bones.push(IrBone {
            name: "Bip01 R Foot".into(),
            parent: 0,
            bind_translation: [0.0, 8.0, -44.0],
            bind_rotation: Q_IDENTITY,
            bind_scale: [1.0; 3],
        });
        let rig = Rig::new(&m);
        let frames = 8usize;
        let rate = 20.0f32;
        let times: Vec<f32> = (0..frames).map(|f| f as f32 / rate).collect();
        let l_trans: Vec<V3> = (0..frames)
            .map(|f| {
                let ang = std::f32::consts::TAU * f as f32 / frames as f32;
                [10.0 * ang.cos(), -8.0, -44.0 + 4.0 * (1.0 - ang.sin())]
            })
            .collect();
        let r_trans: Vec<V3> = (0..frames)
            .map(|f| {
                let ang = std::f32::consts::TAU * f as f32 / frames as f32 + std::f32::consts::PI;
                [10.0 * ang.cos(), 8.0, -44.0 + 4.0 * (1.0 - ang.sin())]
            })
            .collect();
        let mut seq = IrAnimSequence {
            name: "RunF".into(),
            rate,
            num_frames: frames as i32,
            tracks: vec![
                IrBoneTrack {
                    bone: 1,
                    times: times.clone(),
                    translations: l_trans,
                    rotations: vec![Q_IDENTITY; frames],
                    scales: Vec::new(),
                },
                IrBoneTrack {
                    bone: 2,
                    times,
                    translations: r_trans,
                    rotations: vec![Q_IDENTITY; frames],
                    scales: Vec::new(),
                },
            ],
            notifies: vec![],
            curves: Vec::new(),
        };
        let notifies = detect_footstep_notifies(&rig, &seq);
        assert_eq!(notifies.len(), 2);
        assert!(notifies.iter().any(|n| n.function == "PlayFootStepLeft"));
        assert!(notifies.iter().any(|n| n.function == "PlayFootStepRight"));

        let step_frame = notifies[1].time * seq.rate;
        assert!(step_frame > 0.0);
        seq.notifies = notifies;
        let (measured, factor) = match_locomotion_gait_rate(&rig, &mut seq, 440.0).unwrap();
        assert!((seq.notifies[1].time * seq.rate - step_frame).abs() < 1e-4);
        assert!(measured > 10.0);
        assert!(factor > 1.0);
    }

    #[test]
    fn upper_body_smoothing_dampens_high_freq_jitter_without_touching_legs() {
        let mut m = make_two_bone_arm_mesh();
        m.skeleton.bones.push(IrBone {
            name: "Bip01 L Calf".into(),
            parent: 0,
            bind_translation: [0.0, -8.0, -25.0],
            bind_rotation: Q_IDENTITY,
            bind_scale: [1.0; 3],
        });
        let rig = Rig::new(&m);
        let q_a = qnorm([0.0, 0.25, 0.0, 0.968]);
        let q_b = qnorm([0.0, -0.25, 0.0, 0.968]);
        let mut seq = IrAnimSequence {
            name: "WalkF".into(),
            rate: 30.0,
            num_frames: 6,
            tracks: vec![
                IrBoneTrack {
                    bone: 1, // UpperArm: should be smoothed
                    times: (0..6).map(|i| i as f32 / 30.0).collect(),
                    translations: vec![[0.0, 10.0, 20.0]; 6],
                    rotations: vec![q_a, q_b, q_a, q_b, q_a, q_b],
                    scales: Vec::new(),
                },
                IrBoneTrack {
                    bone: 4, // Calf: must stay untouched
                    times: (0..6).map(|i| i as f32 / 30.0).collect(),
                    translations: vec![[0.0, -8.0, -25.0]; 6],
                    rotations: vec![q_a, q_b, q_a, q_b, q_a, q_b],
                    scales: Vec::new(),
                },
            ],
            curves: Vec::new(),
            notifies: vec![],
        };

        let smoothed = smooth_upper_body_sequence(&rig, &mut seq, 1.2, true);
        assert_eq!(smoothed, 1);
        // UpperArm jitter amplitude must shrink significantly.
        assert!(seq.tracks[0].rotations[0][1].abs() < 0.15);
        // Calf must remain byte-for-byte identical.
        assert_eq!(seq.tracks[1].rotations[0], q_a);
        assert_eq!(seq.tracks[1].rotations[1], q_b);
    }

    #[test]
    fn turn_whole_clip_rotates_root_yaw_preserves_notifies_and_rejects_non_finite() {
        let mut m = IrSkeletalMesh::new("TurnTest");
        m.skeleton.bones.push(IrBone {
            name: "Bip01".into(),
            parent: -1,
            bind_translation: [0.0, 0.0, 48.0],
            bind_rotation: Q_IDENTITY,
            bind_scale: [1.0; 3],
        });
        let rig = Rig::new(&m);
        let notify = IrAnimNotify {
            time: 0.25,
            function: "PlayFootStepLeft".into(),
        };
        let mut seq = IrAnimSequence {
            name: "Idle_Rest".into(),
            rate: 30.0,
            num_frames: 2,
            tracks: vec![IrBoneTrack {
                bone: 0,
                times: vec![0.0, 1.0 / 30.0],
                translations: vec![[0.0, 0.0, 48.0]; 2],
                rotations: vec![Q_IDENTITY; 2],
                scales: Vec::new(),
            }],
            notifies: vec![notify.clone()],
            curves: Vec::new(),
        };
        let before = rig.bone_rot_pawn(&rig.globals_at(Some(&seq), 0.0), 0);

        assert!(!turn_whole_clip(&rig, &mut seq, f32::NAN));
        assert_eq!(
            qangle_deg(
                before,
                rig.bone_rot_pawn(&rig.globals_at(Some(&seq), 0.0), 0)
            ),
            0.0
        );

        assert!(turn_whole_clip(&rig, &mut seq, 90.0));
        let after = rig.bone_rot_pawn(&rig.globals_at(Some(&seq), 0.0), 0);
        let v_before = qrot(before, [1.0, 0.0, 0.0]);
        let v_after = qrot(after, [1.0, 0.0, 0.0]);
        let expected_v = [-v_before[1], v_before[0], v_before[2]];
        assert!(
            len(sub(v_after, expected_v)) < 1e-3,
            "got {v_after:?}, expected {expected_v:?}"
        );
        assert_eq!(seq.notifies.len(), 1);
        assert_eq!(seq.notifies[0].function, notify.function);
        assert_eq!(seq.notifies[0].time, notify.time);
    }

    #[test]
    fn vehicle_synthesis_requires_a_limb_chain() {
        let mut stock = make_two_bone_arm_mesh();
        stock.add_vertex(crate::ir::IrVertex::new([0.0; 3], [0.0; 2]));
        let rig = Rig::new(&stock);
        let seat = IrAnimSequence::new("Vehicle_Driving");
        let synth = |mesh: &IrSkeletalMesh| {
            synthesize_vehicle_driving(&Rig::new(mesh), None, 90.0, &rig, &seat, 90.0)
        };
        assert!(synth(&stock).is_some());
        let mut unknown = stock.clone();
        unknown.skeleton.bones[2].name = "Joint2".into();
        assert!(synth(&unknown).is_none());
    }

    fn marked_clip(name: &str, frames: i32, rate: f32) -> IrAnimSequence {
        let mut seq = IrAnimSequence::new(name);
        seq.num_frames = frames;
        seq.rate = rate;
        let mid = (frames - 1) as f32 / (2.0 * rate);
        let mut track = IrBoneTrack::new(0);
        track.times = vec![0.0, mid, 2.0 * mid];
        track.translations = vec![[0.0; 3], [5.0, 0.0, 0.0], [0.0; 3]];
        seq.tracks.push(track);
        seq.notifies.push(IrAnimNotify {
            time: mid,
            function: "Marker".into(),
        });
        seq
    }

    #[test]
    fn vehicle_notify_follows_resampled_pose() {
        let mesh = make_two_bone_arm_mesh();
        let rig = Rig::new(&mesh);
        let seq = marked_clip("Vehicle_Driving", 21, 10.0);
        let stock = marked_clip("Vehicle_Driving", 11, 20.0);
        let out = align_vehicle_seat(&rig, &seq, 90.0, &rig, &stock, 90.0).unwrap();
        assert_eq!(out.tracks[0].translations[5][0], 5.0);
        assert_eq!(out.notifies[0].time, out.tracks[0].times[5]);
        let single = IrAnimSequence::new("Vehicle_Driving");
        let out = align_vehicle_seat(&rig, &seq, 90.0, &rig, &single, 90.0).unwrap();
        assert_eq!(out.notifies, seq.notifies);
    }

    #[test]
    fn align_vehicle_seat_clamps_hands_below_short_torso_shoulders() {
        let mut stock = make_two_bone_arm_mesh();
        // Tall torso: stock shoulder & hand sit 40 UU above pelvis in seat pose.
        stock.skeleton.bones[1].bind_translation = [0.0, 10.0, 40.0];
        let mut subj = make_two_bone_arm_mesh();
        // Short hunched torso: subject shoulder is only 15 UU above pelvis.
        subj.skeleton.bones[1].bind_translation = [0.0, 10.0, 15.0];

        let empty_seq = |name: &str| IrAnimSequence {
            name: name.into(),
            rate: 30.0,
            num_frames: 1,
            tracks: Vec::new(),
            notifies: Vec::new(),
            curves: Vec::new(),
        };
        let stock_rig = Rig::new(&stock);
        let subj_rig = Rig::new(&subj);
        let aligned = align_vehicle_seat(
            &subj_rig,
            &empty_seq("Vehicle_Driving"),
            90.0,
            &stock_rig,
            &empty_seq("Vehicle_Driving"),
            90.0,
        )
        .expect("arm-only rig should solve seated hand grip");

        let g = subj_rig.globals_at(Some(&aligned), 0.0);
        let pelv_z = subj_rig.bone_pawn(&g, 0)[2];
        let sh_z = subj_rig.bone_pawn(&g, 1)[2];
        let elbow_z = subj_rig.bone_pawn(&g, 2)[2];
        let hand_z = subj_rig.bone_pawn(&g, 3)[2];
        assert!(
            elbow_z <= sh_z && elbow_z >= pelv_z - 2.0,
            "elbow Z ({elbow_z}) must stay between pelvis ({pelv_z}) and shoulder ({sh_z})"
        );
        assert!(
            hand_z <= sh_z - 1.5,
            "hand Z ({hand_z}) must stay below shoulder Z ({sh_z})"
        );
    }

    fn make_bilateral_mesh(l_arm_dir: V3, r_arm_dir: V3) -> IrSkeletalMesh {
        let mut m = IrSkeletalMesh::new("ArmDiverge");
        let bones = [
            ("Bip01", -1, [0.0, 0.0, 0.0]),
            ("Bip01 Pelvis", 0, [0.0, 0.0, 48.0]),
            ("Bip01 Spine", 1, [0.0, 0.0, 12.0]),
            ("Bip01 Spine1", 2, [0.0, 0.0, 8.0]),
            ("Bip01 Neck", 3, [0.0, 0.0, 6.0]),
            ("Bip01 Head", 4, [0.0, 0.0, 6.0]),
            ("Bip01 L UpperArm", 3, [0.0, 12.0, 4.0]),
            ("Bip01 L Forearm", 6, l_arm_dir),
            ("Bip01 L Hand", 7, l_arm_dir),
            ("Bip01 R UpperArm", 3, [0.0, -12.0, 4.0]),
            ("Bip01 R Forearm", 9, r_arm_dir),
            ("Bip01 R Hand", 10, r_arm_dir),
        ];
        for (name, parent, t) in bones {
            m.skeleton.bones.push(IrBone {
                name: name.into(),
                parent,
                bind_translation: t,
                bind_rotation: Q_IDENTITY,
                bind_scale: [1.0; 3],
            });
        }
        m
    }

    #[test]
    fn weapon_notify_follows_resampled_pose() {
        let mesh = make_bilateral_mesh([15.0, 0.0, 0.0], [15.0, 0.0, 0.0]);
        let rig = Rig::new(&mesh);
        let mut seq = marked_clip("Idle_Rifle", 3, 10.0);
        seq.notifies.push(IrAnimNotify {
            time: 0.29,
            function: "End".into(),
        });
        let stock = marked_clip("Idle_Rifle", 9, 10.0);
        let out = align_weapon_hold(&rig, &seq, 90.0, &rig, &stock, 90.0, None, false).unwrap();
        assert_eq!(out.tracks[0].translations[16][0], 5.0);
        assert_eq!(out.notifies[0].time, out.tracks[0].times[16]);
        assert_eq!(out.notifies[1].time, 0.9);
        let same = align_weapon_hold(&rig, &seq, 90.0, &rig, &seq, 90.0, None, false).unwrap();
        assert_eq!(same.notifies, seq.notifies);
    }

    #[test]
    fn support_reach_keeps_spine_and_gun_hand_fixed() {
        let mesh = make_bilateral_mesh([10.0, 0.0, 0.0], [15.0, 0.0, 0.0]);
        let stock = make_bilateral_mesh([20.0, 0.0, 0.0], [12.0, 0.0, 0.0]);
        let rig = Rig::new(&mesh);
        let reference = Rig::new(&stock);
        let seq = IrAnimSequence::new("Idle_Rifle");
        let out = align_weapon_hold(&rig, &seq, 90.0, &reference, &seq, 90.0, None, false).unwrap();
        let g = rig.globals_at(Some(&out), 0.0);
        assert_eq!(g[3], rig.bind_global[3]);
        assert_eq!(g[5], rig.bind_global[5]);
        assert!(len(sub(g[11].t, reference.bind_global[11].t)) < 0.01);
    }

    #[test]
    fn support_grip_follows_unreachable_gun_hand() {
        let mesh = make_bilateral_mesh([15.0, 0.0, 0.0], [10.0, 0.0, 0.0]);
        let stock = make_bilateral_mesh([12.0, 0.0, 0.0], [15.0, 0.0, 0.0]);
        let rig = Rig::new(&mesh);
        let reference = Rig::new(&stock);
        let seq = IrAnimSequence::new("Idle_Rifle");
        let out = align_weapon_hold(&rig, &seq, 90.0, &reference, &seq, 90.0, None, false).unwrap();
        let g = rig.globals_at(Some(&out), 0.0);
        let grip = sub(reference.bind_global[8].t, reference.bind_global[11].t);
        assert!(len(sub(g[11].t, reference.bind_global[11].t)) > 0.5);
        assert!(len(sub(sub(g[8].t, g[11].t), grip)) < 0.01);

        // A straight gun arm misses by only the IK clamp. Keep the original support target.
        let stock = make_bilateral_mesh([12.0, 0.0, 0.0], [10.0, 0.0, 0.0]);
        let reference = Rig::new(&stock);
        let out = align_weapon_hold(&rig, &seq, 90.0, &reference, &seq, 90.0, None, false).unwrap();
        let g = rig.globals_at(Some(&out), 0.0);
        assert!(len(sub(g[8].t, reference.bind_global[8].t)) < 0.01);
    }

    #[test]
    fn delta_retarget_swings_arms_when_idle_rest_arms_diverge() {
        let empty_seq = |name: &str| IrAnimSequence {
            name: name.into(),
            rate: 30.0,
            num_frames: 1,
            tracks: Vec::new(),
            notifies: Vec::new(),
            curves: Vec::new(),
        };
        // Stock Idle_Rest holds both arms forward (+X).
        let stock = make_bilateral_mesh([12.0, 0.0, 0.0], [12.0, 0.0, 0.0]);
        // Subject Idle_Rest has left arm straight up (+Z) and right arm straight down (-Z): 90° off stock.
        let subj = make_bilateral_mesh([0.0, 0.0, 12.0], [0.0, 0.0, -12.0]);
        let stock_rig = Rig::new(&stock);
        let subj_rig = Rig::new(&subj);
        let stock_idle = empty_seq("Idle_Rest");
        let subj_idle = empty_seq("Idle_Rest");
        let stock_clip = empty_seq("RunF");

        let out = delta_retarget(
            &subj_rig,
            Some(&subj_idle),
            &stock_rig,
            Some(&stock_idle),
            &stock_clip,
            DeltaMode::Full(0.0),
        )
        .expect("delta_retarget should succeed");

        let g = subj_rig.globals_at(Some(&out.seq), 0.0);
        // Both forearms should now point forward (+X) matching stock instead of staying +Z/-Z.
        let l_fa = normalize(sub(subj_rig.bone_pawn(&g, 8), subj_rig.bone_pawn(&g, 7))).unwrap();
        let r_fa = normalize(sub(subj_rig.bone_pawn(&g, 11), subj_rig.bone_pawn(&g, 10))).unwrap();
        assert!(
            l_fa[0] > 0.9,
            "left forearm should swing forward (+X), got {l_fa:?}"
        );
        assert!(
            r_fa[0] > 0.9,
            "right forearm should swing forward (+X), got {r_fa:?}"
        );
    }
}
