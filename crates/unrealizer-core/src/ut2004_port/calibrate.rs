// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Mathematical calibration solvers for UT2004 character porting.
//!
//! Every solver here is pure, deterministic math operating on Unrealizer IR
//! (and Karma `.ka` XML text) with explicit measured residuals.

use std::collections::HashSet;

use serde::Serialize;

use crate::error::{ParseError, Result};
use crate::ir::mesh::LegacyMeshPlacement;
use crate::ir::{IrAnimSequence, IrBoneTrack, IrSkeletalMesh, IrSkeleton};

use super::pose::{
    add, bounds, dot, floor_z, qangle_deg, qconj, qdot, qmul, qnorm, qrot, qslerp, rotator_quat,
    sub, Rig, Q, V3,
};
use super::verify::find_joint;

/// Default UT2004 looping sequence names (lowercase) checked for wrap-around
/// quaternion hemisphere continuity and seam angles.
pub fn default_loop_sequences() -> HashSet<String> {
    [
        "idle_rest",
        "idle_rifle",
        "idle_biggun",
        "idle_character01",
        "idle_character02",
        "idle_character03",
        "idle_chat",
        "crouch",
        "runf",
        "runb",
        "runl",
        "runr",
        "walkf",
        "walkb",
        "walkl",
        "walkr",
        "crouchf",
        "crouchb",
        "crouchl",
        "crouchr",
        "swimf",
        "swimb",
        "swiml",
        "swimr",
        "swim_tread",
        "turnl",
        "turnr",
        "crouch_turnl",
        "crouch_turnr",
        "vehicle_driving",
    ]
    .into_iter()
    .map(String::from)
    .collect()
}

#[derive(Debug, Clone, Serialize)]
pub struct SequenceQuatAudit {
    pub name: String,
    pub flips: usize,
    pub non_unit: usize,
    pub is_loop: bool,
    pub max_seam_deg: f32,
}

#[derive(Debug, Clone, Serialize)]
pub struct QuatAuditReport {
    pub sequences_checked: usize,
    pub flips_found: usize,
    pub flips_fixed: usize,
    pub non_unit_fixed: usize,
    pub max_seam_deg: f32,
    pub worst_seam_sequence: Option<String>,
    pub per_sequence: Vec<SequenceQuatAudit>,
}

/// Read-only audit of quaternion unit length, antipodal sign flips (`dot < 0`),
/// and loop endpoint seam angles across animation sequences.
pub fn audit_quat_continuity(
    anims: &[IrAnimSequence],
    loop_names_lower: &HashSet<String>,
) -> QuatAuditReport {
    let mut flips_found = 0usize;
    let mut non_unit_total = 0usize;
    let mut max_seam_deg = 0.0f32;
    let mut worst_seam_sequence = None;
    let mut per_sequence = Vec::with_capacity(anims.len());

    for seq in anims {
        let is_loop = loop_names_lower.contains(&seq.name.to_ascii_lowercase());
        let mut seq_flips = 0usize;
        let mut seq_non_unit = 0usize;
        let mut seq_seam = 0.0f32;

        for tr in &seq.tracks {
            if tr.rotations.is_empty() {
                continue;
            }
            for &q in &tr.rotations {
                let norm = qdot(q, q).sqrt();
                if !norm.is_finite() || (norm - 1.0).abs() > 1e-3 {
                    seq_non_unit += 1;
                }
            }
            for pair in tr.rotations.windows(2) {
                if qdot(pair[0], pair[1]) < 0.0 {
                    seq_flips += 1;
                }
            }
            if is_loop && tr.rotations.len() >= 2 {
                let first = tr.rotations[0];
                let last = *tr.rotations.last().unwrap();
                let deg = qangle_deg(first, last);
                if deg > seq_seam {
                    seq_seam = deg;
                }
            }
        }

        flips_found += seq_flips;
        non_unit_total += seq_non_unit;
        if seq_seam > max_seam_deg {
            max_seam_deg = seq_seam;
            worst_seam_sequence = Some(seq.name.clone());
        }
        per_sequence.push(SequenceQuatAudit {
            name: seq.name.clone(),
            flips: seq_flips,
            non_unit: seq_non_unit,
            is_loop,
            max_seam_deg: seq_seam,
        });
    }

    QuatAuditReport {
        sequences_checked: anims.len(),
        flips_found,
        flips_fixed: 0,
        non_unit_fixed: non_unit_total,
        max_seam_deg,
        worst_seam_sequence,
        per_sequence,
    }
}

/// Normalize all rotation keys and eliminate antipodal quaternion sign flips
/// (`dot < 0`) across every track so UE2 linear/slerp interpolation never
/// takes the long way around (1-frame bone pops).
///
/// When `close_loop_endpoints` is true, looping sequences also copy key `0`
/// onto their final key (aligned to the penultimate key's hemisphere) so the
/// loop seam closes to `0.0` degrees.
pub fn enforce_quat_continuity_and_seams(
    anims: &mut [IrAnimSequence],
    loop_names_lower: &HashSet<String>,
    close_loop_endpoints: bool,
) -> QuatAuditReport {
    let mut flips_found = 0usize;
    let mut flips_fixed = 0usize;
    let mut non_unit_fixed = 0usize;
    let mut max_seam_deg = 0.0f32;
    let mut worst_seam_sequence = None;
    let mut per_sequence = Vec::with_capacity(anims.len());

    for seq in anims.iter_mut() {
        let is_loop = loop_names_lower.contains(&seq.name.to_ascii_lowercase());
        let mut seq_flips_found = 0usize;
        let mut seq_flips_fixed = 0usize;
        let mut seq_non_unit = 0usize;
        let mut seq_seam = 0.0f32;

        for tr in &mut seq.tracks {
            if is_loop && close_loop_endpoints && tr.translations.len() >= 2 {
                *tr.translations.last_mut().unwrap() = tr.translations[0];
            }
            if tr.rotations.is_empty() {
                continue;
            }
            for q in &mut tr.rotations {
                let norm = qdot(*q, *q).sqrt();
                if !norm.is_finite() || (norm - 1.0).abs() > 1e-4 {
                    seq_non_unit += 1;
                }
                *q = qnorm(*q);
            }
            let raw_flips = tr
                .rotations
                .windows(2)
                .filter(|pair| qdot(pair[0], pair[1]) < 0.0)
                .count();
            seq_flips_found += raw_flips;
            for k in 1..tr.rotations.len() {
                let prev = tr.rotations[k - 1];
                let cur = &mut tr.rotations[k];
                if qdot(prev, *cur) < 0.0 {
                    *cur = [-cur[0], -cur[1], -cur[2], -cur[3]];
                    seq_flips_fixed += 1;
                }
            }
            // Single-frame outlier / whip healing:
            // (a) Loop frame-0 spike (e.g. UT3 SwimF `b_LeftArmRoll`),
            // (b) Interior or loop single-frame spike where a key jumps > 90 deg
            //     and re-centering between `prev` and `next` cuts worst neighbor jump.
            let n = tr.rotations.len();
            let mut healed_any = false;
            if n >= 3 {
                let start = if is_loop && n >= 4 { 0 } else { 1 };
                let end = if is_loop && n >= 4 { n } else { n - 1 };
                for idx in start..end {
                    let prev_i = if idx == 0 { n - 1 } else { idx - 1 };
                    let next_i = if idx + 1 == n { 0 } else { idx + 1 };
                    let cur = tr.rotations[idx];
                    let prev = tr.rotations[prev_i];
                    let mut next = tr.rotations[next_i];
                    if qdot(prev, next) < 0.0 {
                        next = [-next[0], -next[1], -next[2], -next[3]];
                    }
                    let d_prev = qangle_deg(prev, cur);
                    let d_next = qangle_deg(cur, next);
                    let span = qangle_deg(prev, next);
                    let frame0_loop = idx == 0
                        && is_loop
                        && n >= 4
                        && qangle_deg(cur, tr.rotations[1]) > 120.0
                        && qangle_deg(tr.rotations[1], tr.rotations[2]) < 30.0
                        && span < d_next;
                    let whip_or_spike = if is_loop {
                        d_prev.min(d_next) > 30.0
                            && d_prev.max(d_next) > 90.0
                            && span < 145.0
                            && (span * 0.5) < d_prev.max(d_next) * 0.8
                    } else {
                        // Repair reversals only, so fast turns keep their direction.
                        let step = |from: Q, to: Q| {
                            let d = qmul(to, qconj(from));
                            let s = d[3].signum();
                            [d[0] * s, d[1] * s, d[2] * s]
                        };
                        let a = step(prev, cur);
                        let b = step(cur, tr.rotations[next_i]);
                        d_prev.min(d_next) > 30.0
                            && d_prev.max(d_next) > 105.0
                            && span < 120.0
                            && span < 0.72 * (d_prev + d_next)
                            && dot(a, b) < 0.0
                    };
                    if frame0_loop || whip_or_spike {
                        let mut healed = qslerp(prev, next, 0.5);
                        if idx > 0 && qdot(tr.rotations[idx - 1], healed) < 0.0 {
                            healed = [-healed[0], -healed[1], -healed[2], -healed[3]];
                        }
                        tr.rotations[idx] = healed;
                        healed_any = true;
                    }
                }
            }
            if healed_any {
                for k in 1..tr.rotations.len() {
                    let prev = tr.rotations[k - 1];
                    let cur = &mut tr.rotations[k];
                    if qdot(prev, *cur) < 0.0 {
                        *cur = [-cur[0], -cur[1], -cur[2], -cur[3]];
                    }
                }
            }
            if is_loop && tr.rotations.len() >= 2 {
                if close_loop_endpoints {
                    let first = tr.rotations[0];
                    let penult = tr.rotations[tr.rotations.len() - 2];
                    let target = if qdot(penult, first) < 0.0 {
                        [-first[0], -first[1], -first[2], -first[3]]
                    } else {
                        first
                    };
                    *tr.rotations.last_mut().unwrap() = target;
                }
                let deg = qangle_deg(tr.rotations[0], *tr.rotations.last().unwrap());
                if deg > seq_seam {
                    seq_seam = deg;
                }
            }
        }

        flips_found += seq_flips_found;
        flips_fixed += seq_flips_fixed;
        non_unit_fixed += seq_non_unit;
        if seq_seam > max_seam_deg {
            max_seam_deg = seq_seam;
            worst_seam_sequence = Some(seq.name.clone());
        }
        per_sequence.push(SequenceQuatAudit {
            name: seq.name.clone(),
            flips: seq_flips_found,
            non_unit: seq_non_unit,
            is_loop,
            max_seam_deg: seq_seam,
        });
    }

    QuatAuditReport {
        sequences_checked: anims.len(),
        flips_found,
        flips_fixed,
        non_unit_fixed,
        max_seam_deg,
        worst_seam_sequence,
        per_sequence,
    }
}

/// Upsample coarse loop sequences (`2 <= num_frames <= max_frames`) by 2x via
/// slerp/lerp midpoints and 2x `rate`, keeping exact clip duration while halving
/// per-frame joint step sizes on coarse loops (e.g. 9-frame UC2 toe push-offs).
pub fn upsample_coarse_loops(
    sequences: &mut [IrAnimSequence],
    loop_names: &HashSet<String>,
    max_frames: i32,
) -> usize {
    let mut upsampled = 0usize;
    for seq in sequences.iter_mut() {
        let nf = seq.num_frames;
        if nf < 2 || nf > max_frames || !loop_names.contains(&seq.name.to_ascii_lowercase()) {
            continue;
        }
        let n = nf as usize;
        if !seq
            .tracks
            .iter()
            .any(|t| t.rotations.len() == n || t.translations.len() == n)
        {
            continue;
        }
        // A uniform midpoint grid would move explicitly timed keys.
        if seq.tracks.iter().any(|tr| {
            tr.times.len() == n
                && tr
                    .times
                    .iter()
                    .enumerate()
                    .any(|(k, &t)| (t - k as f32 / seq.rate.max(0.001)).abs() > 1e-5)
        }) {
            continue;
        }
        let new_n = n * 2;
        seq.num_frames = new_n as i32;
        seq.rate *= 2.0;
        let step = 1.0 / seq.rate.max(0.001);
        for tr in &mut seq.tracks {
            if tr.rotations.len() != n && tr.translations.len() != n {
                continue;
            }
            if tr.rotations.len() == n {
                let mut rots = Vec::with_capacity(new_n);
                for f in 0..n {
                    let a = tr.rotations[f];
                    let b = tr.rotations[(f + 1) % n];
                    rots.push(a);
                    let mut m = qslerp(a, b, 0.5);
                    if qdot(a, m) < 0.0 {
                        m = [-m[0], -m[1], -m[2], -m[3]];
                    }
                    rots.push(m);
                }
                tr.rotations = rots;
            }
            if tr.translations.len() == n {
                let mut trans = Vec::with_capacity(new_n);
                for f in 0..n {
                    let a = tr.translations[f];
                    let b = tr.translations[(f + 1) % n];
                    trans.push(a);
                    trans.push([
                        0.5 * (a[0] + b[0]),
                        0.5 * (a[1] + b[1]),
                        0.5 * (a[2] + b[2]),
                    ]);
                }
                tr.translations = trans;
            }
            tr.times = (0..new_n).map(|k| k as f32 * step).collect();
        }
        upsampled += 1;
    }
    upsampled
}

/// Exact `LegacyMeshPlacement` (`MESH SCALE` / `MESH ORIGIN` / `RotOrigin`)
/// solution for standing height and floor contact.
#[derive(Debug, Clone, Serialize)]
pub struct ScaleFloorSolution {
    pub origin: V3,
    pub rotation: [i32; 3],
    pub scale: V3,
    pub source_height: f32,
    pub target_height: f32,
    pub scale_factor: f32,
    pub measured_floor_z: f32,
    pub target_floor_z: f32,
}

impl ScaleFloorSolution {
    pub fn placement(&self) -> LegacyMeshPlacement {
        LegacyMeshPlacement {
            origin: self.origin,
            rotation: self.rotation,
            scale: self.scale,
        }
    }
}

/// Measure the horizontal `left -> right` body axis (shoulders via elbow
/// parents, plus knees and feet) of `subject` vs `stock` in pawn space, and
/// return a 90°-snapped Unreal yaw delta (`±16384` or `32768`) whenever the
/// character is turned sideways or backwards relative to stock UT2004's `+X`
/// forward / `+Y` right facing.
pub fn solve_facing_yaw_snap(
    subj_rig: &Rig<'_>,
    subj_idle: Option<&IrAnimSequence>,
    stock_rig: &Rig<'_>,
    stock_idle: Option<&IrAnimSequence>,
) -> Option<i32> {
    let lr_vec = |rig: &Rig<'_>, seq: Option<&IrAnimSequence>| -> Option<[f32; 2]> {
        let g = rig.globals_at(seq, 0.0);
        let mut sx = 0.0f32;
        let mut sy = 0.0f32;
        let mut count = 0usize;
        // Prefer upper-arm / hip pairs (parents of elbow and knee) plus feet
        // and knees directly — all resolved by `find_joint` across every rig.
        let mut pairs: Vec<(usize, usize)> = Vec::new();
        for (l_role, r_role) in [("lelbow", "relbow"), ("lknee", "rknee"), ("lfoot", "rfoot")] {
            if let (Some(li), Some(ri)) = (find_joint(rig, l_role), find_joint(rig, r_role)) {
                pairs.push((li, ri));
                let lp = rig.parents[li];
                let rp = rig.parents[ri];
                if lp != rp && (lp as usize) < g.len() && (rp as usize) < g.len() {
                    pairs.push((lp as usize, rp as usize));
                }
            }
        }
        for (li, ri) in pairs {
            let d = sub(rig.bone_pawn(&g, ri), rig.bone_pawn(&g, li));
            let hlen = (d[0] * d[0] + d[1] * d[1]).sqrt();
            if hlen > 1e-3 {
                sx += d[0] / hlen;
                sy += d[1] / hlen;
                count += 1;
            }
        }
        if count == 0 || (sx * sx + sy * sy) < 1e-4 {
            return None;
        }
        Some([sx, sy])
    };

    let v_subj = lr_vec(subj_rig, subj_idle)?;
    let v_stock = lr_vec(stock_rig, stock_idle)?;
    let ang_subj = v_subj[1].atan2(v_subj[0]);
    let ang_stock = v_stock[1].atan2(v_stock[0]);
    let mut delta = ang_stock - ang_subj;
    while delta > std::f32::consts::PI {
        delta -= std::f32::consts::TAU;
    }
    while delta <= -std::f32::consts::PI {
        delta += std::f32::consts::TAU;
    }
    let quarters = (delta / std::f32::consts::FRAC_PI_2).round() as i32;
    let q_mod = quarters.rem_euclid(4);
    match q_mod {
        0 => None,
        1 => Some(16384),
        2 => Some(32768),
        3 => Some(-16384),
        _ => None,
    }
}

/// Facing from the hands: a standing pose holds its hands (and gun) in
/// front of the pelvis, whatever the limbs' lines say (a coat-wrapped,
/// crouching body like Unreal II's Neban has hip and arm lines that point
/// nowhere useful). Returns the quarter-turn yaw that brings `subject`'s
/// hands where `stock`'s are (`None` = already there), or `None` overall
/// when either pose lacks hands or holds them too close to tell.
pub fn solve_facing_yaw_from_hands(
    subj_rig: &Rig<'_>,
    subj_idle: Option<&IrAnimSequence>,
    stock_rig: &Rig<'_>,
    stock_idle: Option<&IrAnimSequence>,
) -> Option<Option<i32>> {
    let fwd = |rig: &Rig<'_>, seq: Option<&IrAnimSequence>| -> Option<f32> {
        let g = rig.globals_at(seq, 0.0);
        let (l, r, p) = (
            find_joint(rig, "lhand")?,
            find_joint(rig, "rhand")?,
            find_joint(rig, "pelvis")?,
        );
        let (pl, pr, pp) = (
            rig.bone_pawn(&g, l),
            rig.bone_pawn(&g, r),
            rig.bone_pawn(&g, p),
        );
        let d = [(pl[0] + pr[0]) * 0.5 - pp[0], (pl[1] + pr[1]) * 0.5 - pp[1]];
        // Out in front by at least 6% of the body's height.
        let pts: Vec<V3> = (0..rig.parents.len())
            .map(|i| rig.bone_pawn(&g, i))
            .collect();
        let (lo, hi) = super::pose::bounds(&pts);
        (d[0].hypot(d[1]) > 0.06 * (hi[2] - lo[2]).max(1.0)).then(|| d[1].atan2(d[0]))
    };
    let mut delta = fwd(stock_rig, stock_idle)? - fwd(subj_rig, subj_idle)?;
    while delta > std::f32::consts::PI {
        delta -= std::f32::consts::TAU;
    }
    while delta <= -std::f32::consts::PI {
        delta += std::f32::consts::TAU;
    }
    let q = (delta / std::f32::consts::FRAC_PI_2).round() as i32;
    Some(match q.rem_euclid(4) {
        1 => Some(16384),
        2 => Some(32768),
        3 => Some(-16384),
        _ => None,
    })
}

/// Facing from the eyes: the eye bones sit in front of the head bone. For
/// bodies with no forward run whose hip and arm lines mislead (Unreal II's
/// Neban crouches in a coat). Returns the quarter-turn yaw that points the
/// face along stock UT2004's `+X` (`None` = already does), or `None` overall
/// without eye bones or a clear horizontal offset.
pub fn solve_facing_yaw_from_eyes(
    rig: &Rig<'_>,
    idle: Option<&IrAnimSequence>,
) -> Option<Option<i32>> {
    let head = find_joint(rig, "head")?;
    let eyes: Vec<usize> = rig
        .mesh
        .skeleton
        .bones
        .iter()
        .enumerate()
        .filter(|(_, b)| b.name.to_ascii_lowercase().contains("eye"))
        .map(|(i, _)| i)
        .collect();
    if eyes.is_empty() {
        return None;
    }
    let g = rig.globals_at(idle, 0.0);
    let h = rig.bone_pawn(&g, head);
    let (mut x, mut y) = (0.0f32, 0.0f32);
    for &e in &eyes {
        let p = rig.bone_pawn(&g, e);
        x += p[0] - h[0];
        y += p[1] - h[1];
    }
    let n = eyes.len() as f32;
    let (x, y) = (x / n, y / n);
    if x.hypot(y) < 0.5 {
        return None;
    }
    let deg = y.atan2(x).to_degrees();
    let quarters = (-deg / 90.0).round();
    if (deg + quarters * 90.0).abs() > 30.0 {
        return None;
    }
    Some(match (quarters as i32).rem_euclid(4) {
        1 => Some(16384),
        2 => Some(32768),
        3 => Some(-16384),
        _ => None,
    })
}

/// Facing from the forward run: in `RunF` the planted foot moves straight
/// back under the body, whatever the stance. Returns the quarter-turn yaw
/// (Unreal units, `None` = already faces +X) when the feet give a clear
/// answer: at least 6 planted samples moving steadily one way within 25
/// degrees of an axis. An aiming idle is bladed (Unreal II's heavy armour
/// and Skaarj stand 65 to 80 degrees off their run), which
/// [`solve_facing_yaw_snap`] rounds to the wrong quarter.
pub fn solve_facing_yaw_from_gait(rig: &Rig<'_>, run_f: &IrAnimSequence) -> Option<Option<i32>> {
    let (back, steady, n) = super::motion::planted_foot_drift(rig, run_f)?;
    if n < 6 || steady < 0.6 {
        return None;
    }
    let fwd = (-back[1]).atan2(-back[0]).to_degrees();
    let quarters = (-fwd / 90.0).round();
    if (fwd + quarters * 90.0).abs() > 25.0 {
        return None;
    }
    Some(match (quarters as i32).rem_euclid(4) {
        1 => Some(16384),
        2 => Some(32768),
        3 => Some(-16384),
        _ => None,
    })
}

/// Solve exact uniform `MESH SCALE` and `MESH ORIGIN` (keeping `rotation` as
/// `RotOrigin`) so that `mesh` posed in `idle_seq` frame 0 (or bind pose when
/// `None`) stands exactly `target_height` UU tall with its feet at
/// `target_floor_z` UU in pawn space.
///
/// Algebra: `pawn(v) = R * (s * (v - O)) = s * (R * v) - s * (R * O)`.
/// Choosing `s = target_height / (hi_z - lo_z)` and
/// `O = R^T * [0, 0, lo_z - target_floor_z / s]` guarantees exact height and
/// floor contact for any orthogonal `RotOrigin`.
pub fn solve_scale_and_floor(
    mesh: &IrSkeletalMesh,
    idle_seq: Option<&IrAnimSequence>,
    target_height: f32,
    target_floor_z: f32,
    rotation: [i32; 3],
) -> Result<ScaleFloorSolution> {
    if mesh.vertices.is_empty() {
        return Err(ParseError::InvalidData {
            offset: 0,
            message: format!("{}: cannot solve scale on empty mesh", mesh.name),
        });
    }
    if !target_height.is_finite() || target_height <= 0.0 {
        return Err(ParseError::InvalidData {
            offset: 0,
            message: format!("invalid target_height {target_height}"),
        });
    }

    let unit_rot = LegacyMeshPlacement {
        origin: [0.0; 3],
        rotation,
        scale: [1.0; 3],
    };
    let rig = Rig::with_placement(mesh, Some(unit_rot));
    let globals = rig.globals_at(idle_seq, 0.0);
    let pts = rig.skin_pawn(&globals, 1);
    let (_, hi) = bounds(&pts);
    let lo_z = floor_z(&pts);
    let source_height = hi[2] - lo_z;
    if !source_height.is_finite() || source_height <= 1e-4 {
        return Err(ParseError::InvalidData {
            offset: 0,
            message: format!("{}: degenerate standing height {source_height}", mesh.name),
        });
    }

    let s = target_height / source_height;
    let dz_rot = lo_z - target_floor_z / s;
    let r_inv = qconj(rotator_quat(rotation));
    let origin = qrot(r_inv, [0.0, 0.0, dz_rot]);

    let solved = LegacyMeshPlacement {
        origin,
        rotation,
        scale: [s, s, s],
    };
    let check_rig = Rig::with_placement(mesh, Some(solved));
    let check_pts = check_rig.skin_pawn(&globals, 1);
    let measured_floor_z = floor_z(&check_pts);

    Ok(ScaleFloorSolution {
        origin,
        rotation,
        scale: [s, s, s],
        source_height,
        target_height,
        scale_factor: s,
        measured_floor_z,
        target_floor_z,
    })
}

/// Shift bone `0` (root) translations in `seq` so its lowest posed stance frame
/// touches `target_floor_z` in pawn space. Returns the applied pawn-Z shift
/// (`+` lifts the clip up, `-` lowers it down).
pub fn floor_grounded_sequence(
    rig: &Rig<'_>,
    seq: &mut IrAnimSequence,
    target_floor_z: f32,
) -> f32 {
    if rig.mesh.vertices.is_empty() || rig.mesh.skeleton.bones.is_empty() {
        return 0.0;
    }
    let frames = seq.num_frames.max(1) as usize;
    let mut min_z = f32::MAX;
    for f in 0..frames {
        let g = rig.globals_at(Some(seq), f as f32);
        let pts = rig.skin_pawn(&g, 1);
        min_z = min_z.min(floor_z(&pts));
    }
    if !min_z.is_finite() {
        return 0.0;
    }
    let delta_pawn_z = target_floor_z - min_z;
    if delta_pawn_z.abs() < 1e-5 {
        return 0.0;
    }

    let delta_mesh = rig.to_pawn.inverse_delta([0.0, 0.0, delta_pawn_z]);
    if let Some(root_track) = seq.tracks.iter_mut().find(|t| t.bone == 0) {
        if root_track.translations.is_empty() {
            let base = rig.bind_local[0].1;
            let count = root_track.times.len().max(frames);
            root_track.translations = vec![add(base, delta_mesh); count];
        } else {
            for pos in &mut root_track.translations {
                *pos = add(*pos, delta_mesh);
            }
        }
    } else {
        let base = rig.bind_local[0].1;
        let rate = seq.rate.max(0.001);
        let times = (0..frames).map(|f| f as f32 / rate).collect();
        seq.tracks.push(IrBoneTrack {
            bone: 0,
            times,
            translations: vec![add(base, delta_mesh); frames],
            rotations: vec![rig.bind_local[0].0; frames],
            scales: Vec::new(),
        });
    }
    delta_pawn_z
}

#[derive(Debug, Clone, Serialize)]
pub struct WeaponBasisSolution {
    pub weapon_bone_index: usize,
    pub weapon_bone_name: String,
    /// Standard IR local correction (`q_new = q_old * r_fix`). The field name
    /// retains the legacy spelling for compatibility.
    pub weapon_local_pre_mult: Q,
    pub barrel_dot_before: f32,
    pub barrel_dot_after: f32,
    pub akimbo_lhand_index: Option<usize>,
    /// Same post-multiplication convention as `weapon_local_pre_mult`.
    pub akimbo_local_pre_mult: Option<Q>,
    pub akimbo_dot_before: Option<f32>,
    pub akimbo_dot_after: Option<f32>,
}

const WEAPON_BONE_CANDIDATES: &[&str] = &["Bone_weapon", "b_RightWeapon", "weapon", "handpointR01"];
const LHAND_BONE_CANDIDATES: &[&str] = &["Bip01 L Hand", "b_LeftHand", "lhand", "lefthand"];

/// Solve the constant local rotation correction for `Bone_weapon`
/// (and optionally `'Bip01 L Hand'` for UT2004 akimbo Assault Rifles) so the
/// source rig's bone axes match the stock reference rig identically in
/// `Idle_Rifle` frame 0 (`dot = 1.000`).
///
/// For every bone, `W_new = W_parent * (q_old * r_fix) = W_old * r_fix`.
/// Matching `W_ref` therefore requires `r_fix = qconj(W_old) * W_ref`.
pub fn solve_weapon_and_akimbo_basis(
    source_rig: &Rig<'_>,
    source_idle: Option<&IrAnimSequence>,
    ref_rig: &Rig<'_>,
    ref_idle: Option<&IrAnimSequence>,
) -> Result<WeaponBasisSolution> {
    let src_wb =
        source_rig
            .bone_any(WEAPON_BONE_CANDIDATES)
            .ok_or_else(|| ParseError::InvalidData {
                offset: 0,
                message: format!(
                    "{}: no weapon bone found (tried {:?})",
                    source_rig.mesh.name, WEAPON_BONE_CANDIDATES
                ),
            })?;
    let ref_wb =
        ref_rig
            .bone_any(WEAPON_BONE_CANDIDATES)
            .ok_or_else(|| ParseError::InvalidData {
                offset: 0,
                message: format!("{}: reference rig has no weapon bone", ref_rig.mesh.name),
            })?;

    let src_g = source_rig.globals_at(source_idle, 0.0);
    let ref_g = ref_rig.globals_at(ref_idle, 0.0);

    let (weapon_pre, dot_before, dot_after) =
        solve_single_bone_pre_mult(source_rig, &src_g, src_wb, ref_rig, &ref_g, ref_wb);

    let (akimbo_lhand_index, akimbo_local_pre_mult, akimbo_dot_before, akimbo_dot_after) = match (
        source_rig.bone_any(LHAND_BONE_CANDIDATES),
        ref_rig.bone_any(LHAND_BONE_CANDIDATES),
    ) {
        (Some(s_lh), Some(r_lh)) => {
            let (pre, b, a) =
                solve_single_bone_pre_mult(source_rig, &src_g, s_lh, ref_rig, &ref_g, r_lh);
            (Some(s_lh), Some(pre), Some(b), Some(a))
        }
        _ => (None, None, None, None),
    };

    Ok(WeaponBasisSolution {
        weapon_bone_index: src_wb,
        weapon_bone_name: source_rig.mesh.skeleton.bones[src_wb].name.clone(),
        weapon_local_pre_mult: weapon_pre,
        barrel_dot_before: dot_before,
        barrel_dot_after: dot_after,
        akimbo_lhand_index,
        akimbo_local_pre_mult,
        akimbo_dot_before,
        akimbo_dot_after,
    })
}

fn solve_single_bone_pre_mult(
    src_rig: &Rig<'_>,
    src_g: &[super::pose::Xf],
    src_idx: usize,
    ref_rig: &Rig<'_>,
    ref_g: &[super::pose::Xf],
    ref_idx: usize,
) -> (Q, f32, f32) {
    let w_src = src_rig.bone_rot_pawn(src_g, src_idx);
    let w_ref = ref_rig.bone_rot_pawn(ref_g, ref_idx);

    let fwd_src = qrot(w_src, [1.0, 0.0, 0.0]);
    let fwd_ref = qrot(w_ref, [1.0, 0.0, 0.0]);
    let dot_before = dot(fwd_src, fwd_ref).clamp(-1.0, 1.0);

    let r_fix = qnorm(qmul(qconj(w_src), w_ref));

    let w_new = qnorm(qmul(w_src, r_fix));
    let fwd_new = qrot(w_new, [1.0, 0.0, 0.0]);
    let dot_after = dot(fwd_new, fwd_ref).clamp(-1.0, 1.0);
    (r_fix, dot_before, dot_after)
}

/// Post-multiply the bind rotation and every animation key by `r_fix`.
/// For non-leaf bones such as `Bip01 L Hand`, the caller must counter-rotate
/// children to preserve their world poses.
pub fn apply_leaf_bone_basis_pre_mult(
    skeleton: &mut IrSkeleton,
    anims: &mut [IrAnimSequence],
    bone_idx: usize,
    r_fix: Q,
) {
    if let Some(b) = skeleton.bones.get_mut(bone_idx) {
        b.bind_rotation = qnorm(qmul(b.bind_rotation, r_fix));
    }
    for seq in anims.iter_mut() {
        for tr in &mut seq.tracks {
            if tr.bone == bone_idx {
                for q in &mut tr.rotations {
                    *q = qnorm(qmul(*q, r_fix));
                }
            }
        }
    }
}

/// Lowercase every bone identifier inside a UT2004 Karma `.ka` XML file while
/// preserving `<ASSET id="...">` casing (so UPL `Ragdoll=` still matches).
///
/// UT2004's `KInitSkeletonKarma` ASCII-lowercases `RefSkeleton` bone names
/// before MathEngine's case-sensitive lookup; mixed-case `<PART id="b_Hips">`
/// crashes with `Not All Physics Parts Have Graphics Bones`.
pub fn lowercase_karma_bone_ids(ka_xml: &str) -> String {
    let mut out = String::with_capacity(ka_xml.len());
    let mut rest = ka_xml;

    while let Some(lt) = rest.find('<') {
        out.push_str(&rest[..lt]);
        let after_lt = &rest[lt..];
        let Some(gt) = after_lt.find('>') else {
            out.push_str(after_lt);
            return out;
        };
        let tag = &after_lt[..=gt];
        out.push_str(&rewrite_karma_tag(tag));
        rest = &after_lt[gt + 1..];
    }
    out.push_str(rest);
    out
}

fn rewrite_karma_tag(tag: &str) -> String {
    // Skip closing tags, comments, XML declarations.
    if tag.starts_with("</") || tag.starts_with("<!--") || tag.starts_with("<?") {
        return tag.to_string();
    }
    let inner = &tag[1..tag.len() - 1];
    let elem_name = inner
        .split(|c: char| c.is_ascii_whitespace() || c == '/')
        .next()
        .unwrap_or("");
    let is_asset = elem_name.eq_ignore_ascii_case("ASSET");
    let lowercase_id = !is_asset
        && matches!(
            elem_name.to_ascii_uppercase().as_str(),
            "GEOMETRY" | "PRIMITIVE" | "MODEL" | "PART" | "JOINT"
        );

    // Scan attributes inside the tag and lowercase selected attribute values.
    let mut out = String::with_capacity(tag.len());
    let bytes = tag.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'='
            && i + 1 < bytes.len()
            && (bytes[i + 1] == b'"' || bytes[i + 1] == b'\'')
        {
            let quote = bytes[i + 1];
            // Extract attribute name immediately preceding '='.
            let mut k = i;
            while k > 0 && bytes[k - 1].is_ascii_whitespace() {
                k -= 1;
            }
            let attr_end = k;
            while k > 0
                && (bytes[k - 1].is_ascii_alphanumeric()
                    || bytes[k - 1] == b'_'
                    || bytes[k - 1] == b'-')
            {
                k -= 1;
            }
            let attr_name = &tag[k..attr_end];
            let should_lower = (lowercase_id && attr_name.eq_ignore_ascii_case("id"))
                || attr_name.eq_ignore_ascii_case("part1")
                || attr_name.eq_ignore_ascii_case("part2")
                || attr_name.eq_ignore_ascii_case("model")
                || attr_name.eq_ignore_ascii_case("geometry");

            let val_start = i + 2;
            if let Some(rel_end) = tag[val_start..].find(quote as char) {
                let val_end = val_start + rel_end;
                out.push('=');
                out.push(quote as char);
                let val = &tag[val_start..val_end];
                if should_lower {
                    out.push_str(&val.to_ascii_lowercase());
                } else {
                    out.push_str(val);
                }
                out.push(quote as char);
                i = val_end + 1;
                continue;
            }
        }
        let ch = tag[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Measure mesh-space offset between two bones in pawn space.
pub fn bone_offset_pawn(rig: &Rig<'_>, globals: &[super::pose::Xf], a: usize, b: usize) -> V3 {
    sub(rig.bone_pawn(globals, a), rig.bone_pawn(globals, b))
}

#[cfg(test)]
mod tests {
    use super::super::pose::Q_IDENTITY;
    use super::*;
    use crate::ir::{IrBone, IrInfluence, IrVertex};

    fn simple_standing_mesh(height: f32, z_base: f32) -> IrSkeletalMesh {
        let mut mesh = IrSkeletalMesh::new("TestChar");
        mesh.skeleton.bones.push(IrBone {
            name: "Bip01".into(),
            parent: -1,
            bind_translation: [0.0, 0.0, z_base + height * 0.5],
            bind_rotation: Q_IDENTITY,
            bind_scale: [1.0; 3],
        });
        mesh.skeleton.bones.push(IrBone {
            name: "Bone_weapon".into(),
            parent: 0,
            bind_translation: [10.0, 0.0, 0.0],
            bind_rotation: rotator_quat([0, 16384, 0]),
            bind_scale: [1.0; 3],
        });
        for z in [z_base, z_base + height] {
            for x in [-5.0, 5.0] {
                mesh.vertices.push(IrVertex {
                    position: [x, 0.0, z],
                    normal: [0.0, 0.0, 1.0],
                    uv: [0.0, 0.0],
                    influences: vec![IrInfluence {
                        bone: 0,
                        weight: 1.0,
                    }],
                });
            }
        }
        mesh
    }

    #[test]
    fn solve_scale_and_floor_hits_exact_height_and_floor() {
        let mesh = simple_standing_mesh(265.0, 12.0);
        let sol = solve_scale_and_floor(&mesh, None, 91.5, -44.0, [0, 16384, 0]).unwrap();
        let rig = Rig::with_placement(&mesh, Some(sol.placement()));
        let pts = rig.skin_pawn(&rig.bind_global, 1);
        let (_, hi) = bounds(&pts);
        let lo_z = floor_z(&pts);
        assert!((lo_z - (-44.0)).abs() < 1e-3, "floor {lo_z}");
        assert!(
            ((hi[2] - lo_z) - 91.5).abs() < 1e-3,
            "height {}",
            hi[2] - lo_z
        );
    }

    #[test]
    fn floor_grounded_sequence_removes_float_and_sink() {
        let mut mesh = simple_standing_mesh(91.5, 0.0);
        let sol = solve_scale_and_floor(&mesh, None, 91.5, -44.0, [0, 0, 0]).unwrap();
        mesh.legacy_placement = Some(sol.placement());
        let rig = Rig::new(&mesh);
        let mut seq = IrAnimSequence {
            name: "RunF".into(),
            rate: 30.0,
            num_frames: 2,
            tracks: vec![IrBoneTrack {
                bone: 0,
                times: vec![0.0, 1.0 / 30.0],
                // Frame 0 floats +6 UU, frame 1 floats +10 UU.
                translations: vec![[0.0, 0.0, 45.75 + 6.0], [0.0, 0.0, 45.75 + 10.0]],
                rotations: vec![Q_IDENTITY, Q_IDENTITY],
                scales: Vec::new(),
            }],
            notifies: vec![],
            curves: Vec::new(),
        };
        let shift = floor_grounded_sequence(&rig, &mut seq, -44.0);
        assert!((shift - (-6.0)).abs() < 1e-3, "shift {shift}");
        let pts0 = rig.skin_pawn(&rig.globals_at(Some(&seq), 0.0), 1);
        assert!((floor_z(&pts0) - (-44.0)).abs() < 1e-3);
    }

    #[test]
    fn enforce_quat_continuity_eliminates_antipodal_flips() {
        let mut seqs = vec![IrAnimSequence {
            name: "RunF".into(),
            rate: 30.0,
            num_frames: 3,
            tracks: vec![IrBoneTrack {
                bone: 0,
                times: vec![0.0, 0.033, 0.066],
                translations: vec![[0.0; 3]; 3],
                rotations: vec![
                    [0.0, 0.0, 0.0, 1.0],
                    [0.0, 0.0, 0.0, -1.0], // antipodal flip!
                    [0.0, 0.0, 0.0, 1.0],  // second flip!
                ],
                scales: Vec::new(),
            }],
            notifies: vec![],
            curves: Vec::new(),
        }];
        let loops = default_loop_sequences();
        let before = audit_quat_continuity(&seqs, &loops);
        assert_eq!(before.flips_found, 2);

        let fixed = enforce_quat_continuity_and_seams(&mut seqs, &loops, false);
        assert_eq!(fixed.flips_found, 2);
        assert_eq!(fixed.flips_fixed, 1);

        let after = audit_quat_continuity(&seqs, &loops);
        assert_eq!(after.flips_found, 0);
    }

    fn x_roll_q(deg: f32) -> Q {
        let (s, c) = (deg.to_radians() * 0.5).sin_cos();
        [s, 0.0, 0.0, c]
    }

    fn loop_seq(degs: &[f32]) -> Vec<IrAnimSequence> {
        let n = degs.len();
        vec![IrAnimSequence {
            name: "SwimF".into(),
            rate: 30.0,
            num_frames: n as i32,
            tracks: vec![IrBoneTrack {
                bone: 0,
                times: (0..n).map(|i| i as f32 / 30.0).collect(),
                translations: vec![[0.0; 3]; n],
                rotations: degs.iter().map(|d| x_roll_q(*d)).collect(),
                scales: Vec::new(),
            }],
            curves: Vec::new(),
            notifies: vec![],
        }]
    }

    #[test]
    fn fast_oneshot_preserves_direction_across_half_turn() {
        let mut clips = loop_seq(&[0., 120., 250.]);
        clips[0].name = "Attack1".into();
        enforce_quat_continuity_and_seams(&mut clips, &default_loop_sequences(), true);
        assert!(qangle_deg(clips[0].tracks[0].rotations[1], x_roll_q(120.)) < 0.1);
    }

    #[test]
    fn upsampling_preserves_nonuniform_peak_time() {
        let mut clips = loop_seq(&[0., 30., 0.]);
        clips[0].rate = 2.;
        let tr = &mut clips[0].tracks[0];
        tr.times = vec![0., 0.25, 1.];
        tr.translations[1][0] = 10.;
        let original = clips.clone();
        upsample_coarse_loops(&mut clips, &default_loop_sequences(), 10);
        assert_eq!(clips, original);
    }

    #[test]
    fn closes_translations_without_rotation_curve() {
        for keys in 0..=1 {
            let mut clips = loop_seq(&[0.; 3]);
            clips[0].tracks[0].rotations.truncate(keys);
            clips[0].tracks[0].translations[2][0] = 12.;
            enforce_quat_continuity_and_seams(&mut clips, &default_loop_sequences(), true);
            let tr = &clips[0].tracks[0];
            assert_eq!(tr.translations[0], tr.translations[2]);
            assert_eq!(tr.rotations.len(), keys);
        }
    }

    #[test]
    fn swimf_frame0_outlier_is_healed_and_normal_tracks_unchanged() {
        let loops: HashSet<String> = ["swimf".to_string()].into_iter().collect();
        let mut seqs = loop_seq(&[-86.6, 83.4, 80.8, 20.0, -28.6]);
        enforce_quat_continuity_and_seams(&mut seqs, &loops, false);
        let r = &seqs[0].tracks[0].rotations;
        assert!(qangle_deg(r[0], r[1]) < 70.0, "{}", qangle_deg(r[0], r[1]));
        assert!(
            qangle_deg(r[r.len() - 1], r[0]) < 70.0,
            "{}",
            qangle_deg(r[r.len() - 1], r[0])
        );

        let normal = [0.0, 10.0, 20.0, 10.0, 0.0];
        let mut seqs = loop_seq(&normal);
        enforce_quat_continuity_and_seams(&mut seqs, &loops, false);
        for (q, d) in seqs[0].tracks[0].rotations.iter().zip(normal) {
            assert!(qangle_deg(*q, x_roll_q(d)) < 1e-2);
        }

        // Interior single-frame spike + uneven whip are smoothed evenly.
        let mut spike = loop_seq(&[0.0, 10.0, 140.0, 20.0, 10.0]);
        enforce_quat_continuity_and_seams(&mut spike, &loops, false);
        let rs = &spike[0].tracks[0].rotations;
        assert!(qangle_deg(rs[1], rs[2]) < 20.0 && qangle_deg(rs[2], rs[3]) < 20.0);

        // Coarse locomotion loop upsampling preserves duration and halves steps.
        let mut coarse = loop_seq(&[0.0, 120.0, 0.0]);
        assert_eq!(upsample_coarse_loops(&mut coarse, &loops, 12), 1);
        assert_eq!(coarse[0].num_frames, 6);
        assert!((coarse[0].rate - 60.0).abs() < 1e-4);
        assert!(
            qangle_deg(
                coarse[0].tracks[0].rotations[0],
                coarse[0].tracks[0].rotations[1]
            ) < 65.0
        );
    }

    #[test]
    fn solve_weapon_basis_aligns_barrel_to_unity_dot() {
        let mut src = simple_standing_mesh(91.5, 0.0);
        let mut ref_m = simple_standing_mesh(91.5, 0.0);
        // Make reference Bone_weapon point at a different orientation.
        ref_m.skeleton.bones[1].bind_rotation = rotator_quat([4096, -8192, 2048]);
        let src_rig = Rig::new(&src);
        let ref_rig = Rig::new(&ref_m);

        let sol = solve_weapon_and_akimbo_basis(&src_rig, None, &ref_rig, None).unwrap();
        assert!(sol.barrel_dot_before < 0.99);
        assert!((sol.barrel_dot_after - 1.0).abs() < 1e-5);

        // Actually apply the fix and verify via fresh Rig FK.
        let mut anims = Vec::new();
        apply_leaf_bone_basis_pre_mult(
            &mut src.skeleton,
            &mut anims,
            sol.weapon_bone_index,
            sol.weapon_local_pre_mult,
        );
        let fixed_rig = Rig::new(&src);
        let sol2 = solve_weapon_and_akimbo_basis(&fixed_rig, None, &ref_rig, None).unwrap();
        assert!((sol2.barrel_dot_before - 1.0).abs() < 1e-5);
    }

    #[test]
    fn karma_bone_id_sanitizer_lowercases_bones_but_preserves_asset_id() {
        let xml = r#"<ASSET id="UT3Human">
  <GEOMETRY id="b_Hips"><PRIMITIVE id="b_Hips_Prim"/></GEOMETRY>
  <MODEL id="b_Hips" geometry="b_Hips"/>
  <PART id="b_Hips" model="b_Hips"/>
  <JOINT id="J_Spine" part1="b_Hips" part2="b_Spine"/>
  <NO_COLLISION part1="b_Hips" part2="b_LeftThigh"/>
</ASSET>"#;
        let out = lowercase_karma_bone_ids(xml);
        assert!(out.contains(r#"<ASSET id="UT3Human">"#));
        assert!(out.contains(r#"<PART id="b_hips" model="b_hips"/>"#));
        assert!(out.contains(r#"part1="b_hips" part2="b_spine""#));
        assert!(out.contains(r#"part1="b_hips" part2="b_leftthigh""#));

        // Non-ASCII UTF-8 comments/attributes must round-trip untouched.
        let utf8_xml =
            r#"<ASSET id="UT3Human" note="café — 日本語"><PART id="b_Hips" label="é"/></ASSET>"#;
        let utf8_out = lowercase_karma_bone_ids(utf8_xml);
        assert!(utf8_out.contains(r#"note="café — 日本語""#));
        assert!(utf8_out.contains(r#"<PART id="b_hips" label="é"/>"#));
    }

    #[test]
    fn facing_yaw_snap_detects_quarter_and_half_turns() {
        let make_lr_mesh = |rot: [i32; 3]| {
            let mut m = IrSkeletalMesh::new("FacingTest");
            m.skeleton.bones.push(IrBone {
                name: "Bip01".into(),
                parent: -1,
                bind_translation: [0.0, 0.0, 48.0],
                bind_rotation: [0.0, 0.0, 0.0, 1.0],
                bind_scale: [1.0; 3],
            });
            m.skeleton.bones.push(IrBone {
                name: "Bip01 L Foot".into(),
                parent: 0,
                bind_translation: [0.0, -10.0, -48.0],
                bind_rotation: [0.0, 0.0, 0.0, 1.0],
                bind_scale: [1.0; 3],
            });
            m.skeleton.bones.push(IrBone {
                name: "Bip01 R Foot".into(),
                parent: 0,
                bind_translation: [0.0, 10.0, -48.0],
                bind_rotation: [0.0, 0.0, 0.0, 1.0],
                bind_scale: [1.0; 3],
            });
            m.legacy_placement = Some(LegacyMeshPlacement {
                origin: [0.0; 3],
                rotation: rot,
                scale: [1.0; 3],
            });
            m
        };
        let stock = make_lr_mesh([0, 0, 0]);
        let stock_rig = Rig::new(&stock);

        // Already facing +X -> None
        let aligned = make_lr_mesh([0, 0, 0]);
        assert_eq!(
            solve_facing_yaw_snap(&Rig::new(&aligned), None, &stock_rig, None),
            None
        );
        // Rotated +90 deg -> needs -90 deg (-16384)
        let turned_pos90 = make_lr_mesh([0, 16384, 0]);
        assert_eq!(
            solve_facing_yaw_snap(&Rig::new(&turned_pos90), None, &stock_rig, None),
            Some(-16384)
        );
        let mut damaged = turned_pos90.clone();
        damaged.skeleton.bones[2].parent = 99;
        assert_eq!(
            solve_facing_yaw_snap(&Rig::new(&damaged), None, &stock_rig, None),
            Some(-16384)
        );
        // Rotated -90 deg -> needs +90 deg (+16384)
        let turned_neg90 = make_lr_mesh([0, -16384, 0]);
        assert_eq!(
            solve_facing_yaw_snap(&Rig::new(&turned_neg90), None, &stock_rig, None),
            Some(16384)
        );
        // Rotated 180 deg -> needs 180 deg (32768)
        let turned_180 = make_lr_mesh([0, 32768, 0]);
        assert_eq!(
            solve_facing_yaw_snap(&Rig::new(&turned_180), None, &stock_rig, None),
            Some(32768)
        );
    }

    #[test]
    fn whip_heal_leaves_monotonic_oneshot_intact_but_smooths_loop_glitch() {
        let q_z = |deg: f32| -> Q {
            let (s, c) = (0.5 * deg.to_radians()).sin_cos();
            [0.0, 0.0, s, c]
        };
        let mut oneshot = IrAnimSequence::new("Attack1");
        let mut t1 = IrBoneTrack::new(0);
        // Monotonic fast swing: 0 -> 40 -> 135 deg (+40 deg then +95 deg, span=135 deg)
        t1.rotations = vec![q_z(0.0), q_z(40.0), q_z(135.0), q_z(140.0)];
        t1.translations = vec![[0.0; 3]; 4];
        oneshot.tracks.push(t1);
        oneshot.num_frames = 4;

        let mut loop_seq = IrAnimSequence::new("Idle_Rest");
        let mut t2 = IrBoneTrack::new(0);
        // Loop uneven 105+35 deg glitch -> healed midway (~70 deg)
        t2.rotations = vec![q_z(0.0), q_z(105.0), q_z(140.0), q_z(70.0), q_z(0.0)];
        t2.translations = vec![[0.0; 3]; 5];
        loop_seq.tracks.push(t2);
        loop_seq.num_frames = 5;

        let mut seqs = vec![oneshot, loop_seq];
        let mut loops = HashSet::new();
        loops.insert("idle_rest".to_string());
        let _ = enforce_quat_continuity_and_seams(&mut seqs, &loops, false);

        // One-shot frame 1 stays near 40 deg; loop frame 1 is smoothed midway (~70 deg)
        assert!(qangle_deg(seqs[0].tracks[0].rotations[1], q_z(40.0)) < 1.0);
        assert!(qangle_deg(seqs[1].tracks[0].rotations[1], q_z(70.0)) < 2.0);
        for seq in &seqs {
            for w in seq.tracks[0].rotations.windows(2) {
                assert!(qdot(w[0], w[1]) >= 0.0);
            }
        }
    }
}
